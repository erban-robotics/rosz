//! 传输底座: rmw_zenoh 线协议全部交给 hiroz (keyexpr, liveliness token, attachment, transient_local 取历史).
//!
//! 本模块只按 "话题名 + DDS 类型名 + 类型 hash" 处理原始 CDR 字节, 不碰消息定义; 解码在上层.
//! 订阅, 采集, 发布, 服务共用这一层: 一个 [`Transport`] 即一个 zenoh 会话 (client 模式连 router) 上的一个 ROS 节点.

use std::collections::hash_map::Entry;
use std::collections::{BTreeMap, HashMap};
use std::num::NonZeroUsize;
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError, Weak};
use std::time::Duration;

use hiroz::Builder as _;
use hiroz::attachment::{Attachment, GidArray};
use hiroz::context::{ZContext, ZContextBuilder};
use hiroz::entity::{EndpointEntity, EndpointKind, Entity, NodeEntity, TypeHash, TypeInfo, node_to_liveliness_ke};
use hiroz::msg::{ZMessage, ZService};
use hiroz::node::ZNode;
use hiroz::pubsub::{ZPub, ZSub};
use hiroz::qos::{QosDurability, QosHistory, QosProfile, QosReliability};
use hiroz::queue::BoundedQueue;
use hiroz::service::ZServer;
use hiroz_protocol::qos as wire_qos;
use tokio::runtime::Handle;
use tokio::sync::{Notify, mpsc, watch};
use zenoh::Wait as _;
use zenoh::key_expr::KeyExpr;
use zenoh::liveliness::LivelinessToken;
use zenoh::pubsub::Subscriber;
use zenoh::query::{ConsolidationMode, Querier, Query, QueryTarget, Reply, ReplyKeyExpr};
use zenoh::sample::{Sample, SampleKind, SourceInfo};
use zenoh::session::EntityGlobalId;

use crate::{Error, Registry, now_ns, peer, shm};

/// keep_last 默认深度 (同 rclpy 默认), 订阅与发布共用
pub(crate) const DEFAULT_DEPTH: usize = 10;
/// 补取历史最多等这么久, 见 [`Drain`]. 正常只要一次往返加传历史的时间. 5 s 是估的, 没在慢链路上测过
const BACKFILL_TIMEOUT: Duration = Duration::from_secs(5);

/// 在阻塞线程池里跑 hiroz/zenoh 的同步建立调用 (`build()` 等内部 `.wait()`); 任务 panic 也折成 zenoh 错误.
pub(crate) async fn blocking<T: Send + 'static>(
    f: impl FnOnce() -> Result<T, zenoh::Error> + Send + 'static,
) -> Result<T, zenoh::Error> {
    tokio::task::spawn_blocking(f).await.map_err(|e| e.to_string())?
}

/// 话题名规范为带首 `/`, 无尾 `/` 的绝对名.
pub(crate) fn absolute_topic(name: &str) -> String {
    format!("/{}", name.trim_matches('/'))
}

/// 等到 `check` 给出 Some: 先在 `notify` 上登记再查, 之后每次通知再查. `notify` 只唤醒已登记的, 先登记再查,
/// 查的同时到的通知也会唤醒. `timeout` 为 None 时一直等; 到时限再查一次, 仍没有为 None.
pub(crate) async fn until<T>(
    notify: &Notify,
    timeout: Option<Duration>,
    mut check: impl FnMut() -> Option<T>,
) -> Option<T> {
    let found = async {
        loop {
            let notified = notify.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            if let Some(found) = check() {
                return found;
            }
            notified.await;
        }
    };
    let Some(timeout) = timeout else { return Some(found.await) };
    match tokio::time::timeout(timeout, found).await {
        Ok(found) => Some(found),
        Err(_) => check(),
    }
}

