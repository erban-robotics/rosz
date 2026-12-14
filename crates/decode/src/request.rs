//! JSON 按定义转成值树, 命令行与查看器的写操作共用.

use serde_json::Value as Json;
use thiserror::Error;

use crate::msg::BaseType;
use crate::{DecodeError, EncodeError, Registry, Value};

/// JSON 转不成值树的原因.
#[derive(Debug, Error, PartialEq)]
pub enum RequestError {
    /// 该处应有的消息类型没有定义
    #[error("没有类型 {0} 的定义")]
    UnknownType(String),
    /// 值不合 (如 null), 带字段路径
    #[error(transparent)]
    Encode(#[from] EncodeError),
    /// 算不出类型的零值 (嵌套类型缺定义)
    #[error(transparent)]
    Decode(#[from] DecodeError),
}

/// JSON 转成类型 `type_name` 的值树, 各层消息里缺的字段填零值. 其余原样转换, 由编码校验.
pub fn to_message(registry: &Registry, type_name: &str, json: &Json) -> Result<Value<'static>, RequestError> {
    to_value(registry, Some(type_name), json, "")
}

/// `message_type` 为该处 (或其数组元素) 应有的消息类型, 不是消息则为 None.
fn to_value(
    registry: &Registry,
    message_type: Option<&str>,
    json: &Json,
    path: &str,
) -> Result<Value<'static>, RequestError> {
    let inner = |name: &str| if path.is_empty() { name.to_owned() } else { format!("{path}.{name}") };
    Ok(match json {
        Json::Null => return Err(EncodeError::Field { path: path.into(), reason: "不能为 null".into() }.into()),
        Json::Bool(v) => Value::Bool(*v),
        Json::String(v) => Value::String(v.clone()),
        Json::Number(v) => match (v.as_i64(), v.as_u64()) {
            (Some(v), _) => Value::I64(v),
            (None, Some(v)) => Value::U64(v),
            // 超出 64 位的整数也在这里, 编码时整数字段不收浮点
            (None, None) => Value::F64(v.as_f64().unwrap_or(f64::NAN)),
        },
        Json::Array(items) => {
            let item = |(i, item): (usize, &Json)| to_value(registry, message_type, item, &inner(&i.to_string()));
            Value::List(items.iter().enumerate().map(item).collect::<Result<_, _>>()?)
        }
        Json::Object(given) => {
            let unknown = || RequestError::UnknownType(message_type.unwrap_or_default().into());
            let (def, zero) = match message_type {
                Some(name) => (Some(registry.get(name).ok_or_else(unknown)?), registry.zero_value(name)?),
                None => (None, Value::Message(Vec::new())),
            };
            let Value::Message(mut fields) = zero else { unreachable!("消息的零值是消息") };
            for (name, json) in given {
                let field = def.and_then(|def| def.value_fields().iter().find(|field| *field.name == **name));
                let message_type = field.and_then(|field| match &field.ty.base {
                    BaseType::Message(name) => Some(name.as_str()),
                    _ => None,
                });
                let value = to_value(registry, message_type, json, &inner(name))?;
                match fields.iter_mut().find(|(known, _)| **known == **name) {
                    Some((_, zero)) => *zero = value,
                    None => fields.push((name.as_str().into(), value)),
                }
            }
            Value::Message(fields)
        }
    })
}
