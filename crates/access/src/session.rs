use std::env;
use std::path::Path;
use std::sync::{Arc, RwLock};
use std::time::Duration;

use tokio::sync::{OnceCell, OwnedSemaphorePermit, Semaphore, mpsc};

use crate::cache::Caches;
use crate::tf::TfBuffer;
use crate::transport::{self, Endpoint, Qos, RawSample, RawSubscriber, Transport};
use crate::{Error, LoadError, Message, NAMESPACE_ENV, ROUTER_ENV, Registry, TopicInfo, candidates, peer};

/// 未指定时会话在 ROS 图里的节点名
pub const DEFAULT_NODE_NAME: &str = "rosz";
/// 同 rmw 的 `RMW_NODE_NAME_MAX_NAME_LENGTH`
const NODE_NAME_LENGTH_MAX: usize = 255;
const DEFAULT_ROUTER_PORT: u16 = 7447;
/// 每个订阅最多留这么多条没取走的, 满了丢新到的 (消费方太慢时不无限占内存). 补取的历史不算在内: 条数本就有限, 也不占新到的位置
const SUBSCRIPTION_QUEUE: usize = 256;

/// router 地址: 参数优先, 其次环境变量 `ROSZ_ROUTER`, 都没有为 [`Error::NoRouter`].
/// 接受 `tcp/host:port`, `host:port`, `host` (端口默认 7447).
pub fn resolve_router(router: Option<&str>) -> Result<String, Error> {
    let from_env = env::var(ROUTER_ENV).ok();
    let raw = router.or(from_env.as_deref()).map(str::trim).filter(|s| !s.is_empty()).ok_or(Error::NoRouter)?;
    Ok(if raw.contains('/') {
        raw.into()
    } else if raw.contains(':') {
        format!("tcp/{raw}")
    } else {
        format!("tcp/{raw}:{DEFAULT_ROUTER_PORT}")
    })
}

/// 命名空间前缀: 参数优先, 其次环境变量 `ROSZ_NAMESPACE`. 没有或为空即不设前缀, 所以参数给空串可以不理会环境变量.
pub fn resolve_namespace(namespace: Option<&str>) -> Option<String> {
    let from_env = env::var(NAMESPACE_ENV).ok();
    namespace.or(from_env.as_deref()).map(str::trim).filter(|s| !s.is_empty()).map(Into::into)
}

/// 校验 Zenoh 会话命名空间前缀: 须为合法的无通配符 key expression, 首尾无 `/`, 不含空段或 `@` 系统保留段.
fn check_namespace(namespace: &str) -> Result<(), Error> {
    let bad_segment = namespace.starts_with('/')
        || namespace.ends_with('/')
        || namespace.split('/').any(|s| s.is_empty() || s.starts_with('@'));
    if bad_segment {
        return Err(Error::InvalidArgument(format!(
            "命名空间 {namespace:?} 不合法: 首尾不能有 `/`, 不能含空段或 `@` 开头的保留段"
        )));
    }
    let key = zenoh::key_expr::KeyExpr::try_from(namespace)
        .map_err(|e| Error::InvalidArgument(format!("命名空间 {namespace:?} 不合法: {e}")))?;
    if key.is_wild() {
        return Err(Error::InvalidArgument(format!("命名空间 {namespace:?} 不合法: 不能含通配符")));
    }
    Ok(())
}

/// 按 ROS 节点名规则 (rmw 的 `rmw_validate_node_name`) 校验.
fn check_node_name(name: &str) -> Result<(), Error> {
    let is_valid = !name.is_empty()
        && name.len() <= NODE_NAME_LENGTH_MAX
        && !name.starts_with(|c: char| c.is_ascii_digit())
        && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_');
    if is_valid {
        return Ok(());
    }
    Err(Error::InvalidArgument(format!(
        "节点名 {name:?} 不合法: 只能含字母, 数字与下划线, 不以数字开头, 长 1 到 {NODE_NAME_LENGTH_MAX}"
    )))
}

/// 连 router (默认 client, 见 [`Session::open_with`]) 并完成首轮话题发现. 用内置 `.msg`, ROS domain 取 `ROS_DOMAIN_ID` (默认 0),
/// 节点名为 [`DEFAULT_NODE_NAME`].
pub async fn connect(router: Option<&str>) -> Result<Session, Error> {
    Session::open(router, None, Registry::builtin()).await
}

/// 由代表发布端与发布端个数得话题信息.
pub(crate) fn topic_info(registry: &Registry, publisher: &Endpoint, count: usize) -> TopicInfo {
    let type_name = publisher.ros_type();
    TopicInfo {
        name: publisher.topic.clone(),
        decodability: registry.check(&type_name, Some(&publisher.type_hash)),
        type_name,
        type_hash: publisher.type_hash.clone(),
        transient_local: publisher.qos.transient_local,
        publishers: count,
    }
}