/// 注册表里的类型 (`包/msg/X` 或 `包/srv/X`, 须是规范全名) 的 hiroz 类型信息: DDS 类型名 + 由定义算的 RIHS01.
/// 没有定义或算不出 hash 为 None.
pub(crate) fn type_info(registry: &Registry, name: &str) -> Option<TypeInfo> {
    let hash = registry.rihs01(name).ok()?;
    let dds = hiroz_schema::type_name::dds_from_canonical(name)?;
    Some(TypeInfo::new(&dds, TypeHash::from_rihs_string(&hash)?))
}

/// `sensor_msgs::msg::dds_::Image_` -> `sensor_msgs/msg/Image`; 不是 ROS 类型名原样返回.
pub(crate) fn ros_type(dds_type: &str) -> String {
    hiroz_schema::type_name::ros_from_dds_strict(dds_type)
}

/// 图查询结果里的端点 (按话题或服务查到的都是端点).
fn endpoints_of(entities: Vec<Arc<Entity>>) -> Vec<EndpointEntity> {
    let endpoint = |entity: Arc<Entity>| match &*entity {
        Entity::Endpoint(endpoint) => Some(endpoint.clone()),
        Entity::Node(_) => None,
    };
    entities.into_iter().filter_map(endpoint).collect()
}

/// 按话题归并发布端: 每话题一个代表发布端与发布端个数.
/// 发布端 durability 不一时以 transient_local 的为代表: 订阅时取得到它缓存的历史.
pub(crate) fn by_topic(publishers: impl IntoIterator<Item = Endpoint>) -> HashMap<String, (Endpoint, usize)> {
    let mut out: HashMap<String, (Endpoint, usize)> = HashMap::new();
    for publisher in publishers {
        let entry = out.entry(publisher.topic.clone()).or_insert_with(|| (publisher.clone(), 0));
        entry.1 += 1;
        if publisher.qos.transient_local && !entry.0.qos.transient_local {
            entry.0 = publisher;
        }
    }
    out
}

/// 端点 QoS 里 rosz 关心的部分.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Qos {
    pub reliable: bool,
    pub transient_local: bool,
    /// keep_last 深度; None 为 keep_all
    pub depth: Option<usize>,
}

impl Default for Qos {
    /// reliable, volatile, keep_last(10)
    fn default() -> Self {
        Qos { reliable: true, transient_local: false, depth: Some(DEFAULT_DEPTH) }
    }
}

impl Qos {
    fn from_wire(qos: &wire_qos::QosProfile) -> Self {
        Qos {
            reliable: qos.reliability == wire_qos::QosReliability::Reliable,
            transient_local: qos.durability == wire_qos::QosDurability::TransientLocal,
            depth: match qos.history {
                wire_qos::QosHistory::KeepLast(depth) => Some(depth),
                wire_qos::QosHistory::KeepAll => None,
            },
        }
    }

    pub(crate) fn to_hiroz(self) -> QosProfile {
        QosProfile {
            reliability: if self.reliable { QosReliability::Reliable } else { QosReliability::BestEffort },
            durability: if self.transient_local { QosDurability::TransientLocal } else { QosDurability::Volatile },
            history: match self.depth.and_then(NonZeroUsize::new) {
                Some(depth) => QosHistory::KeepLast(depth),
                None => QosHistory::KeepAll,
            },
            ..Default::default()
        }
    }
}

/// 图里的一个话题端点 (发布端或订阅端), 取自其 liveliness token.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Endpoint {
    /// 带首 `/` 的话题名
    pub topic: String,
    /// DDS 类型名, 如 `sensor_msgs::msg::dds_::Image_`
    pub dds_type: String,
    /// `RIHS01_...`
    pub type_hash: String,
    pub qos: Qos,
}

impl Endpoint {
    /// 见 [`ros_type`].
    pub fn ros_type(&self) -> String {
        ros_type(&self.dds_type)
    }

    fn type_info(&self) -> TypeInfo {
        TypeInfo::new(&self.dds_type, TypeHash::from_rihs_string(&self.type_hash).unwrap_or(TypeHash::zero()))
    }
}

