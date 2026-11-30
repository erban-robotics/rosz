//! 类型对象: 按 `.msg` 定义在运行时建真类 (`rosz.message_class`), 与值树互转.
//!
//! - 每个类继承 [`MessageObject`], 字段存在 `__slots__` 里. 构造, 赋值校验, 比较等都在这里的 Rust 方法里做, 没有 Python 代码;
//!   [`MessageType::to_object`] 与 [`crate::value::to_value`] 只读写 slots, 可以用在回调线程的 `prepare` / `finish` 里.
//! - 类的身份是 (类型名, 定义), 定义含嵌套类型与常量: 各会话各快照里定义相同的得到同一个类, 同名而定义不同的 (如被 `add_msg_dirs`
//!   覆盖过) 是不同的类. 建好的类一直留着. 由 (注册表快照, 类型名) 查类另有一层缓存, 收每条消息只查它.
//! - 校验规则只有编码端一套: 除原样引用的值外, 都经 [`Registry::coerce`].

use std::borrow::Cow;
use std::collections::HashMap;
use std::sync::{Arc, LazyLock, Mutex, MutexGuard, PoisonError, Weak};

use numpy::{Element, PyArray1, PyUntypedArray, PyUntypedArrayMethods};
use pyo3::exceptions::{PyAttributeError, PyLookupError, PyValueError};
use pyo3::prelude::*;
use pyo3::types::{PyBool, PyDict, PyList, PyString, PyTuple, PyType};
use pyo3::{ffi, intern};
use rosz_access::msg::{Array, BaseType, FieldType, Primitive};
use rosz_access::{EncodeError as RustEncodeError, LoadError, Registry, Value, unknown_field};

use crate::value::{convert, encode_error};

/// Python 关键字 (3.8 到 3.14 相同), 与 [`MessageObject`] 上的公开名字: 同名字段的属性名加后缀 `_`.
/// 字段名不会以 `_` 结尾 (rosidl 的规定), 所以不会再撞.
const RESERVED_NAMES: &str = "False None True and as assert async await break class continue def del elif else \
    except finally for from global if import in is lambda nonlocal not or pass raise return try while with yield \
    to_dict type_name";

/// 一个消息类型与它的 Python 类.
pub(crate) struct MessageType {
    /// `包/msg/类型`, `包/srv/类型_Request` 等
    name: String,
    class: Py<PyType>,
    fields: Vec<Field>,
    /// 建类时的定义, 校验用
    registry: Arc<Registry>,
}

pub(crate) struct Field {
    name: Arc<str>,
    /// 属性名, 见 [`RESERVED_NAMES`]
    attribute: Py<PyString>,
    ty: FieldType,
    pub(crate) nested: Option<Arc<MessageType>>,
    zero: Value<'static>,
}

/// 类上的 `_rosz_type`, 由对象找回 [`MessageType`].
#[pyclass(module = "rosz", frozen)]
struct TypeHandle(Arc<MessageType>);

type SnapshotTypes = (Weak<Registry>, HashMap<String, Arc<MessageType>>);

#[derive(Default)]
struct Types {
    /// (RIHS01, schema 文本) 合起来是完整的定义: 前者定字段与嵌套类型, 后者补上常量
    by_definition: HashMap<(String, String), Arc<MessageType>>,
    by_snapshot: Vec<SnapshotTypes>,
}

impl Types {
    fn find(&self, registry: &Arc<Registry>, name: &str) -> Option<Arc<MessageType>> {
        let (_, types) = self.by_snapshot.iter().find(|(snapshot, _)| snapshot.as_ptr() == Arc::as_ptr(registry))?;
        types.get(name).cloned()
    }

    fn remember(&mut self, registry: &Arc<Registry>, name: &str, message_type: &Arc<MessageType>) {
        self.by_snapshot.retain(|(snapshot, _)| snapshot.strong_count() > 0);
        let same = |(snapshot, _): &SnapshotTypes| snapshot.as_ptr() == Arc::as_ptr(registry);
        let index = self.by_snapshot.iter().position(same).unwrap_or_else(|| {
            self.by_snapshot.push((Arc::downgrade(registry), HashMap::new()));
            self.by_snapshot.len() - 1
        });
        self.by_snapshot[index].1.insert(name.into(), message_type.clone());
    }
}

