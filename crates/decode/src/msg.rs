//! `.msg` 文本解析. 规则依 rosidl_adapter (jazzy): 行为 `类型 名字 [默认值]` 或 `类型 名字=值` (常量);
//! 无字段的消息补 `uint8 structure_needs_at_least_one_member`, 线上占 1 字节, hash 也算它.

use std::sync::Arc;

use thiserror::Error;

use crate::value::Value;

#[derive(Debug, Error)]
#[error("{type_name} 第 {line} 行: {reason}")]
pub struct ParseError {
    pub type_name: String,
    pub line: usize,
    pub reason: String,
}

/// 基础类型. `char` 在 IDL 里是 uint8, `byte` 是 octet: 线上都占 1 字节, 区别只在 hash 与语义.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Primitive {
    Bool,
    Byte,
    Char,
    I8,
    U8,
    I16,
    U16,
    I32,
    U32,
    I64,
    U64,
    F32,
    F64,
}

impl Primitive {
    fn parse(name: &str) -> Option<Self> {
        Some(match name {
            "bool" => Self::Bool,
            "byte" => Self::Byte,
            "char" => Self::Char,
            "int8" => Self::I8,
            "uint8" => Self::U8,
            "int16" => Self::I16,
            "uint16" => Self::U16,
            "int32" => Self::I32,
            "uint32" => Self::U32,
            "int64" => Self::I64,
            "uint64" => Self::U64,
            "float32" => Self::F32,
            "float64" => Self::F64,
            _ => return None,
        })
    }