/// 收到的一条原始消息.
#[derive(Clone, Debug)]
pub(crate) struct RawSample {
    /// 含 4 字节封装头的 CDR
    pub payload: Vec<u8>,
    /// 本机收到时刻 (zenoh 回调线程里取), Unix 纳秒. 补取的历史取它后面那条实时消息的, 免得按时刻排时反而排到后面
    pub receive_time_ns: i64,
    /// 是补取的历史, 见 [`Drain`]
    pub is_backfilled: bool,
    /// 发布方 attachment; 非 rmw_zenoh 发布端可能没有
    pub attachment: Option<SampleAttachment>,
}

/// rmw_zenoh attachment 里的发布方信息.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct SampleAttachment {
    /// 发布端自增序号
    pub sequence: i64,
    /// 发布方发出时刻, Unix 纳秒
    pub source_time_ns: i64,
    /// 发布端 gid: 序号按发布端各自递增, 同一话题多个发布端 (或发布进程重启) 靠它区分
    pub gid: [u8; 16],
}

/// 原始订阅 (按类型名 + hash, 不反序列化). drop 即退订 (撤 zenoh 订阅与 liveliness token),
/// 并交付因补取历史而扣住的消息, 之后不再有回调.
pub(crate) struct RawSubscriber {
    /// 退订时取走
    sub: Option<ZSub<RawBytes, Sample, <RawBytes as ZMessage>::Serdes>>,
    /// 弱引用: 会话关闭时 zenoh 放掉回调, `on_sample` 随之释放, 使用方据此得知
    drain: Weak<Drain>,
}

impl RawSubscriber {
    /// 退订, 并等正在补取的历史都交付 (最多 [`BACKFILL_TIMEOUT`]). 先退订, 等的期间就不会又开始补取.
    pub async fn finish(mut self) {
        let (drain, sub) = (self.drain.upgrade(), self.sub.take());
        let _ = tokio::task::spawn_blocking(move || drop(sub)).await;
        // 会话已关则没有
        let Some(drain) = drain else { return };
        let is_finished = || drain.sources().values().all(Option::is_none).then_some(());
        until(&drain.backfilled, Some(BACKFILL_TIMEOUT), is_finished).await;
    }
}

impl Drop for RawSubscriber {
    fn drop(&mut self) {
        let drain = self.drain.upgrade();
        drop(self.sub.take());
        if let Some(drain) = drain {
            drain.release_all();
        }
    }
}

/// 原始订阅与发布的消息类型占位: 只走 hiroz 的 Sample 队列或发已编码的字节, 从不按它 (反) 序列化.
pub(crate) type RawBytes = Vec<u8>;

/// 原始话题发布端.
pub(crate) type RawPublisher = ZPub<RawBytes, <RawBytes as ZMessage>::Serdes>;

/// 原始字节服务类型占位: 请求与应答都是已编码的 CDR, 从不按它序列化.
pub(crate) struct RawSrv;

impl ZService for RawSrv {
    type Request = Vec<u8>;
    type Response = Vec<u8>;
}

/// 自己声明的服务 client 端点: querier, SC token 与其 gid. drop 即撤销.
pub(crate) struct ClientParts {
    pub querier: Querier<'static>,
    pub token: LivelinessToken,
    pub gid: GidArray,
}

/// 一个 zenoh 会话上的 rosz 节点. 克隆共享.
#[derive(Clone)]
pub(crate) struct Transport {
    inner: Arc<Inner>,
}

struct Inner {
    // node 先于 context drop: 先撤节点 token 再关会话
    node: ZNode,
    _context: ZContext,
}

/// 不让会话保持打开的引用.
#[derive(Clone)]
pub(crate) struct WeakTransport {
    inner: Weak<Inner>,
}

impl WeakTransport {
    /// 会话已关为 None.
    pub fn upgrade(&self) -> Option<Transport> {
        Some(Transport { inner: self.inner.upgrade()? })
    }
}

impl Transport {
    pub fn downgrade(&self) -> WeakTransport {
        WeakTransport { inner: Arc::downgrade(&self.inner) }
    }