/// 持锁时不调 Python: 那样可能让出 GIL, 与等锁的线程死锁.
static TYPES: LazyLock<Mutex<Types>> = LazyLock::new(Mutex::default);

fn types() -> MutexGuard<'static, Types> {
    TYPES.lock().unwrap_or_else(PoisonError::into_inner)
}

/// 本进程加载过的全部定义 (内置, [`add_msg_dirs`] 与各会话追加的, 同名以后加的为准), `message_class` 从这里取.
static CATALOG: LazyLock<Mutex<Arc<Registry>>> = LazyLock::new(|| Mutex::new(Arc::new(Registry::builtin())));

/// 加载目录并调 `apply`, 都成功才记进 [`CATALOG`].
pub(crate) fn load_msg_dirs(dirs: &[String], apply: impl FnOnce() -> Result<(), LoadError>) -> PyResult<()> {
    let mut catalog = CATALOG.lock().unwrap_or_else(PoisonError::into_inner);
    let mut registry = Registry::clone(&catalog);
    let loaded = dirs.iter().try_for_each(|dir| registry.add_dir(dir).map(drop));
    loaded.and_then(|()| apply()).map_err(|e| PyValueError::new_err(e.to_string()))?;
    *catalog = Arc::new(registry);
    Ok(())
}

/// 登记 `.msg` / `.srv` / `.action` 目录给 `message_class` 用, 不需要会话, 同名类型以后加的为准. 任一目录失败抛 ValueError, 都不登记.
/// 不影响任何会话 (含之后新建的): 会话能用的类型只看它自己的 `msg_dirs` 与 `add_msg_dirs()`.
#[pyfunction]
fn add_msg_dirs(msg_dirs: Vec<String>) -> PyResult<()> {
    load_msg_dirs(&msg_dirs, || Ok(()))
}

/// 消息类型的类, 用法见 README. `type_name` 为 `包/msg/类型` (或 `包/类型`), `包/srv/类型_Request`, `包/srv/类型_Response`,
/// `包/action/类型_Goal`, `包/action/类型_Result`, `包/action/类型_Feedback`.
/// 在本进程已加载的定义里找: 内置的, 与 `rosz.add_msg_dirs()`, `connect(msg_dirs=...)`, `session.add_msg_dirs()` 追加的
/// (同名以后加的为准).
/// 定义不变时总是返回同一个类. 类型未知抛 LookupError.
#[pyfunction]
fn message_class(py: Python<'_>, type_name: &str) -> PyResult<Py<PyType>> {
    let catalog = CATALOG.lock().unwrap_or_else(PoisonError::into_inner).clone();
    if catalog.get(&format!("{type_name}_SendGoal")).is_some() {
        let message = format!(
            "{type_name} 是 action, 没有自己的消息类: 用 {type_name}_Goal, {type_name}_Result 或 {type_name}_Feedback"
        );
        return Err(PyLookupError::new_err(message));
    }
    if catalog.get(&format!("{type_name}_Request")).is_some() {
        let message = format!("{type_name} 是服务, 没有自己的消息类: 用 {type_name}_Request 或 {type_name}_Response");
        return Err(PyLookupError::new_err(message));
    }
    Ok(MessageType::get(py, &catalog, type_name)?.class.clone_ref(py))
}

impl MessageType {
    /// `registry` 里名为 `name` 的类型, 首次用到时建类.
    pub(crate) fn get(py: Python<'_>, registry: &Arc<Registry>, name: &str) -> PyResult<Arc<MessageType>> {
        Self::get_nested(py, registry, name, &mut Vec::new())
    }