/// 一个到 router 的连接. 克隆共享同一连接.
#[derive(Clone)]
pub struct Session {
    inner: Arc<Inner>,
}

struct Inner {
    /// 首次用到时建, 快照共用
    tf: Arc<OnceCell<TfBuffer>>,
    caches: Arc<Caches>,
    transport: Transport,
    /// 整份替换: 追加目录不影响已建的端点与订阅, 它们各留一份建立时的
    registry: RwLock<Arc<Registry>>,
}

impl Session {
    /// 同 [`connect`], 可指定 domain 与注册表 (如已追加自定义 `.msg` 目录).
    pub async fn open(router: Option<&str>, domain: Option<u32>, registry: Registry) -> Result<Session, Error> {
        Session::open_as(DEFAULT_NODE_NAME, router, domain, registry).await
    }

    /// 同 [`Session::open`], 另指定节点名 (根命名空间), 会话的端点都挂在其下. 连接之前先按 ROS 节点名规则校验,
    /// 不合法为 [`Error::InvalidArgument`]. 重名不报错, 但按节点名查询的 ROS 工具分不清.
    pub async fn open_as(
        node_name: &str,
        router: Option<&str>,
        domain: Option<u32>,
        registry: Registry,
    ) -> Result<Session, Error> {
        Session::open_with(node_name, router, domain, registry, None, None).await
    }

    /// 同 [`Session::open_as`], 另指定只接受连入的 peer 模式所用的网卡与 Zenoh 会话级命名空间前缀:
    /// 网卡监听与连 router 都只经它, 同机的 peer 直连进来, 大消息走共享内存, 而本会话不主动连别的地址.
    /// 未给时分别取环境变量 `ROSZ_PEER_INTERFACE` 与 `ROSZ_NAMESPACE`, 没有或为空为不启用 (传 `Some("")` 可忽略环境变量).
    ///
    /// 网卡用不了或限时内连不上 router 为 [`Error::Connect`], 不退回 client. memlock 不是 unlimited 时告警并改走 TCP.
    pub async fn open_with(
        node_name: &str,
        router: Option<&str>,
        domain: Option<u32>,
        registry: Registry,
        peer_interface: Option<&str>,
        namespace: Option<&str>,
    ) -> Result<Session, Error> {
        check_node_name(node_name)?;
        let peer_interface = peer::resolve_interface(peer_interface);
        let namespace = resolve_namespace(namespace);
        if let Some(ns) = namespace.as_deref() {
            check_namespace(ns)?;
        }
        let endpoint = resolve_router(router)?;
        let domain = domain.or_else(|| env::var("ROS_DOMAIN_ID").ok()?.parse().ok()).unwrap_or(0);
        let transport = Transport::open(endpoint.clone(), domain, node_name.into(), peer_interface, namespace)
            .await
            .map_err(|source| Error::Connect { router: endpoint, source })?;
        let registry = RwLock::new(Arc::new(registry));
        let inner = Inner { tf: Arc::default(), caches: Arc::default(), transport, registry };
        Ok(Session { inner: Arc::new(inner) })
    }

    pub(crate) fn transport(&self) -> &Transport {
        &self.inner.transport
    }

    pub(crate) fn tf_cell(&self) -> &OnceCell<TfBuffer> {
        &self.inner.tf
    }

    pub(crate) fn caches(&self) -> &Caches {
        &self.inner.caches
    }