    /// 连 router (`tcp/host:port`), 声明节点 token, 并完成首轮图发现. `node_name` 由调用方校验过.
    /// 给了 `peer_interface` 为只接受连入的 peer 模式 (见 [`peer`]), 否则为 client.
    /// 给了 `namespace` 则写入 Zenoh 会话顶层 `namespace` 配置.
    /// hiroz 的建立是同步阻塞的, 放到阻塞线程池里做.
    pub async fn open(
        endpoint: String,
        domain: u32,
        node_name: String,
        peer_interface: Option<String>,
        namespace: Option<String>,
    ) -> Result<Transport, zenoh::Error> {
        let Some(interface) = peer_interface else {
            return blocking(move || {
                let mut config = Self::client_config(&endpoint)?;
                Self::apply_namespace(&mut config, namespace.as_deref())?;
                Self::open_blocking(config, domain, &node_name)
            })
            .await;
        };
        blocking(move || {
            let uses_shm = peer::can_use_shared_memory();
            let mut config = peer::config(&endpoint, &interface, uses_shm)?;
            Self::apply_namespace(&mut config, namespace.as_deref())?;
            let transport = Self::open_blocking(config, domain, &node_name)?;
            let session = transport.node().session();
            peer::check_opened(session, &interface)?;
            std::thread::sleep(peer::DISCOVERY_WAIT);
            if uses_shm {
                peer::warn_without_shared_memory(session, transport.downgrade())?;
            }
            Ok(transport)
        })
        .await
    }

    fn client_config(endpoint: &str) -> Result<zenoh::Config, zenoh::Error> {
        let mut config = zenoh::Config::default();
        config.insert_json5("mode", "\"client\"")?;
        config.insert_json5("connect/endpoints", &format!("[\"{endpoint}\"]"))?;
        config.insert_json5("scouting/multicast/enabled", "false")?;
        Ok(config)
    }

    fn apply_namespace(config: &mut zenoh::Config, namespace: Option<&str>) -> Result<(), zenoh::Error> {
        if let Some(ns) = namespace {
            config.insert_json5("namespace", &serde_json::to_string(ns)?)?;
        }
        Ok(())
    }

    fn open_blocking(config: zenoh::Config, domain: u32, node_name: &str) -> Result<Transport, zenoh::Error> {
        let context = ZContextBuilder::default().with_domain_id(domain as usize).with_zenoh_config(config).build()?;
        let node = context.create_node(node_name).without_parameters().build()?;
        shm::check_router(node.session());
        Ok(Transport { inner: Arc::new(Inner { node, _context: context }) })
    }

    /// 本会话的 ROS 节点. 只供建连 (peer) 用, 其余模块经下面的图查询与端点声明.
    pub(crate) fn node(&self) -> &ZNode {
        &self.inner.node
    }

    /// 话题名补全为带首 `/` 的绝对名, 并检查合法.
    pub fn qualify_topic(&self, name: &str) -> Result<String, Error> {
        let node = self.inner.node.node_entity();
        hiroz::topic_name::qualify_topic_name(&absolute_topic(name), &node.namespace, &node.name)
            .map_err(|e| Error::InvalidArgument(format!("话题名 {name} 不合法: {e}")))
    }

    /// 服务或 action 名补全: 相对名按根命名空间补首 `/` (同 rclpy 在根命名空间的节点).
    pub fn qualify_service(&self, name: &str) -> Result<String, Error> {
        let node = self.inner.node.node_entity();
        hiroz::topic_name::qualify_service_name(name, &node.namespace, &node.name)
            .map_err(|e| Error::InvalidArgument(format!("名字 {name} 不合法: {e}")))
    }

    /// 图里话题 `topic` 上 `kind` 种的端点.
    pub fn topic_endpoints(&self, kind: EndpointKind, topic: &str) -> Vec<EndpointEntity> {
        endpoints_of(self.inner.node.graph().get_entities_by_topic(kind, topic))
    }

