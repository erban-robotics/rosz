//! TF: 订阅 `/tf` 与 `/tf_static` 进缓存, 按时刻查询, 可等到查得到. 缓存与查询本身见 [`crate::transform`].

use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use tokio::sync::Notify;

use crate::session::Session;
use crate::transform::{FrameTree, SEC_NS, TransformError, TransformStamped};
use crate::transport::{self, Endpoint, Qos, RawSample, RawSubscriber, Transport};
use crate::{Error, Registry, Value, shm};

const TF_MESSAGE: &str = "tf2_msgs/msg/TFMessage";
/// `/tf` 的订阅深度, 同 tf2_ros
const TF_DEPTH: usize = 100;
/// `/tf_static` 的订阅深度. 每个发布端各留着历史, 订阅时一起到, 超过的会丢, 所以比 tf2_ros 的 100 大
const TF_STATIC_DEPTH: usize = 1000;

impl Session {
    /// 本会话 (含克隆与 [`Session::snapshot`]) 共用的 TF 缓存. 首次调用时订阅 `/tf` 与 `/tf_static` (transient_local,
    /// 先后上线的发布端的静态变换都收得到), 此后一直收. 动态变换保留 10 s, 静态的不过期, 发布端下线后也仍有效.
    pub async fn tf(&self) -> Result<TfBuffer, Error> {
        self.tf_cell().get_or_try_init(|| TfBuffer::open(self)).await.cloned()
    }
}

/// TF 缓存, 语义同 tf2. 克隆共享. 收到的变换在接收线程里直接放进来.
#[derive(Clone)]
pub struct TfBuffer {
    inner: Arc<Inner>,
}

struct Inner {
    _subscribers: Vec<RawSubscriber>,
    // 在订阅之后 drop: 先退订, 会话后关
    _transport: Transport,
    frames: Arc<Frames>,
    registry: Arc<Registry>,
}

#[derive(Default)]
struct Frames {
    tree: Mutex<FrameTree>,
    /// 每收到一条消息通知一次
    changed: Notify,
}

impl TfBuffer {
    async fn open(session: &Session) -> Result<TfBuffer, Error> {
        let (transport, registry) = (session.transport().clone(), session.registry());
        let type_info = transport::type_info(&registry, TF_MESSAGE).ok_or(Error::UnknownType(TF_MESSAGE.into()))?;
        let frames = Arc::new(Frames::default());
        let mut subscribers = Vec::new();
        for (topic, transient_local, depth) in [("/tf", false, TF_DEPTH), ("/tf_static", true, TF_STATIC_DEPTH)] {
            let qos = Qos { transient_local, depth: Some(depth), ..Qos::default() };
            // 没有发布端时也订, 所以不从图里取
            let endpoint = Endpoint {
                topic: topic.into(),
                dds_type: type_info.name.clone(),
                type_hash: type_info.hash.to_rihs_string(),
                qos,
            };
            let (frames, registry) = (frames.clone(), registry.clone());
            let on_sample = move |sample: RawSample| match registry.decode(TF_MESSAGE, &sample.payload) {
                Ok(message) => frames.insert(topic, &message, transient_local),
                Err(error) => {
                    let error = shm::explain(error, &sample.payload, topic);
                    shm::warn_once(format!("tf {topic}"), format!("{topic} 有解不了的消息, 已忽略: {error}"));
                }
            };
            subscribers.push(transport.subscribe(&endpoint, qos, on_sample).await.map_err(Error::Zenoh)?);
        }
        Ok(TfBuffer { inner: Arc::new(Inner { _subscribers: subscribers, _transport: transport, frames, registry }) })
    }

    /// 建立时会话的注册表.
    pub fn registry(&self) -> &Arc<Registry> {
        &self.inner.registry
    }

    /// 把 `source_frame` 里的坐标换到 `target_frame` 里的变换 (结果的 `frame_id` 为前者, `child_frame_id` 为后者).
    ///
    /// `time_ns` 为 None 或 0 时取链上各动态段都有的最新时刻, 否则为该时刻 (插值, 不外推); 结果的 `stamp_ns` 为所取的时刻,
    /// 链上全是静态变换时最新为 0. 现在查不到就最多等 `timeout`, 每收到变换即重查, 到时限仍查不到给出当时的
    /// [`Error::Transform`]. 坐标系名为空或以 `/` 开头 (两者同名除外), 时刻为负或超出 ROS 的 Time (int32 秒),
    /// 立即返回 [`Error::InvalidArgument`].
    pub async fn lookup(
        &self,
        target_frame: &str,
        source_frame: &str,
        time_ns: Option<i64>,
        timeout: Duration,
    ) -> Result<TransformStamped, Error> {
        let time_ns = time_ns.unwrap_or(0);
        if !(0..=i64::from(i32::MAX)).contains(&time_ns.div_euclid(SEC_NS)) {
            return Err(Error::InvalidArgument(format!("时刻 {time_ns} ns 为负, 或超出 ROS 的 Time")));
        }
        if target_frame != source_frame {
            for name in [target_frame, source_frame] {
                if name.is_empty() || name.starts_with('/') {
                    return Err(Error::InvalidArgument(format!("坐标系名 {name:?} 为空或以 / 开头")));
                }
            }
        }
        let frames = &self.inner.frames;
        let lookup = || frames.lookup(target_frame, source_frame, time_ns);
        let found = tokio::time::timeout(timeout, async {
            loop {
                let changed = frames.changed.notified();
                tokio::pin!(changed);
                // 先登记再查, 查的同时到的也会唤醒
                changed.as_mut().enable();
                if let Ok(found) = lookup() {
                    return found;
                }
                changed.await;
            }
        });
        match found.await {
            Ok(found) => Ok(found),
            Err(_) => Ok(lookup()?),
        }
    }
}

impl Frames {
    fn lookup(&self, target: &str, source: &str, time_ns: i64) -> Result<TransformStamped, TransformError> {
        self.tree.lock().unwrap_or_else(PoisonError::into_inner).lookup(target, source, time_ns)
    }

    fn insert(&self, topic: &str, message: &Value, is_static: bool) {
        let Some(Value::List(transforms)) = message.get("transforms") else { return };
        let mut tree = self.tree.lock().unwrap_or_else(PoisonError::into_inner);
        for transform in transforms.iter().filter_map(TransformStamped::from_value) {
            if let Err(reason) = tree.insert(&transform, is_static) {
                let (parent, child) = (&transform.frame_id, &transform.child_frame_id);
                let text = format!("{topic} 里 {parent:?} 到 {child:?} 的变换没有收下: {reason}");
                shm::warn_once(format!("tf {reason} {child}"), text);
            }
        }
        drop(tree);
        self.changed.notify_waiters();
    }
}