    /// `outer` 为正在建的外层类型, 防定义成环.
    fn get_nested(
        py: Python<'_>,
        registry: &Arc<Registry>,
        name: &str,
        outer: &mut Vec<String>,
    ) -> PyResult<Arc<MessageType>> {
        if let Some(found) = types().find(registry, name) {
            return Ok(found);
        }
        let missing = |e| PyLookupError::new_err(format!("{e} (内置或追加的 .msg 目录里都没有)"));
        let definition = (registry.rihs01(name).map_err(missing)?, registry.ros2msg_schema(name).map_err(missing)?);
        let known = types().by_definition.get(&definition).cloned();
        let message_type = match known {
            Some(known) => known,
            None => {
                if outer.iter().any(|n| n == name) {
                    return Err(PyValueError::new_err(format!("类型 {name} 的定义嵌套了自己")));
                }
                outer.push(name.into());
                let built = Self::build(py, registry, name, outer)?;
                outer.pop();
                // 别的线程可能先建好了, 用它的
                types().by_definition.entry(definition).or_insert(built).clone()
            }
        };
        types().remember(registry, name, &message_type);
        Ok(message_type)
    }

    fn build(
        py: Python<'_>,
        registry: &Arc<Registry>,
        name: &str,
        outer: &mut Vec<String>,
    ) -> PyResult<Arc<MessageType>> {
        let definition = registry.get(name).ok_or_else(|| PyLookupError::new_err(name.to_owned()))?;
        let mut fields = Vec::new();
        let zero = registry.zero_value(name).map_err(|e| PyLookupError::new_err(e.to_string()))?;
        let Value::Message(zeros) = zero else { return Err(PyLookupError::new_err(name.to_owned())) };
        for (field, (_, zero)) in definition.value_fields().iter().zip(zeros) {
            let nested = match &field.ty.base {
                BaseType::Message(nested) => Some(Self::get_nested(py, registry, nested, outer)?),
                _ => None,
            };
            let suffix = if RESERVED_NAMES.split(' ').any(|reserved| reserved == &*field.name) { "_" } else { "" };
            fields.push(Field {
                name: field.name.clone(),
                attribute: PyString::intern(py, &format!("{}{suffix}", field.name)).unbind(),
                ty: field.ty.clone(),
                nested,
                zero,
            });
        }

        let (package, class_name) = definition.name.rsplit_once('/').unwrap_or(("", &definition.name));
        let namespace = PyDict::new(py);
        namespace.set_item("__module__", format!("rosz.{}", package.replace('/', ".")))?;
        namespace.set_item("__doc__", format!("{}\n\n{}", definition.name, definition.text.trim()))?;
        namespace.set_item("__slots__", PyTuple::new(py, fields.iter().map(|f| &f.attribute))?)?;
        namespace.set_item("type_name", &definition.name)?;
        for constant in &definition.constants {
            let value = constant.parse().and_then(|v| registry.coerce(&constant.ty, &v).map_err(|e| e.to_string()));
            let value = value.map_err(|e| PyValueError::new_err(format!("类型 {}: {e}", definition.name)))?;
            namespace.set_item(&constant.name, plain(py, value)?)?;
        }
        let class = py.get_type::<PyType>().call1((class_name, (py.get_type::<MessageObject>(),), namespace))?;
        let class = class.cast_into::<PyType>()?;
        let message_type = Arc::new(MessageType {
            name: definition.name.clone(),
            class: class.clone().unbind(),
            fields,
            registry: registry.clone(),
        });
        class.setattr(intern!(py, "_rosz_type"), Py::new(py, TypeHandle(message_type.clone()))?)?;
        Ok(message_type)
    }

    /// 对象所属的类型.
    fn of(object: &Bound<'_, MessageObject>) -> PyResult<Arc<MessageType>> {
        let handle = object.get_type().getattr(intern!(object.py(), "_rosz_type"))?;
        Ok(handle.cast::<TypeHandle>()?.get().0.clone())
    }

    /// `object` 是类型对象时给出其类型. 只认类本身的实例: 使用方派生的子类可能把字段换成 property, 读它会跑 Python 代码.
    pub(crate) fn of_instance(object: &Bound<'_, PyAny>) -> Option<Arc<MessageType>> {
        MessageType::of(object.cast().ok()?).ok().filter(|message_type| message_type.class.is(object.get_type()))
    }

    pub(crate) fn name(&self) -> &str {
        &self.name
    }

    pub(crate) fn field(&self, name: &str) -> Option<&Field> {
        self.fields.iter().find(|f| &*f.name == name)
    }