    /// 图里服务 `service` 上 `kind` 种 (server 或 client) 的端点.
    pub fn service_endpoints(&self, kind: EndpointKind, service: &str) -> Vec<EndpointEntity> {
        endpoints_of(self.inner.node.graph().get_entities_by_service(kind, service))
    }

    /// 图里出现过的服务名 (带首 `/`), 含只有 client 的.
    pub fn service_names(&self) -> Vec<String> {
        self.inner.node.graph().get_service_names_and_types().into_iter().map(|(name, _)| name).collect()
    }

    /// 当前图里全部话题发布端.
    pub fn publishers(&self) -> Vec<Endpoint> {
        let graph = self.inner.node.graph();
        graph
            .get_topic_names_and_types()
            .into_iter()
            .flat_map(|(topic, _)| graph.get_entities_by_topic(EndpointKind::Publisher, topic))
            .filter_map(|entity| match &*entity {
                Entity::Endpoint(endpoint) => {
                    let type_info = endpoint.type_info.as_ref()?;
                    Some(Endpoint {
                        topic: endpoint.topic.clone(),
                        dds_type: type_info.name.clone(),
                        type_hash: type_info.hash.to_rihs_string(),
                        qos: Qos::from_wire(&endpoint.qos),
                    })
                }
                Entity::Node(_) => None,
            })
            .collect()
    }

    /// 图变化通知 (任一 liveliness token 增删). 只唤醒已在等的: 先 `enable` 再查图, 免得漏掉.
    pub fn graph_changed(&self) -> Arc<tokio::sync::Notify> {
        self.inner.node.graph().change_notify.clone()
    }

    /// 等到图满足 `check` (给出 Some): 先查一次, 之后每次图变化再查. 时限同 [`until`].
    pub async fn graph_until<T>(&self, timeout: Option<Duration>, check: impl FnMut() -> Option<T>) -> Option<T> {
        until(&self.graph_changed(), timeout, check).await
    }

    /// 从现在起监视节点 `node` 的 token (即其会话) 是否下线: 先订其删除, 再限时 `timeout` 查它在不在, 没查到也算下线.
    /// 通道值一旦为 true 不再变回; 本会话关闭后订阅的回调被释放, 通道随之关闭. 订阅 drop 即停止监视.
    pub async fn watch_node(
        &self,
        node: &NodeEntity,
        timeout: Duration,
    ) -> Result<(Subscriber<()>, watch::Receiver<bool>), zenoh::Error> {
        let token = node_to_liveliness_ke(node)?.0;
        let session = self.inner.node.session();
        let (gone, changes) = watch::channel(false);
        let on_gone = gone.clone();
        let on_sample = move |sample: Sample| {
            if sample.kind() == SampleKind::Delete {
                on_gone.send_replace(true);
            }
        };
        // 要 history: 否则 router 不会通知订阅之前就有的 token 下线
        let subscriber = session.liveliness().declare_subscriber(&token).history(true).callback(on_sample).await?;
        // 先订再查: 查到在线的话, 之后下线一定会收到; 已经下线的在这里查出
        let replies = session.liveliness().get(&token).timeout(timeout).await?;
        let is_alive = async { replies.recv_async().await.is_ok_and(|reply| reply.result().is_ok()) };
        if !tokio::time::timeout(timeout, is_alive).await.unwrap_or(false) {
            gone.send_replace(true);
        }
        Ok((subscriber, changes))
    }

    /// 建话题发布端并声明其 liveliness token. `topic` 由 hiroz 补全.
    pub async fn declare_publisher(
        &self,
        topic: &str,
        type_info: TypeInfo,
        qos: Qos,
    ) -> Result<RawPublisher, zenoh::Error> {
        let builder = self.inner.node.create_pub_impl::<RawBytes>(topic, Some(type_info)).with_qos(qos.to_hiroz());
        blocking(move || builder.build()).await
    }

