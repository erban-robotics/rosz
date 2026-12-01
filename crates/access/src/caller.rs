//! 请求的发起方: 由请求 attachment 里的 gid 找到对应的 client token, 得知它在哪个会话上; 以及监视该会话是否下线.
//!
//! 只认得 rosz (hiroz) 的 client: 其 gid 由会话 id 与端点编号算出, 两者都在 token 里. rmw_zenoh 的 gid 是整个 token 的
//! XXH3, 算法不同, 所以 rclpy, rclcpp 与 `ros2` 命令行的请求一律认不出.
//!
//! gid 由对端自己填, 能连上 router 的程序都能冒充, 不能用来做鉴权.

use std::time::Duration;

use hiroz::attachment::GidArray;
use hiroz::entity::{EndpointKind, Entity, NodeEntity, endpoint_gid, node_to_liveliness_ke};
use tokio::sync::watch;
use zenoh::pubsub::Subscriber;
use zenoh::sample::SampleKind;

use crate::Error;
use crate::transport::Transport;

/// 请求可能先于 client 的 token 到 (两者走不同的 zenoh 优先级), 最多等 token 这么久. 通常几毫秒就到
const TOKEN_TIMEOUT: Duration = Duration::from_secs(1);
/// 开始监视时查会话在不在线的时限. 超时按已下线算
const ALIVE_TIMEOUT: Duration = Duration::from_secs(2);

/// 一个请求的发起方.
#[derive(Clone)]
pub struct Caller {
    node: NodeEntity,
    transport: Transport,
}

impl Caller {
    /// `service` 上 gid 为 `gid` 的 client. 限时等它的 token 到, 认不出为 None.
    pub(crate) async fn resolve(transport: &Transport, service: &str, gid: GidArray) -> Option<Caller> {
        let find = || {
            let clients = transport.node().graph().get_entities_by_service(EndpointKind::Client, service);
            clients.iter().find_map(|entity| match &**entity {
                Entity::Endpoint(client) if endpoint_gid(client) == Some(gid) => client.node.clone(),
                _ => None,
            })
        };
        let _ = tokio::time::timeout(TOKEN_TIMEOUT, transport.graph_until(|| find().is_some())).await;
        find().map(|node| Caller { node, transport: transport.clone() })
    }

    /// 发起方的会话 id. 同一会话上的 client 都相同, 各会话不同, 进程重启后也不同.
    pub fn session_id(&self) -> String {
        self.node.z_id.to_string()
    }

    /// 从现在起监视发起方的会话. 只是撤销这个 client 不算下线.
    pub async fn watch(&self) -> Result<SessionWatch, Error> {
        let token = node_to_liveliness_ke(&self.node).map_err(Error::Zenoh)?.0;
        let session = self.transport.node().session();
        let (gone, changes) = watch::channel(false);
        let on_gone = gone.clone();
        let on_sample = move |sample: zenoh::sample::Sample| {
            if sample.kind() == SampleKind::Delete {
                on_gone.send_replace(true);
            }
        };
        // 要 history: 否则 router 不会通知订阅之前就有的 token 下线
        let liveliness = session.liveliness();
        let subscriber = liveliness.declare_subscriber(&token).history(true).callback(on_sample).await;
        let subscriber = subscriber.map_err(Error::Zenoh)?;
        // 先订再查: 查到在线的话, 之后下线一定会收到; 已经下线的在这里查出
        let replies = session.liveliness().get(&token).timeout(ALIVE_TIMEOUT).await.map_err(Error::Zenoh)?;
        let is_alive = async { replies.recv_async().await.is_ok_and(|reply| reply.result().is_ok()) };
        if !tokio::time::timeout(ALIVE_TIMEOUT, is_alive).await.unwrap_or(false) {
            gone.send_replace(true);
        }
        Ok(SessionWatch { changes, _subscriber: subscriber, _transport: self.transport.clone() })
    }
}

/// 对一个会话的监视, 见 [`Caller::watch`]. drop 即停止监视.
///
/// 一旦判为下线就不再变回: 与 router 断开后重连的会话也算下线过 (本端断开时, 看到的其他会话都下线).
pub struct SessionWatch {
    /// 本端会话关闭后订阅的回调被释放, 通道随之关闭, 也算下线
    changes: watch::Receiver<bool>,
    _subscriber: Subscriber<()>,
    // 在订阅之后 drop
    _transport: Transport,
}

impl SessionWatch {
    pub fn is_gone(&self) -> bool {
        *self.changes.borrow() || self.changes.has_changed().is_err()
    }

    /// 等到会话下线. 可以有多方同时等.
    pub fn gone(&self) -> impl Future<Output = ()> + Send + 'static {
        let mut changes = self.changes.clone();
        async move {
            let _ = changes.wait_for(|gone| *gone).await;
        }
    }
}