    fn attribute(&self, name: &Bound<'_, PyString>) -> Option<&Field> {
        let py = name.py();
        // 属性名都驻留过, 一般指针就相等
        let same = self.fields.iter().find(|f| f.attribute.as_ptr() == name.as_ptr());
        same.or_else(|| {
            let name = name.to_cow().ok()?;
            self.fields.iter().find(|f| *f.attribute.bind(py) == *name)
        })
    }

    /// 值树转对象, 不校验: 值须合本类型 (`registry.decode` / `zero_value` / `coerce` 的结果), 字段对不上抛 ValueError.
    /// 有所有权的数值数组直接交给 numpy, 借用的拷贝一次.
    pub(crate) fn to_object<'py>(&self, py: Python<'py>, value: Value) -> PyResult<Bound<'py, PyAny>> {
        let Value::Message(values) = value else {
            return Err(PyValueError::new_err(format!("值树不是消息 {}", self.name)));
        };
        let object = self.allocate(py)?;
        let mut values = values.into_iter();
        for field in &self.fields {
            let (_, value) = values.next().filter(|(name, _)| *name == field.name).ok_or_else(|| {
                PyValueError::new_err(format!("值树与 {} 的定义不符: 缺字段 {}", self.name, field.name))
            })?;
            set_slot(&object, &field.attribute, &field.to_python(py, value)?)?;
        }
        Ok(object)
    }

    /// 还没有字段值的对象.
    fn allocate<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyAny>> {
        let class = self.class.bind(py).as_type_ptr();
        let arguments = PyTuple::empty(py);
        // SAFETY: class 是继承 MessageObject 的堆类型, tp_new 继承自后者 (`MessageObject::new`), 返回新引用或置异常
        unsafe {
            let new = ffi::PyType_GetSlot(class, ffi::Py_tp_new);
            let new = std::mem::transmute::<*mut std::ffi::c_void, ffi::newfunc>(new);
            Bound::from_owned_ptr_or_err(py, new(class, arguments.as_ptr(), std::ptr::null_mut()))
        }
    }

    /// 对象转值树, 不校验 (列表里可能被塞进别的东西, 由编码时查).
    fn to_value(&self, object: &Bound<'_, PyAny>, path: &mut Vec<String>) -> Result<Value<'static>, String> {
        let mut values = Vec::with_capacity(self.fields.len());
        for field in &self.fields {
            path.push(field.name.to_string());
            let item = get_slot(object, &field.attribute).map_err(|e| e.to_string())?;
            values.push((field.name.clone(), convert(&item, field.nested.as_deref(), path)?));
            path.pop();
        }
        Ok(Value::Message(values))
    }
}

/// `object` 是类型对象时转值树, 否则为 None. `expected` 为该处应有的类型, 已知时类型名须相同.
pub(crate) fn object_to_value(
    object: &Bound<'_, PyAny>,
    expected: Option<&MessageType>,
    path: &mut Vec<String>,
) -> Option<Result<Value<'static>, String>> {
    let message_type = MessageType::of_instance(object)?;
    if let Some(expected) = expected.filter(|expected| expected.name != message_type.name) {
        return Some(Err(format!("应为消息 {}, 实为 {}", expected.name, message_type.name)));
    }
    Some(message_type.to_value(object, path))
}