    /// 声明服务端 (queryable 与 SS token). `service` 须是补全过的服务名. `on_query` 在 zenoh 接收线程里调,
    /// 另收到应答要用的 key.
    pub async fn declare_server(
        &self,
        service: &str,
        type_info: TypeInfo,
        on_query: impl Fn(Query, &KeyExpr<'static>) + Send + Sync + 'static,
    ) -> Result<ZServer<RawSrv, ()>, zenoh::Error> {
        let builder = self.inner.node.create_service_impl::<RawSrv>(service, Some(type_info));
        let mut entity = builder.entity().clone();
        entity.topic = service.into();
        let key_expr: KeyExpr<'static> = (*self.inner.node.keyexpr_format().topic_key_expr(&entity)?).clone();
        blocking(move || builder.build_with_callback(move |query| on_query(query, &key_expr))).await
    }

    /// 声明服务 client: 用节点的实体编号, keyexpr 与 gid 自己建 querier 与 SC token. 查询超时为 `query_timeout`.
    /// `service` 须是补全过的服务名.
    pub async fn declare_client(
        &self,
        service: String,
        type_info: TypeInfo,
        query_timeout: Duration,
    ) -> Result<ClientParts, zenoh::Error> {
        let inner = self.inner.clone();
        blocking(move || {
            let node = &inner.node;
            let entity = EndpointEntity {
                id: node.next_entity_id(),
                node: Some(node.node_entity().clone()),
                kind: EndpointKind::Client,
                topic: service,
                type_info: Some(type_info),
                qos: Default::default(),
            };
            let format = node.keyexpr_format();
            let session = node.session();
            let querier = session
                .declare_querier((*format.topic_key_expr(&entity)?).clone())
                .target(QueryTarget::AllComplete)
                .consolidation(ConsolidationMode::None)
                .timeout(query_timeout)
                .wait()?;
            let token_key = (*format.liveliness_key_expr(&entity, &session.zid())?).clone();
            let token = session.liveliness().declare_token(token_key).wait()?;
            let gid = hiroz::entity::endpoint_gid(&entity).ok_or("客户端实体缺节点身份")?;
            Ok(ClientParts { querier, token, gid })
        })
        .await
    }

    /// 关闭 zenoh 会话: 其上的端点全部失效.
    pub async fn close(&self) -> Result<(), zenoh::Error> {
        self.inner.node.session().close().await
    }

    /// 按发布端的话题, 类型名, hash 订阅原始字节, 并声明订阅端 token (按需发布的话题因此开始发布).
    /// `qos.transient_local` 时先取各发布端缓存的历史. 至多各 `depth` 条, 但补取时若发布端留的比 `depth` 多, 可能再多给
    /// 至多 `depth - 1` 条. 同一发布端的按序, 不重复, 发布端正在发时建订阅也不缺, 见 [`Drain`].
    ///
    /// `on_sample` 在 zenoh 接收线程 (补取时在 tokio 线程) 里逐条调用, 不会同时调, 应尽快返回. hiroz 侧 Sample 队列
    /// (容量为 `qos.depth`) 每到一条即在通知里取空, 不积压; 只有订阅建立完成前到达超过 `depth` 条 (多个发布端的历史)
    /// 时会丢最旧的.
    pub async fn subscribe(
        &self,
        publisher: &Endpoint,
        qos: Qos,
        on_sample: impl Fn(RawSample) + Send + Sync + 'static,
    ) -> Result<RawSubscriber, zenoh::Error> {
        self.subscribe_with(publisher, qos, true, on_sample).await
    }

    /// 同 [`Transport::subscribe`], 但只要最新一条的可以让 `needs_history` 为 false: 不补取, 免得多等一次往返.
    pub async fn subscribe_with(
        &self,
        publisher: &Endpoint,
        qos: Qos,
        needs_history: bool,
        on_sample: impl Fn(RawSample) + Send + Sync + 'static,
    ) -> Result<RawSubscriber, zenoh::Error> {
        let builder = self
            .inner
            .node
            .create_sub_impl::<RawBytes>(&publisher.topic, Some(publisher.type_info()))
            .with_qos(qos.to_hiroz())
            // rmw_zenoh_cpp 0.2.13 不认 CPU buffer group: 不入组, token 与线上一致
            .with_buffer_group(hiroz::BufferGroup::Off);
        // 深度为 1 时没有更早的可补
        let backfill = (needs_history && qos.transient_local && qos.depth != Some(1)).then(|| Backfill {
            transport: Arc::downgrade(&self.inner),
            runtime: Handle::current(),
            max: qos.depth.map(|depth| depth - 1),
        });
        let drain = Arc::new(Drain {
            queue: OnceLock::new(),
            topic: publisher.topic.clone(),
            on_sample: Box::new(on_sample),
            backfill,
            sources: Mutex::default(),
            backfilled: Notify::new(),
        });
        blocking(move || {
            let notify = {
                let drain = drain.clone();
                move || drain.run()
            };
            let sub = builder.build_with_notifier(notify)?;
            if let Some(queue) = &sub.queue {
                let _ = drain.queue.set(queue.clone());
            }
            // 建立期间 (如 transient_local 历史) 已到的
            drain.run();
            Ok(RawSubscriber { sub: Some(sub), drain: Arc::downgrade(&drain) })
        })
        .await
    }
}

/// 把 hiroz 订阅队列里已到的 Sample 依次交给回调, 并补取 zenoh-ext 漏掉的历史.
///
/// 建 transient_local 订阅时, zenoh-ext 先向所有发布端取一遍历史, 得知各发布端的 token 后再各取一遍. 两遍之间若有实时消息到,
/// 它就立即交付, 而第一遍已经取到, 还没交付的都当旧的丢掉. 之后的由它按序号保证不缺不乱, 所以只会缺最前面一段.
///
/// 因此某个发布端的第一条到时, 如果不是它发的第一条 (zenoh 序号从 0 起), 就向它取更早的, 取到之前扣住它的消息, 不影响别的发布端.
/// 发布端先放进缓存再发出, 所以这时更早的都在它的缓存里, 或已被挤出: 取全与否不靠等多久. 没有 zenoh 序号的
/// (如 rmw_zenoh 的 best_effort 发布端) 不会这样漏, 不补取.
struct Drain {
    /// 订阅建好后才有
    queue: OnceLock<Arc<BoundedQueue<Sample>>>,
    topic: String,
    on_sample: Box<dyn Fn(RawSample) + Send + Sync>,
    /// 不用补取为 None
    backfill: Option<Backfill>,
    /// 多个线程同时交付时, 锁住它来保持出队顺序即回调顺序
    sources: Mutex<Sources>,
    /// 每次补取完通知
    backfilled: Notify,
}

#[derive(Clone)]
struct Backfill {
    /// 弱引用: 订阅不让会话一直开着
    transport: Weak<Inner>,
    runtime: Handle,
    /// 最多取这么多条; 不限为 None
    max: Option<usize>,
}

impl Backfill {
    /// 向 `first` 的发布端取比它更早的历史, 从旧到新. 没取全时另给原因, 已取到的照给.
    async fn fetch_before(self, key_expr: KeyExpr<'static>, first: &SourceInfo) -> (Vec<Sample>, Option<String>) {
        let (source, before) = (*first.source_id(), first.source_sn());
        // zenoh-ext 发布端缓存的查询 key 与参数
        let mut selector = format!("{key_expr}/@adv/pub/{}/{}/**?_sn=..{}", source.zid(), source.eid(), before - 1);
        if let Some(max) = self.max {
            selector.push_str(&format!(";_max={max}"));
        }
        // 不限长: 同一会话里的发布端在 get 返回前就应答完
        let (tx, mut rx) = mpsc::unbounded_channel();
        let sent = blocking(move || {
            // 会话已不在, 不用取
            let Some(transport) = self.transport.upgrade() else { return Ok(()) };
            let query = transport.node.session().get(selector).target(QueryTarget::All);
            // 回复用的是话题的 key, 且都是同一个 key
            let query = query.accept_replies(ReplyKeyExpr::Any).consolidation(ConsolidationMode::None);
            let on_reply = move |reply: Reply| drop(tx.send(reply.into_result()));
            query.timeout(BACKFILL_TIMEOUT).callback(on_reply).wait()
        });
        let mut error = sent.await.err().map(|error| error.to_string());
        let mut history = BTreeMap::new();
        while let Some(reply) = rx.recv().await {
            match reply {
                Ok(sample) => {
                    let info = sample.source_info().filter(|info| *info.source_id() == source);
                    if let Some(sn) = info.map(SourceInfo::source_sn).filter(|sn| *sn < before) {
                        history.insert(sn, sample);
                    }
                }
                Err(reply) => error = Some(reply.payload().try_to_string().unwrap_or_default().into_owned()),
            }
        }
        (history.into_values().collect(), error)
    }
}

/// 各发布端: 正在补取时为扣住的消息, 不用补取或已补取过为 None.
type Sources = HashMap<EntityGlobalId, Option<Vec<RawSample>>>;

impl Drain {
    fn sources(&self) -> MutexGuard<'_, Sources> {
        self.sources.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn run(self: &Arc<Self>) {
        let Some(queue) = self.queue.get() else { return };
        let mut sources = self.sources();
        while let Some(sample) = queue.try_recv() {
            // 先取时刻: 不把拷载荷的耗时算进去
            let raw = self.raw_sample(&sample, now_ns(), false);
            let source = self.backfill.as_ref().zip(sample.source_info());
            let Some((backfill, info)) = source else {
                (self.on_sample)(raw);
                continue;
            };
            match sources.entry(*info.source_id()) {
                Entry::Occupied(mut source) => match source.get_mut() {
                    Some(held) => held.push(raw),
                    None => (self.on_sample)(raw),
                },
                Entry::Vacant(source) if info.source_sn() == 0 => {
                    source.insert(None);
                    (self.on_sample)(raw);
                }
                Entry::Vacant(source) => {
                    source.insert(Some(vec![raw]));
                    // 另起任务: 同一会话里的发布端会在发查询的线程里直接应答
                    let key_expr = sample.key_expr().clone();
                    backfill.runtime.spawn(self.clone().backfill(backfill.clone(), key_expr, info.clone()));
                }
            }
        }
    }