    /// 线上字节数, 也是 XCDR1 的对齐字节数.
    pub fn size(self) -> usize {
        match self {
            Self::Bool | Self::Byte | Self::Char | Self::I8 | Self::U8 => 1,
            Self::I16 | Self::U16 => 2,
            Self::I32 | Self::U32 | Self::F32 => 4,
            Self::I64 | Self::U64 | Self::F64 => 8,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BaseType {
    Primitive(Primitive),
    /// `string` 或 `string<=N`
    String {
        bound: Option<usize>,
    },
    /// `wstring` 或 `wstring<=N`
    WString {
        bound: Option<usize>,
    },
    /// 嵌套消息, 全名 `包/msg/类型`
    Message(String),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Array {
    Single,
    /// `[N]`, 线上不写长度
    Fixed(usize),
    /// `[<=N]`, 线上与不定长相同, 上限只在 hash 里体现
    Bounded(usize),
    /// `[]`
    Unbounded,
}

impl Array {
    /// 元素个数是否合定长与有界; 不合给出原因. 编码与绑定里的赋值校验共用.
    pub fn check_len(self, len: usize) -> Result<(), String> {
        match self {
            Self::Fixed(n) if len != n => Err(format!("定长数组应有 {n} 个元素, 实有 {len}")),
            Self::Bounded(bound) if len > bound => Err(format!("至多 {bound} 个元素, 实有 {len}")),
            _ => Ok(()),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FieldType {
    pub base: BaseType,
    pub array: Array,
}

#[derive(Clone, Debug)]
pub struct Field {
    pub name: Arc<str>,
    pub ty: FieldType,
}

#[derive(Clone, Debug)]
pub struct Constant {
    pub ty: FieldType,
    pub name: String,
    pub value: String,
}

impl Constant {
    /// 由原文得出的值, 整数为 `I64` / `U64`, 浮点为 `F64`, 按类型收窄用 [`crate::Registry::coerce`].
    /// 写法依 rosidl_adapter, 只有一处不同: 引号内的 `#` 不当注释 (rosidl 会从那里截断).
    pub fn parse(&self) -> Result<Value<'static>, String> {
        let error = || format!("常量 {} 的值不合法: {}", self.name, self.value);
        let without_comment = self.value.split('#').next().unwrap_or_default().trim();
        match self.ty.base {
            BaseType::String { .. } | BaseType::WString { .. } => {
                let quote = self.value.chars().next().filter(|c| matches!(c, '"' | '\''));
                let Some(quote) = quote else { return Ok(Value::String(without_comment.into())) };
                let inner = &self.value[1..];
                let escaped = format!("\\{quote}");
                let end = inner.match_indices(quote).map(|(i, _)| i).find(|&i| !inner[..i].ends_with('\\'));
                Ok(Value::String(inner[..end.ok_or_else(error)?].replace(&escaped, &quote.to_string())))
            }
            BaseType::Primitive(Primitive::Bool) => match without_comment.to_ascii_lowercase().as_str() {
                "true" | "1" => Ok(Value::Bool(true)),
                "false" | "0" => Ok(Value::Bool(false)),
                _ => Err(error()),
            },
            BaseType::Primitive(Primitive::F32 | Primitive::F64) => {
                without_comment.parse().map(Value::F64).map_err(|_| error())
            }
            BaseType::Primitive(_) => parse_integer(without_comment).ok_or_else(error),
            BaseType::Message(_) => Err(error()),
        }
    }
}

/// 同 Python `int(text)` 与 `int(text, 0)`: 十进制, 或带 `0x` / `0o` / `0b` 前缀.
fn parse_integer(text: &str) -> Option<Value<'static>> {
    let text = text.replace('_', "").to_ascii_lowercase();
    let (sign, digits) = match text.strip_prefix('-') {
        Some(digits) => ("-", digits),
        None => ("", text.strip_prefix('+').unwrap_or(&text)),
    };
    let prefixed = |prefix, radix| digits.strip_prefix(prefix).map(|digits| (digits, radix));
    let (digits, radix) = prefixed("0x", 16).or(prefixed("0o", 8)).or(prefixed("0b", 2)).unwrap_or((digits, 10));
    let number = i128::from_str_radix(&format!("{sign}{digits}"), radix).ok()?;
    i64::try_from(number).map(Value::I64).or_else(|_| u64::try_from(number).map(Value::U64)).ok()
}

#[derive(Clone, Debug)]
pub struct MessageDef {
    /// `包/msg/类型`
    pub name: String,
    pub fields: Vec<Field>,
    pub constants: Vec<Constant>,
    /// `.msg` 文本 (内置类型已去掉注释)
    pub text: String,
    /// 原文无字段: `fields` 只有补的占位字段, 线上占 1 字节, 值树里不出现 (同 rclpy)
    pub is_empty: bool,
}

impl MessageDef {
    /// 值树里的字段 (空消息没有).
    pub fn value_fields(&self) -> &[Field] {
        if self.is_empty { &[] } else { &self.fields }
    }
}

const EMPTY_MESSAGE_FIELD: &str = "structure_needs_at_least_one_member";

/// 解析一条 `.msg`. `name` 为 `包/msg/类型` (也接受 `包/类型`); `.srv` 与 `.action` 拆出的各段用
/// `包/srv/类型_Request`, `包/action/类型_Goal` 等名.
pub fn parse(name: &str, text: &str) -> Result<MessageDef, ParseError> {
    let name = normalize_type_name(name, None).ok_or_else(|| ParseError {
        type_name: name.into(),
        line: 0,
        reason: "类型名应为 包/msg/类型".into(),
    })?;
    let package = name.split('/').next().unwrap().to_owned();
    let mut fields = Vec::new();
    let mut constants = Vec::new();
    for (index, raw) in text.lines().enumerate() {
        let error = |reason: String| ParseError { type_name: name.clone(), line: index + 1, reason };
        let line = raw.trim_start();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        // 只取类型与名字两段; 默认值与常量值可能含 `#`, 不按注释剥, 也不参与解码与 hash
        let (type_text, rest) = line.split_once(char::is_whitespace).ok_or_else(|| error("缺字段名".into()))?;
        let rest = rest.trim_start();
        let name_end = rest.find(|c: char| c.is_whitespace() || c == '=').unwrap_or(rest.len());
        let field_name = &rest[..name_end];
        if field_name.is_empty() {
            return Err(error("缺字段名".into()));
        }
        let ty = parse_field_type(type_text, &package).map_err(error)?;
        let after = rest[name_end..].trim_start();
        if let Some(value) = after.strip_prefix('=') {
            constants.push(Constant { ty, name: field_name.into(), value: value.trim().into() });
        } else {
            fields.push(Field { name: field_name.into(), ty });
        }
    }
    let is_empty = fields.is_empty();
    if is_empty {
        fields.push(Field {
            name: EMPTY_MESSAGE_FIELD.into(),
            ty: FieldType { base: BaseType::Primitive(Primitive::U8), array: Array::Single },
        });
    }
    Ok(MessageDef { name, fields, constants, text: text.into(), is_empty })
}

/// `包/类型` 补成 `包/msg/类型`; 只有 `类型` 时按 `package` 补; `包/msg/类型`, `包/srv/类型` 与 `包/action/类型`
/// 原样. 不合法返回 None.
pub fn normalize_type_name(name: &str, package: Option<&str>) -> Option<String> {
    let parts: Vec<&str> = name.split('/').collect();
    let valid = |s: &str| !s.is_empty() && s.chars().all(|c| c.is_ascii_alphanumeric() || c == '_');
    match parts.as_slice() {
        [pkg, "msg" | "srv" | "action", ty] if valid(pkg) && valid(ty) => Some(name.into()),
        [pkg, ty] if valid(pkg) && valid(ty) => Some(format!("{pkg}/msg/{ty}")),
        [ty] if valid(ty) => package.map(|p| format!("{p}/msg/{ty}")),
        _ => None,
    }
}

fn parse_field_type(text: &str, package: &str) -> Result<FieldType, String> {
    let (base_text, array) = match text.find('[') {
        Some(open) => {
            let inner = text[open..].strip_prefix('[').and_then(|s| s.strip_suffix(']'));
            let inner = inner.ok_or_else(|| format!("数组后缀不合法: {text}"))?;
            let array = if inner.is_empty() {
                Array::Unbounded
            } else if let Some(bound) = inner.strip_prefix("<=") {
                Array::Bounded(parse_size(bound, text)?)
            } else {
                Array::Fixed(parse_size(inner, text)?)
            };
            (&text[..open], array)
        }
        None => (text, Array::Single),
    };
    let base = if let Some(p) = Primitive::parse(base_text) {
        BaseType::Primitive(p)
    } else if base_text == "string" {
        BaseType::String { bound: None }
    } else if base_text == "wstring" {
        BaseType::WString { bound: None }
    } else if let Some(bound) = base_text.strip_prefix("string<=") {
        BaseType::String { bound: Some(parse_size(bound, text)?) }
    } else if let Some(bound) = base_text.strip_prefix("wstring<=") {
        BaseType::WString { bound: Some(parse_size(bound, text)?) }
    } else {
        let full = normalize_type_name(base_text, Some(package)).ok_or_else(|| format!("类型不合法: {text}"))?;
        BaseType::Message(full)
    };
    Ok(FieldType { base, array })
}

fn parse_size(s: &str, text: &str) -> Result<usize, String> {
    s.parse().map_err(|_| format!("长度不合法: {text}"))
}