impl Field {
    /// 值树转字段值; 消息转对象.
    fn to_python<'py>(&self, py: Python<'py>, value: Value) -> PyResult<Bound<'py, PyAny>> {
        match (&self.nested, value) {
            (Some(nested), Value::List(items)) => {
                let items = items.into_iter().map(|item| nested.to_object(py, item)).collect::<PyResult<Vec<_>>>()?;
                Ok(PyList::new(py, items)?.into_any())
            }
            (Some(nested), value) => nested.to_object(py, value),
            (None, value) => plain(py, value),
        }
    }

    /// 校验并转成字段该存的值. 同类的对象, 与 dtype 正好的一维数组原样引用, 其他都是新的.
    fn coerce<'py>(&self, registry: &Registry, value: &Bound<'py, PyAny>) -> PyResult<Bound<'py, PyAny>> {
        let py = value.py();
        let mut path = vec![self.name.to_string()];
        let is_array = self.ty.array != Array::Single;
        let check_len = |len, path: &[String]| {
            let checked = self.ty.array.check_len(len);
            checked.map_err(|reason| encode_error(py, &RustEncodeError::Field { path: path.join("."), reason }))
        };
        if let Some(nested) = &self.nested {
            if !is_array {
                return nested.coerce(value, &mut path);
            }
            if value.is_instance_of::<PyList>() || value.is_instance_of::<PyTuple>() {
                check_len(value.len()?, &path)?;
                let items = PyList::empty(py);
                for (index, item) in value.try_iter()?.enumerate() {
                    path.push(index.to_string());
                    items.append(nested.coerce(&item?, &mut path)?)?;
                    path.pop();
                }
                return Ok(items.into_any());
            }
        } else if let BaseType::Primitive(primitive) = self.ty.base
            && is_array
            && let Some(len) = matching_array_len(value, primitive)
        {
            check_len(len, &path)?;
            return Ok(value.clone());
        }
        self.to_python(py, coerce_value(registry, &self.ty, self.nested.as_deref(), value, &mut path)?)
    }
}

impl MessageType {
    /// 校验并转成本类型的对象; 本类型的对象原样返回.
    fn coerce<'py>(&self, value: &Bound<'py, PyAny>, path: &mut Vec<String>) -> PyResult<Bound<'py, PyAny>> {
        if value.get_type().is(&self.class) {
            return Ok(value.clone());
        }
        let ty = FieldType { base: BaseType::Message(self.name.clone()), array: Array::Single };
        self.to_object(value.py(), coerce_value(&self.registry, &ty, Some(self), value, path)?)
    }
}

/// 转值树并按编码规则校验收窄. `path` 为该值自己的路径.
fn coerce_value(
    registry: &Registry,
    ty: &FieldType,
    nested: Option<&MessageType>,
    value: &Bound<'_, PyAny>,
    path: &mut Vec<String>,
) -> PyResult<Value<'static>> {
    let py = value.py();
    let converted = convert(value, nested, path)
        .map_err(|reason| encode_error(py, &RustEncodeError::Field { path: path.join("."), reason }))?;
    registry.coerce(ty, &converted).map_err(|error| {
        let error = match error {
            RustEncodeError::Field { path: inner, reason } => {
                path.extend((!inner.is_empty()).then_some(inner));
                RustEncodeError::Field { path: path.join("."), reason }
            }
            missing => missing,
        };
        encode_error(py, &error)
    })
}

/// `value` 是 dtype 与 `primitive` 相同 (本机字节序) 的一维 numpy 数组时给出长度.
fn matching_array_len(value: &Bound<'_, PyAny>, primitive: Primitive) -> Option<usize> {
    macro_rules! len {
        ($t:ty) => {
            value.cast::<PyArray1<$t>>().ok().map(|array| array.len())
        };
    }
    match primitive {
        Primitive::Bool => len!(bool),
        Primitive::Byte | Primitive::Char | Primitive::U8 => len!(u8),
        Primitive::I8 => len!(i8),
        Primitive::I16 => len!(i16),
        Primitive::U16 => len!(u16),
        Primitive::I32 => len!(i32),
        Primitive::U32 => len!(u32),
        Primitive::I64 => len!(i64),
        Primitive::U64 => len!(u64),
        Primitive::F32 => len!(f32),
        Primitive::F64 => len!(f64),
    }
}

