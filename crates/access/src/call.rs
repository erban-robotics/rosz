//! 阻塞调用 (一问一答) 的失败分类, 与据以判断服务端在不在的 liveliness token 监听.
//!
//! 判定时序: 先按图查服务端, 没有就不发 ([`CallError::ServiceUnavailable`], 什么都没发生); 一旦发出, 结果就不再确定,
//! 此后的失败只有 [`CallError::Timeout`] 与 [`CallError::ServerLost`]. 发出时图里的那批服务端全部下线才算 ServerLost,
//! 调用途中另起的服务端 (如同名重启) 没收到这次请求, 不算在内.

use std::time::Duration;

use hiroz::entity::{EndpointEntity, EndpointKind, Entity, TypeInfo};
use thiserror::Error;

use crate::transport::Transport;

/// 服务端 token 消失后再等应答这么久: token 的撤销与应答走不同的 zenoh 优先级, 先发出的应答可能后到
const LATE_REPLY_GRACE: Duration = Duration::from_secs(1);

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
}

/// 某一时刻图里某服务的全部服务端 (名字, 类型名与类型 hash 都一致).
pub(crate) struct Servers {
    transport: Transport,
    service: String,
    type_info: TypeInfo,
    endpoints: Vec<EndpointEntity>,
}

impl Servers {
    pub fn now(transport: &Transport, service: &str, type_info: &TypeInfo) -> Servers {
        Servers {
            transport: transport.clone(),
            service: service.into(),
            type_info: type_info.clone(),
            endpoints: endpoints(transport, service, type_info),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.endpoints.is_empty()
    }

    /// 等到这批服务端的 token 全部消失 (不看之后才上线的), 再留出后到的应答的时间.
    pub async fn lost(&self) {
        self.transport
            .graph_until(|| {
                let alive = endpoints(&self.transport, &self.service, &self.type_info);
                !self.endpoints.iter().any(|endpoint| alive.contains(endpoint))
            })
            .await;
        tokio::time::sleep(LATE_REPLY_GRACE).await;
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