    /// 当前的注册表.
    pub fn registry(&self) -> Arc<Registry> {
        self.inner.registry.read().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// 追加目录下的 `.msg`, `.srv` 与 `.action` (见 [`Registry::add_dir`]), 对之后新建的端点与订阅生效, 同名类型以后加的为准.
    /// 任一目录失败则都不追加.
    pub fn add_msg_dirs(&self, dirs: impl IntoIterator<Item = impl AsRef<Path>>) -> Result<(), LoadError> {
        let mut current = self.inner.registry.write().unwrap_or_else(|e| e.into_inner());
        let mut registry = Registry::clone(&current);
        for dir in dirs {
            registry.add_dir(dir)?;
        }
        *current = Arc::new(registry);
        Ok(())
    }

    /// 同一连接, 注册表固定为当前这份: 之后在原会话上追加目录对它没有影响.
    /// 要与自己建的端点用同一份定义时, 从快照取 [`Session::registry`] 并在快照上建端点.
    pub fn snapshot(&self) -> Session {
        let inner = Inner {
            tf: self.inner.tf.clone(),
            caches: self.inner.caches.clone(),
            transport: self.inner.transport.clone(),
            registry: RwLock::new(self.registry()),
        };
        Session { inner: Arc::new(inner) }
    }

    /// 关闭连接, 其上的端点与订阅 (含克隆的会话上的) 全部失效. 不调也会在最后一个使用方 drop 时关.
    pub async fn close(&self) -> Result<(), Error> {
        self.inner.transport.close().await.map_err(Error::Zenoh)
    }

    /// 当前全部有发布端的话题, 按名字排序.
    pub fn topics(&self) -> Vec<TopicInfo> {
        self.topic_publishers().into_iter().map(|(info, _)| info).collect()
    }

    /// 每话题一个代表发布端与汇总信息.
    fn topic_publishers(&self) -> Vec<(TopicInfo, Endpoint)> {
        let registry = self.registry();
        // 代表发布端是 transient_local 的话题也标静态
        let mut out: Vec<_> = transport::by_topic(self.inner.transport.publishers())
            .into_values()
            .map(|(publisher, count)| (topic_info(&registry, &publisher, count), publisher))
            .collect();
        out.sort_by(|a, b| a.0.name.cmp(&b.0.name));
        out
    }

    /// 话题不存在时的错误, 附最相近的候选.
    fn unknown(&self, topic: &str, known: &[(TopicInfo, Endpoint)]) -> Error {
        let candidates = candidates(topic, known.iter().map(|(t, _)| t.name.as_str()));
        Error::UnknownTopic { topic: topic.into(), candidates }
    }

    /// 订阅若干话题, 同时声明订阅端 token (按需发布的话题因此开始发布).
    pub async fn subscribe(&self, topics: &[&str]) -> Result<Subscription, Error> {
        self.subscribe_with(topics, true).await
    }

    /// `needs_history` 见 [`Transport::subscribe_with`].
    async fn subscribe_with(&self, topics: &[&str], needs_history: bool) -> Result<Subscription, Error> {
        let known = self.topic_publishers();
        let mut chosen = Vec::new();
        for topic in topics {
            let normalized = transport::absolute_topic(topic);
            let found = known.iter().find(|(t, _)| t.name == normalized).ok_or_else(|| self.unknown(topic, &known))?;
            chosen.push(found.clone());
        }
        let (tx, rx) = mpsc::unbounded_channel();
        let vacancies = Arc::new(Semaphore::new(SUBSCRIPTION_QUEUE));
        let mut handles = Vec::new();
        for (info, publisher) in chosen {
            // transient_local 话题按代表发布端的深度取全它缓存的历史
            let qos = if info.transient_local {
                Qos { transient_local: true, depth: publisher.qos.depth, ..Qos::default() }
            } else {
                Qos::default()
            };
            let (tx, vacancies, registry) = (tx.clone(), vacancies.clone(), self.registry());
            let on_sample = move |sample: RawSample| {
                let permit = if sample.is_backfilled { None } else { vacancies.clone().try_acquire_owned().ok() };
                if sample.is_backfilled || permit.is_some() {
                    let _ = tx.send((Message::new(&info, sample, registry.clone()), permit));
                }
            };
            let subscribing = self.inner.transport.subscribe_with(&publisher, qos, needs_history, on_sample);
            handles.push(subscribing.await.map_err(Error::Zenoh)?);
        }
        Ok(Subscription { rx, _handles: handles })
    }

    /// 取话题的下一条消息 (transient_local 话题为缓存里最新的历史); 超时为 None.
    pub async fn latest(&self, topic: &str, timeout: Duration) -> Result<Option<Message>, Error> {
        let mut subscription = self.subscribe_with(&[topic], false).await?;
        Ok(tokio::time::timeout(timeout, subscription.recv_last()).await.ok().flatten())
    }
}

/// 订阅流; drop 即退订.
pub struct Subscription {
    /// 与消息一起排队的是它占的位置, 取走即让出
    rx: mpsc::UnboundedReceiver<(Message, Option<OwnedSemaphorePermit>)>,
    _handles: Vec<RawSubscriber>,
}

impl Subscription {
    /// 下一条消息; 连接关闭为 None.
    pub async fn recv(&mut self) -> Option<Message> {
        self.rx.recv().await.map(|(message, _)| message)
    }

    /// 等到至少一条, 再取走队列里已到的 (如一批历史), 返回最后一条.
    async fn recv_last(&mut self) -> Option<Message> {
        let mut last = self.recv().await?;
        while let Ok((message, _)) = self.rx.try_recv() {
            last = message;
        }
        Some(last)
    }
}
