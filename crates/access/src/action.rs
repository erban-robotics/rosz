//! action: 线上是 3 个服务 (`send_goal`, `cancel_goal`, `get_result`) 与 2 个话题 (`feedback`, `status`), 名字为
//! `<action>/_action/<端点>`. 派生类型由 `.action` 得出 (见 [`rosz_decode::action`]), 取消服务与状态话题各 action 共用.
//!
//! 本模块是两端共用的协议部分: 类型, 端点名, QoS, 协议值与 GoalInfo 的编解码.
//! [`server`] 是 server 的收发与线程, [`goals`] 是其中不碰 I/O 的规则 (状态机, 取消选择, 结果保留). [`client`] 是 client.

mod client;
mod goals;
mod server;

use std::borrow::Cow;

pub use client::{
    ActionClient, CANCEL_TIMEOUT, CancelOutcome, DoneCallback, FeedbackCallback, GoalCallbacks, GoalHandle,
};
use rosz_decode::EncodeError;
pub use server::{
    AcceptCallback, ActionHandler, ActionServer, ActionServerOptions, CancelHook, Outcome, ServerGoalHandle,
};

use crate::publish::QosProfile;
use crate::service::SrvType;
use crate::{Error, Registry, Value};

pub(crate) const STATUS_TYPE: &str = "action_msgs/msg/GoalStatusArray";
const CANCEL_TYPE: &str = "action_msgs/srv/CancelGoal";

/// status 话题的 QoS (同 `rcl_action_qos_profile_status_default`); feedback 话题用默认 QoS.
pub(crate) const STATUS_QOS: QosProfile = QosProfile { reliable: true, transient_local: true, depth: 1 };

/// goal 的 UUID.
pub type GoalId = [u8; 16];

/// goal 的状态, 值同 `action_msgs/msg/GoalStatus`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(i8)]
pub enum GoalStatus {
    /// 没有这个 goal, 线上只出现在 GetResult 的应答里; client 也用它表示不知道, 见 [`GoalHandle::status`]
    Unknown = 0,
    Accepted = 1,
    Executing = 2,
    Canceling = 3,
    Succeeded = 4,
    Canceled = 5,
    Aborted = 6,
}

impl GoalStatus {
    pub fn is_terminal(self) -> bool {
        matches!(self, Self::Succeeded | Self::Canceled | Self::Aborted)
    }

    /// 协议里的常量名, 如 `SUCCEEDED` (省去 `STATUS_`).
    pub fn name(self) -> &'static str {
        match self {
            Self::Unknown => "UNKNOWN",
            Self::Accepted => "ACCEPTED",
            Self::Executing => "EXECUTING",
            Self::Canceling => "CANCELING",
            Self::Succeeded => "SUCCEEDED",
            Self::Canceled => "CANCELED",
            Self::Aborted => "ABORTED",
        }
    }

    /// 协议值转状态, 不认识的为 None.
    fn from_value(value: &Value) -> Option<GoalStatus> {
        let value = value.as_i64()?;
        let all = [
            Self::Unknown,
            Self::Accepted,
            Self::Executing,
            Self::Canceling,
            Self::Succeeded,
            Self::Canceled,
            Self::Aborted,
        ];
        all.into_iter().find(|status| *status as i64 == value)
    }
}

/// 取消应答的返回码, 值同 `action_msgs/srv/CancelGoal`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(i8)]
pub(crate) enum CancelCode {
    None = 0,
    Rejected = 1,
    UnknownGoalId = 2,
    GoalTerminated = 3,
}

/// 一个 action 类型的运行时信息.
pub(crate) struct ActionType {
    /// `包/action/类型`
    pub name: String,
    pub result: String,
    pub feedback_message: String,
    pub send_goal: SrvType,
    pub cancel_goal: SrvType,
    pub get_result: SrvType,
}

impl ActionType {
    pub fn resolve(registry: &Registry, action_type: &str) -> Result<ActionType, Error> {
        let name = action_type.trim_matches('/');
        let load = |service: &str| SrvType::load(registry, service).ok_or_else(|| Error::UnknownType(name.into()));
        // 只有 `.action` 会登记 `包/action/类型_SendGoal`
        Ok(ActionType {
            send_goal: load(&format!("{name}_SendGoal"))?,
            cancel_goal: load(CANCEL_TYPE)?,
            get_result: load(&format!("{name}_GetResult"))?,
            result: format!("{name}_Result"),
            feedback_message: format!("{name}_FeedbackMessage"),
            name: name.into(),
        })
    }
}

/// `action` 的某个端点名, 如 `/fib/_action/send_goal`.
pub(crate) fn endpoint_name(action: &str, endpoint: &str) -> String {
    format!("{action}/_action/{endpoint}")
}

/// `action_msgs/msg/GoalInfo`: 在取消请求里是选择条件, 别处是一个 goal 与它被接受的时刻.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct GoalInfo {
    pub id: GoalId,
    /// Unix 纳秒
    pub stamp_ns: i64,
}

impl GoalInfo {
    pub fn to_value(self) -> Value<'static> {
        message([("goal_id", uuid_value(self.id)), ("stamp", time_value(self.stamp_ns))])
    }

    pub fn from_value(value: &Value) -> Option<GoalInfo> {
        let stamp = value.get("stamp")?;
        let (sec, nanosec) = (stamp.get("sec")?.as_i64()?, stamp.get("nanosec")?.as_i64()?);
        Some(GoalInfo { id: goal_id(value)?, stamp_ns: sec * 1_000_000_000 + nanosec })
    }
}

/// `value` 的 `goal_id` 字段.
pub(crate) fn goal_id(value: &Value) -> Option<GoalId> {
    value.get("goal_id")?.get("uuid")?.as_bytes()?.try_into().ok()
}

pub(crate) fn uuid_value(id: GoalId) -> Value<'static> {
    message([("uuid", Value::Bytes(Cow::Owned(id.to_vec())))])
}

/// Unix 纳秒转 `builtin_interfaces/msg/Time`.
pub(crate) fn time_value(ns: i64) -> Value<'static> {
    let (sec, nanosec) = (ns.div_euclid(1_000_000_000), ns.rem_euclid(1_000_000_000));
    message([("sec", Value::I64(sec)), ("nanosec", Value::I64(nanosec))])
}

pub(crate) fn message<'a, const N: usize>(fields: [(&str, Value<'a>); N]) -> Value<'a> {
    Value::Message(fields.into_iter().map(|(name, value)| (name.into(), value)).collect())
}

/// 编码错误的路径去掉外层字段 `outer`: 那一层是 rosz 包的, 使用方给的值从它之下起.
pub(crate) fn inner_error(error: EncodeError, outer: &str) -> EncodeError {
    match error {
        EncodeError::Field { path, reason } => {
            let inner = path.strip_prefix(outer).map(|rest| rest.trim_start_matches('.').to_owned());
            EncodeError::Field { path: inner.unwrap_or(path), reason }
        }
        missing => missing,
    }
}
