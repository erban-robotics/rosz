//! `call` 与 `send-goal` 共用: 定类型, 读 JSON, 按定义转成值树.

use std::collections::{BTreeMap, BTreeSet};
use std::io::{IsTerminal, Read};
use std::time::Duration;

use rosz_access::{EncodeError, Error, Registry, Value, candidates};
use serde_json::Value as Json;

use crate::Failure;

/// 对谁调, 发什么.
#[derive(clap::Args)]
pub struct Target {
    /// 服务名或 action 名
    pub name: String,
    /// 请求或 goal 的 JSON 对象, 不给则从 stdin 读到 EOF. 缺的字段填零值 (嵌套消息与数组里的消息也是), 全取零值写 '{}'
    #[arg(value_name = "JSON")]
    pub request: Option<String>,
    /// 类型, 如 std_srvs/srv/SetBool 或 test_msgs/action/Fibonacci. 默认取在线 server 的
    #[arg(long = "type")]
    pub type_name: Option<String>,
}

impl Target {
    /// 给了 `--type` 就用它, 否则从 `known` (图里各名字的类型) 里取. `kind` 为 "服务" 或 "action".
    pub fn resolve_type(&self, kind: &str, known: &BTreeMap<String, BTreeSet<String>>) -> Result<String, Failure> {
        if let Some(type_name) = &self.type_name {
            return Ok(type_name.clone());
        }
        let name = format!("/{}", self.name.trim_matches('/'));
        let Some(types) = known.get(&name) else {
            let candidates = candidates(&name, known.keys().map(String::as_str));
            let hint = match candidates.as_slice() {
                [] => String::new(),
                candidates => format!(", 是否要找: {}", candidates.join(", ")),
            };
            let text =
                format!("没有在线的{kind} {name}, 查不到类型 (可用 --type 指定, 但也要有 server 在线才能调){hint}");
            return Err(Failure::new("unknown_name", text).with_candidates(candidates));
        };
        let types: Vec<String> = types.iter().cloned().collect();
        match types.as_slice() {
            [only] => Ok(only.clone()),
            [] => Err(Failure::usage("unknown_type", format!("{name} 的 server 没有带上类型, 用 --type 指定"))),
            _ => {
                let text = format!("{name} 有几种类型的 server: {}; 用 --type 指定一种", types.join(", "));
                Err(Failure::usage("ambiguous_type", text).with_candidates(types))
            }
        }
    }
}

pub fn parse_timeout(text: &str) -> Result<Duration, String> {
    let timeout = text.parse().ok().and_then(|sec| Duration::try_from_secs_f64(sec).ok());
    timeout.filter(|timeout| !timeout.is_zero()).ok_or_else(|| "应为大于 0 的秒数".into())
}

/// 读 JSON. 什么都没给时报用法错而不当作零值: 漏写参数不该触发动作.
pub fn read(argument: Option<String>) -> Result<Json, Failure> {
    let usage = |text: &str| Failure::usage("invalid_json", text);
    let mut stdin = std::io::stdin();
    let text = match argument {
        Some(text) => text,
        None if stdin.is_terminal() => String::new(),
        None => {
            let mut text = String::new();
            stdin.read_to_string(&mut text).map_err(|e| usage(&format!("读 stdin 失败: {e}")))?;
            text
        }
    };
    if text.trim().is_empty() {
        return Err(usage("没有给 JSON (参数或 stdin); 全取零值写 '{}'"));
    }
    serde_json::from_str(&text).map_err(|e| usage(&format!("不是合法的 JSON: {e}")))
}

/// JSON 转成类型 `type_name` 的值树, 各层消息里缺的字段填零值. 其余原样转换, 由编码校验.
pub fn to_message(registry: &Registry, type_name: &str, json: &Json) -> Result<Value<'static>, Error> {
    to_value(registry, Some(type_name), json, "")
}

/// `message_type` 为该处 (或其数组元素) 应有的消息类型, 不是消息则为 None.
fn to_value(registry: &Registry, message_type: Option<&str>, json: &Json, path: &str) -> Result<Value<'static>, Error> {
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
            let unknown = || Error::UnknownType(message_type.unwrap_or_default().into());
            let (def, zero) = match message_type {
                Some(name) => (Some(registry.get(name).ok_or_else(unknown)?), registry.zero_value(name)?),
                None => (None, Value::Message(Vec::new())),
            };
            let Value::Message(mut fields) = zero else { unreachable!("消息的零值是消息") };
            for (name, json) in given {
                let field = def.and_then(|def| def.value_fields().iter().find(|field| *field.name == **name));
                let message_type = field.and_then(|field| match &field.ty.base {
                    rosz_access::msg::BaseType::Message(name) => Some(name.as_str()),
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