/// 不含消息的值转 Python: 标量, 字符串, 字符串列表, 数值数组 (numpy, 可写, 借用的拷贝一次).
fn plain<'py>(py: Python<'py>, value: Value) -> PyResult<Bound<'py, PyAny>> {
    Ok(match value {
        Value::Bool(v) => v.into_pyobject(py)?.to_owned().into_any(),
        Value::I8(v) => v.into_pyobject(py)?.into_any(),
        Value::U8(v) => v.into_pyobject(py)?.into_any(),
        Value::I16(v) => v.into_pyobject(py)?.into_any(),
        Value::U16(v) => v.into_pyobject(py)?.into_any(),
        Value::I32(v) => v.into_pyobject(py)?.into_any(),
        Value::U32(v) => v.into_pyobject(py)?.into_any(),
        Value::I64(v) => v.into_pyobject(py)?.into_any(),
        Value::U64(v) => v.into_pyobject(py)?.into_any(),
        Value::F32(v) => f64::from(v).into_pyobject(py)?.into_any(),
        Value::F64(v) => v.into_pyobject(py)?.into_any(),
        Value::String(v) => v.into_pyobject(py)?.into_any(),
        Value::Message(_) => return Err(PyValueError::new_err("值树里多出消息")),
        Value::List(items) => {
            let items = items.into_iter().map(|item| plain(py, item)).collect::<PyResult<Vec<_>>>()?;
            PyList::new(py, items)?.into_any()
        }
        Value::Bytes(Cow::Borrowed(v)) => PyArray1::from_slice(py, v).into_any(),
        Value::Bytes(Cow::Owned(v)) => array(py, v),
        Value::Bools(v) => array(py, v),
        Value::I8s(v) => array(py, v),
        Value::I16s(v) => array(py, v),
        Value::U16s(v) => array(py, v),
        Value::I32s(v) => array(py, v),
        Value::U32s(v) => array(py, v),
        Value::I64s(v) => array(py, v),
        Value::U64s(v) => array(py, v),
        Value::F32s(v) => array(py, v),
        Value::F64s(v) => array(py, v),
    })
}

fn array<T: Element>(py: Python<'_>, data: Vec<T>) -> Bound<'_, PyAny> {
    PyArray1::from_vec(py, data).into_any()
}

/// 绕过 [`MessageObject`] 的校验读写字段.
fn get_slot<'py>(object: &Bound<'py, PyAny>, attribute: &Py<PyString>) -> PyResult<Bound<'py, PyAny>> {
    // SAFETY: 两个指针有效; 返回新引用或置异常
    unsafe {
        let value = ffi::PyObject_GenericGetAttr(object.as_ptr(), attribute.as_ptr());
        Bound::from_owned_ptr_or_err(object.py(), value)
    }
}

fn set_slot(object: &Bound<'_, PyAny>, attribute: &Py<PyString>, value: &Bound<'_, PyAny>) -> PyResult<()> {
    // SAFETY: 三个指针有效; 出错返回 -1 并置异常
    match unsafe { ffi::PyObject_GenericSetAttr(object.as_ptr(), attribute.as_ptr(), value.as_ptr()) } {
        0 => Ok(()),
        _ => Err(PyErr::fetch(object.py())),
    }
}

/// 全部类型对象的基类, 只经 `message_class` 得到的子类使用.
#[pyclass(module = "rosz", subclass, frozen)]
struct MessageObject;

#[pymethods]
impl MessageObject {
    #[new]
    #[pyo3(signature = (*_args, **_fields))]
    fn new(_args: &Bound<'_, PyTuple>, _fields: Option<&Bound<'_, PyDict>>) -> Self {
        MessageObject
    }

    /// 各字段按属性名或 `.msg` 字段名给出, 未给的为零值.
    #[pyo3(signature = (**fields))]
    fn __init__(slf: &Bound<'_, Self>, fields: Option<&Bound<'_, PyDict>>) -> PyResult<()> {
        let py = slf.py();
        let message_type = MessageType::of(slf)?;
        let mut given = HashMap::new();
        for (name, value) in fields.into_iter().flatten() {
            let name = name.cast_into::<PyString>()?;
            let field = message_type.attribute(&name).or_else(|| message_type.field(&name.to_cow().ok()?));
            let error = |reason| encode_error(py, &RustEncodeError::Field { path: name.to_string(), reason });
            let field = field.ok_or_else(|| error(message_type.unknown_field()))?;
            if given.insert(&*field.name, value).is_some() {
                return Err(error("重复给出".into()));
            }
        }
        for field in &message_type.fields {
            let value = match given.remove(&*field.name) {
                Some(value) => field.coerce(&message_type.registry, &value)?,
                None => field.to_python(py, field.zero.clone())?,
            };
            set_slot(slf, &field.attribute, &value)?;
        }
        Ok(())
    }