    /// 取该发布端在 `first` 之前的历史, 与扣住的一起交付.
    async fn backfill(self: Arc<Self>, backfill: Backfill, key_expr: KeyExpr<'static>, first: SourceInfo) {
        let (history, error) = backfill.fetch_before(key_expr, &first).await;
        if let Some(error) = error {
            let text = format!("{} 较早的历史没有取全, 可能缺几条: {error}", self.topic);
            shm::warn_once(format!("backfill {}", self.topic), text);
        }
        let mut sources = self.sources();
        // 订阅已撤掉则没有
        if let Some(held) = sources.get_mut(first.source_id()).and_then(Option::take) {
            for sample in history {
                (self.on_sample)(self.raw_sample(&sample, held[0].receive_time_ns, true));
            }
            held.into_iter().for_each(&self.on_sample);
        }
        drop(sources);
        self.backfilled.notify_waiters();
    }

    /// 不再等补取, 交付扣住的.
    fn release_all(&self) {
        for source in self.sources().values_mut() {
            source.take().into_iter().flatten().for_each(&self.on_sample);
        }
    }

    fn raw_sample(&self, sample: &Sample, receive_time_ns: i64, is_backfilled: bool) -> RawSample {
        let payload = sample.payload().to_bytes().into_owned();
        // 采集与查看器不解码, 所以在收到时就查
        shm::check_payload(&payload, &self.topic);
        let attachment = sample.attachment().and_then(|a| Attachment::try_from(a).ok()).map(|a| SampleAttachment {
            sequence: a.sequence_number,
            source_time_ns: a.source_timestamp,
            gid: a.source_gid,
        });
        RawSample { payload, receive_time_ns, is_backfilled, attachment }
    }
}
