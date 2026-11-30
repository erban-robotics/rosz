//! TF 查询 (`session.tf()`) 与变换辅助 (`transform_point`, `transform_pose`, `as_matrix`).

use std::sync::Arc;

use numpy::{PyArray1, PyArray2, PyArrayMethods};
use pyo3::exceptions::{PyException, PyOverflowError, PyTypeError, PyValueError};
use pyo3::prelude::*;
use rosz_access::{Transform, TransformError as RustTransformError, TransformStamped, Value};

use crate::exit::block_on_interruptible;
use crate::message::MessageType;
use crate::service::duration;
use crate::value::to_value;
use crate::{Session, to_py_err};

const TRANSFORM_STAMPED: &str = "geometry_msgs/msg/TransformStamped";
const TIME: &str = "builtin_interfaces/msg/Time";
const XYZ: [&str; 3] = ["x", "y", "z"];
const XYZW: [&str; 4] = ["x", "y", "z", "w"];

pyo3::create_exception!(rosz, TransformError, PyException, "查不到变换");
pyo3::create_exception!(
    rosz,
    FrameNotFound,
    TransformError,
    "从没收到过此坐标系, 或 TF 树有环 (同 tf2 LookupException)"
);
pyo3::create_exception!(rosz, NotConnected, TransformError, "两个坐标系不连通 (同 tf2 ConnectivityException)");
pyo3::create_exception!(
    rosz,
    Extrapolation,
    TransformError,
    "链上有一段没有该时刻的变换 (同 tf2 ExtrapolationException); `frame` 为这一段的子坐标系, \
     `earliest_ns` 与 `latest_ns` 为这一段现有变换的时刻范围 (含两端, Unix 纳秒)"
);

pub(crate) fn transform_error(py: Python<'_>, error: RustTransformError) -> PyErr {
    let message = error.to_string();
    match error {
        RustTransformError::FrameNotFound(_) | RustTransformError::Loop { .. } => FrameNotFound::new_err(message),
        RustTransformError::NotConnected { .. } => NotConnected::new_err(message),
        RustTransformError::Extrapolation { frame, earliest_ns, latest_ns, .. } => {
            let err = Extrapolation::new_err(message);
            let value = err.value(py);
            let _ = value.setattr("frame", frame);
            let _ = value.setattr("earliest_ns", earliest_ns);
            let _ = value.setattr("latest_ns", latest_ns);
            err
        }
    }
}

/// 会话的 TF 缓存, 用法见 README. 由 `session.tf()` 得到, 同一会话的都是同一份数据.
#[pyclass(module = "rosz", frozen)]
pub(crate) struct TfBuffer {
    inner: rosz_access::TfBuffer,
    time: Arc<MessageType>,
    transform_stamped: Arc<MessageType>,
}

pub(crate) fn open(py: Python<'_>, session: &Session) -> PyResult<TfBuffer> {
    let session = session.inner.clone();
    let inner = block_on_interruptible(py, async move { session.tf().await })?.map_err(|e| to_py_err(py, e))?;
    let time = MessageType::get(py, inner.registry(), TIME)?;
    let transform_stamped = MessageType::get(py, inner.registry(), TRANSFORM_STAMPED)?;
    Ok(TfBuffer { inner, time, transform_stamped })
}

#[pymethods]
impl TfBuffer {
    /// 把 `source_frame` 里的坐标换到 `target_frame` 里的变换, 为 `geometry_msgs/msg/TransformStamped` 类型对象
    /// (`header.frame_id` 为前者, `child_frame_id` 为后者, `header.stamp` 为所取的时刻).
    /// `time` 为 None (最新), `builtin_interfaces/msg/Time` 类型对象 (如 `msg.header.stamp`) 或整数纳秒, 0 也是最新;
    /// 指定时刻插值, 不外推. 查不到时最多等 `timeout_sec`, 仍查不到抛当时原因的 `rosz.TransformError` 子类.
    /// `time` 是别的类型 (含浮点与 bool) 抛 TypeError; 时刻为负或超出 Time, 坐标系名为空或以 `/` 开头抛 ValueError; 都不等.
    #[pyo3(signature = (target_frame, source_frame, time=None, timeout_sec=0.0))]
    fn lookup(
        &self,
        py: Python<'_>,
        target_frame: String,
        source_frame: String,
        time: Option<&Bound<'_, PyAny>>,
        timeout_sec: f64,
    ) -> PyResult<Py<PyAny>> {
        let time_ns = time.map(|time| self.time_ns(time)).transpose()?;
        let (tf, timeout) = (self.inner.clone(), duration(timeout_sec));
        let found = async move { tf.lookup(&target_frame, &source_frame, time_ns, timeout).await };
        let found = block_on_interruptible(py, found)?.map_err(|e| to_py_err(py, e))?;
        Ok(self.transform_stamped.to_object(py, found.to_value())?.unbind())
    }
}

impl TfBuffer {
    fn time_ns(&self, time: &Bound<'_, PyAny>) -> PyResult<i64> {
        let type_name = time.get_type().name()?.to_string();
        let wrong_type =
            || PyTypeError::new_err(format!("time 应为 None, {TIME} 类型对象或整数纳秒, 实为 {type_name}"));
        if MessageType::of_instance(time).is_some_and(|ty| ty.name() == TIME) {
            let value = to_value(time, &self.time)?;
            let part = |name| value.get(name).and_then(Value::as_i64).ok_or_else(wrong_type);
            return Ok(part("sec")? * 1_000_000_000 + part("nanosec")?);
        }
        // Python 与 numpy 的 bool 都能当整数用, 排除掉
        if matches!(&*type_name, "bool" | "bool_") {
            return Err(wrong_type());
        }
        time.extract().map_err(|error: PyErr| match error.is_instance_of::<PyOverflowError>(time.py()) {
            true => PyValueError::new_err(format!("时刻 {time} ns 超出 ROS 的 Time")),
            false => wrong_type(),
        })
    }
}