    /// 只在没有此属性时调.
    fn __getattr__(slf: &Bound<'_, Self>, name: &Bound<'_, PyString>) -> PyResult<Py<PyAny>> {
        Err(MessageType::of(slf)?.attribute_error(name))
    }

    fn __setattr__(slf: &Bound<'_, Self>, name: &Bound<'_, PyString>, value: &Bound<'_, PyAny>) -> PyResult<()> {
        let message_type = MessageType::of(slf)?;
        let field = message_type.attribute(name).ok_or_else(|| message_type.attribute_error(name))?;
        set_slot(slf, &field.attribute, &field.coerce(&message_type.registry, value)?)
    }

    /// 同类且逐字段相等 (numpy 数组逐元素).
    fn __eq__(slf: &Bound<'_, Self>, other: &Bound<'_, PyAny>) -> PyResult<Py<PyAny>> {
        let py = slf.py();
        if !slf.get_type().is(other.get_type()) {
            return Ok(py.NotImplemented());
        }
        for field in &MessageType::of(slf)?.fields {
            let (mine, theirs) = (get_slot(slf, &field.attribute)?, get_slot(other, &field.attribute)?);
            let equal = if mine.is_instance_of::<PyUntypedArray>() {
                py.import("numpy")?.call_method1("array_equal", (mine, theirs))?.is_truthy()?
            } else {
                mine.eq(theirs)?
            };
            if !equal {
                return Ok(PyBool::new(py, false).to_owned().into_any().unbind());
            }
        }
        Ok(PyBool::new(py, true).to_owned().into_any().unbind())
    }

    /// 可变, 不可哈希.
    #[classattr]
    const __hash__: Option<Py<PyAny>> = None;

    fn __repr__(slf: &Bound<'_, Self>) -> PyResult<String> {
        let message_type = MessageType::of(slf)?;
        let fields = message_type.fields.iter().map(|field| {
            Ok(format!("{}={}", field.attribute.bind(slf.py()), get_slot(slf, &field.attribute)?.repr()?))
        });
        let fields = fields.collect::<PyResult<Vec<_>>>()?.join(", ");
        Ok(format!("{}({fields})", message_type.name.replace('/', ".")))
    }

    /// 嵌套 dict, 键为 `.msg` 字段名, 数组都是 list: 值全是 Python 自带类型. `类(**msg.to_dict()) == msg`.
    fn to_dict<'py>(slf: &Bound<'py, Self>) -> PyResult<Bound<'py, PyDict>> {
        let dict = PyDict::new(slf.py());
        for field in &MessageType::of(slf)?.fields {
            dict.set_item(&*field.name, to_builtin(&get_slot(slf, &field.attribute)?)?)?;
        }
        Ok(dict)
    }
}

impl MessageType {
    fn unknown_field(&self) -> String {
        unknown_field(&self.name, self.fields.iter().map(|f| &*f.name))
    }

    fn attribute_error(&self, name: &Bound<'_, PyString>) -> PyErr {
        let attributes: Vec<String> = self.fields.iter().map(|f| f.attribute.bind(name.py()).to_string()).collect();
        PyAttributeError::new_err(format!("{name}: {}", unknown_field(&self.name, attributes.iter().map(|a| &**a))))
    }
}

/// 字段值转 `to_dict` 的形式.
fn to_builtin<'py>(value: &Bound<'py, PyAny>) -> PyResult<Bound<'py, PyAny>> {
    if let Ok(message) = value.cast::<MessageObject>() {
        return Ok(MessageObject::to_dict(message)?.into_any());
    }
    if value.is_instance_of::<PyUntypedArray>() {
        return value.call_method0("tolist");
    }
    if let Ok(items) = value.cast::<PyList>() {
        let items = items.iter().map(|item| to_builtin(&item)).collect::<PyResult<Vec<_>>>()?;
        return Ok(PyList::new(value.py(), items)?.into_any());
    }
    Ok(value.clone())
}

pub(crate) fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    m.add_function(wrap_pyfunction!(add_msg_dirs, m)?)?;
    m.add_function(wrap_pyfunction!(message_class, m)?)
}
