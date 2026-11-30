//! 阻塞调用 (一问一答) 的失败分类, 与据以判断服务端在不在的 liveliness token 监听.
//!
//! 判定时序: 先按图查服务端, 没有就不发 ([`CallError::ServiceUnavailable`], 什么都没发生); 一旦发出, 结果就不再确定,
//! 此后的失败只有 [`CallError::Timeout`] 与 [`CallError::ServerLost`]. 发出时图里的那批服务端全部下线才算 ServerLost,
//! 调用途中另起的服务端 (如同名重启) 没收到这次请求, 不算在内.

use std::time::Duration;

use hiroz::entity::{EndpointEntity, EndpointKind, Entity, TypeInfo};
use thiserror::Error;
use zenoh::session::ZenohId;

use crate::transport::Transport;

/// 阻塞调用的失败, 各带端点名.
#[derive(Clone, Debug, PartialEq, Eq, Error)]
pub enum CallError {
    /// 发送时没有服务端 (同名, 类型与其 hash 一致): 没有发出, 什么都没发生
    #[error("{0} 没有服务端 (同名, 类型与其 hash 一致), 请求没有发出")]
    ServiceUnavailable(String),
    /// 已发出, 时限内没有应答: 结果未知
    #[error("{name} 在 {} s 内没有应答, 请求已发出, 结果未知", .timeout.as_secs_f64())]
    Timeout { name: String, timeout: Duration },
    /// 已发出, 服务端在应答前下线, 或放弃了请求 (不应答即结束): 结果未知
    #[error("{0} 的服务端在应答前下线, 请求已发出, 结果未知")]
    ServerLost(String),
    /// action server 不接受 goal (忙, 或 accept 不同意; 协议里没有原因): goal 没有执行
    #[error("{0} 拒绝了 goal, 没有执行")]
    GoalRejected(String),
    /// 时限内没有等到 goal 的接受应答或结果. 已请求取消, `cancel` 为其结论; goal 可能仍在执行或还没停下
    #[error("{name} 在 {} s 内没有给出 goal 的接受应答或结果, 已请求取消: {cancel}", .timeout.as_secs_f64())]
    GoalTimeout { name: String, timeout: Duration, cancel: String },
}

/// 某一时刻图里某服务的全部服务端 (名字, 类型名与类型 hash 都一致).
#[derive(Clone)]
pub(crate) struct Servers {
    transport: Transport,
    service: String,
    type_info: TypeInfo,
    endpoints: Vec<EndpointEntity>,
    /// 只认这个会话的应答; None 为都认
    answered_by: Option<ZenohId>,
}

impl Servers {
    pub fn now(transport: &Transport, service: &str, type_info: &TypeInfo) -> Servers {
        Servers {
            transport: transport.clone(),
            service: service.into(),
            type_info: type_info.clone(),
            endpoints: endpoints(transport, service, type_info),
            answered_by: None,
        }
    }

    /// 其中在会话 `server` 上的, 此后只认它的应答. `server` 为 None 或对不上时不变.
    pub fn on_session(mut self, server: Option<ZenohId>) -> Servers {
        let is_on = |endpoint: &EndpointEntity| endpoint.node.as_ref().map(|node| node.z_id) == server;
        if server.is_some() && self.endpoints.iter().any(is_on) {
            self.endpoints.retain(is_on);
            self.answered_by = server;
        }
        self
    }

    /// 来自会话 `server` 的应答算不算数. 应答方未知时算.
    pub fn may_have_sent(&self, server: Option<ZenohId>) -> bool {
        self.answered_by.is_none() || server.is_none() || self.answered_by == server
    }

    pub fn is_empty(&self) -> bool {
        self.endpoints.is_empty()
    }

    /// 等到这批服务端的 token 全部消失 (不看之后才上线的).
    pub async fn gone(&self) {
        self.transport.graph_until(|| !self.any_alive()).await;
    }

    /// 这批服务端里现在还有没有在线的.
    pub fn any_alive(&self) -> bool {
        let alive = endpoints(&self.transport, &self.service, &self.type_info);
        self.endpoints.iter().any(|endpoint| alive.contains(endpoint))
    }
}

fn endpoints(transport: &Transport, service: &str, type_info: &TypeInfo) -> Vec<EndpointEntity> {
    let entities = transport.node().graph().get_entities_by_service(EndpointKind::Service, service);
    let endpoints = entities.iter().filter_map(|entity| match &**entity {
        Entity::Endpoint(endpoint) => Some(endpoint),
        Entity::Node(_) => None,
    });
    endpoints.filter(|endpoint| endpoint.type_info.as_ref() == Some(type_info)).cloned().collect()
}