/// 类型对象的类型, 须是 `names` 之一.
fn expect_type(object: &Bound<'_, PyAny>, names: &[&str]) -> PyResult<Arc<MessageType>> {
    if let Some(ty) = MessageType::of_instance(object).filter(|ty| names.contains(&ty.name())) {
        return Ok(ty);
    }
    let got = object.get_type().name()?.to_string();
    Err(PyTypeError::new_err(format!("应为类型对象 {}, 实为 {got}", names.join(" 或 "))))
}

fn read_transform(transform: &Bound<'_, PyAny>) -> PyResult<TransformStamped> {
    let ty = expect_type(transform, &[TRANSFORM_STAMPED])?;
    let value = to_value(transform, &ty)?;
    TransformStamped::from_value(&value)
        .ok_or_else(|| PyValueError::new_err(format!("{TRANSFORM_STAMPED} 的定义与标准的不同")))
}

/// 深拷贝 `object` (类型为 `bare` 或 `stamped`), 返回拷贝与其中要改的部分: 前者为拷贝自身; 后者为名为 `field` 的字段,
/// 并把 header 的 `frame_id` 换掉.
fn copy_into_frame<'py>(
    object: &Bound<'py, PyAny>,
    [bare, stamped, field]: [&str; 3],
    frame_id: &str,
) -> PyResult<(Bound<'py, PyAny>, Bound<'py, PyAny>)> {
    let ty = expect_type(object, &[bare, stamped])?;
    let copy = ty.to_object(object.py(), to_value(object, &ty)?)?;
    if ty.name() == bare {
        return Ok((copy.clone(), copy));
    }
    copy.getattr("header")?.setattr("frame_id", frame_id)?;
    let part = copy.getattr(field)?;
    Ok((copy, part))
}

fn read<const N: usize>(object: &Bound<'_, PyAny>, names: [&str; N]) -> PyResult<[f64; N]> {
    let mut values = [0.0; N];
    for (value, name) in values.iter_mut().zip(names) {
        *value = object.getattr(name)?.extract()?;
    }
    Ok(values)
}

fn write<const N: usize>(object: &Bound<'_, PyAny>, names: [&str; N], values: [f64; N]) -> PyResult<()> {
    names.into_iter().zip(values).try_for_each(|(name, value)| object.setattr(name, value))
}

/// 把 `point` (`Point` 或 `PointStamped` 类型对象) 从 `transform` (`TransformStamped` 类型对象) 的 `child_frame_id`
/// 换到其 `frame_id`, 返回同类型的新对象. 带 header 的只把 `frame_id` 换成 `transform` 的, `stamp` 不变
/// (tf2 连 `stamp` 也换成 `transform` 的); 不核对 `point` 原来的 `frame_id` (同 tf2).
#[pyfunction]
fn transform_point<'py>(transform: &Bound<'py, PyAny>, point: &Bound<'py, PyAny>) -> PyResult<Bound<'py, PyAny>> {
    let by = read_transform(transform)?;
    let types = ["geometry_msgs/msg/Point", "geometry_msgs/msg/PointStamped", "point"];
    let (result, point) = copy_into_frame(point, types, &by.frame_id)?;
    write(&point, XYZ, by.transform.transform_point(read(&point, XYZ)?))?;
    Ok(result)
}

/// 同 `transform_point`, 换的是位姿 (`Pose` 或 `PoseStamped` 类型对象).
/// 四元数不必归一化, 全零 (没填) 当作不旋转 (同 tf2), 结果是归一化的.
#[pyfunction]
fn transform_pose<'py>(transform: &Bound<'py, PyAny>, pose: &Bound<'py, PyAny>) -> PyResult<Bound<'py, PyAny>> {
    let by = read_transform(transform)?;
    let types = ["geometry_msgs/msg/Pose", "geometry_msgs/msg/PoseStamped", "pose"];
    let (result, pose) = copy_into_frame(pose, types, &by.frame_id)?;
    let (position, orientation) = (pose.getattr("position")?, pose.getattr("orientation")?);
    let pose = Transform { translation: read(&position, XYZ)?, rotation: read(&orientation, XYZW)? };
    let moved = by.transform.transform_pose(&pose);
    write(&position, XYZ, moved.translation)?;
    write(&orientation, XYZW, moved.rotation)?;
    Ok(result)
}

/// `transform` (`TransformStamped` 类型对象) 的 4x4 齐次矩阵 (float64), 左乘 `child_frame_id` 里的齐次坐标得 `frame_id` 里的.
#[pyfunction]
fn as_matrix<'py>(transform: &Bound<'py, PyAny>) -> PyResult<Bound<'py, PyArray2<f64>>> {
    let matrix = read_transform(transform)?.transform.as_matrix();
    PyArray1::from_vec(transform.py(), matrix.concat()).reshape([4, 4])
}

pub(crate) fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    let py = m.py();
    m.add_class::<TfBuffer>()?;
    m.add("TransformError", py.get_type::<TransformError>())?;
    m.add("FrameNotFound", py.get_type::<FrameNotFound>())?;
    m.add("NotConnected", py.get_type::<NotConnected>())?;
    m.add("Extrapolation", py.get_type::<Extrapolation>())?;
    m.add_function(wrap_pyfunction!(transform_point, m)?)?;
    m.add_function(wrap_pyfunction!(transform_pose, m)?)?;
    m.add_function(wrap_pyfunction!(as_matrix, m)?)
}
