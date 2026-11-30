//! 缓存订阅: 后台收一个话题的消息进有界缓存, 使用方随时取最新的, 最近几条, 或等 header 时刻更新的.
//!
//! - 同一会话同一话题共用一份缓存, 会话只留弱引用: 没人持有即退订 (按需发布的话题因此停发), 之后再取是新的一份
//! - 类型由发布端的 token 得知, 所以由后台任务在有发布端时才订. 发布端下线后订阅留着, 同类型的重启后直接接上;
//!   只剩别的类型 (名字或 hash 不同) 的发布端时换订那种, 已缓存的留着
//! - transient_local 的订阅也收 volatile 发布端的, 且会给后上线的发布端补历史, 所以出现 transient_local 发布端时才重订,
//!   之后不换回来. 缓存放大时 transient_local 也重订, 把历史补到新的深度
//! - 取历史的条数就是缓存深度: 深度为 1 时 zenoh-ext 不会为等历史扣住实时消息
//! - 第一次按 transient_local 订时, 若发布端正在发, 历史查询与实时消息之间可能缺几条: 查询时还没发, 发时订阅又还没传到发布端,
//!   而 zenoh-ext 发现缺了只告警就跳过, 或先交付实时的, 再把晚到的历史当旧的丢掉. 这些都还在发布端的历史里, 所以过
//!   [`HISTORY_AGAIN_DELAY`] 重订一次再取. 那时实时消息已接通, 两次合起来不缺 (仍在历史深度内的). 已按 transient_local
//!   订好之后上线的发布端没有实测到这个问题
//! - 同一订阅里每个发布端的消息已由 zenoh-ext 按序去重, 重订交替时则会重复到达, 历史也会晚于实时的到. 这时按发布端序号放回
//!   该发布端较新的那条之前, 见 [`State::insert`]: 最新一条不会退回旧的

use std::collections::VecDeque;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};
use std::time::{Duration, Instant};

use tokio::sync::{Notify, watch};

use crate::session::{Session, topic_info};
use crate::transport::{self, Endpoint, Qos, RawSample, RawSubscriber, Transport};
use crate::{Error, Message, Registry, TopicInfo, shm};

/// 图变化通知之外, 每隔这么久也重查一次发布端 (兜底, 并重试失败的订阅)
const RESCAN_INTERVAL: Duration = Duration::from_millis(500);
/// 第一次按 transient_local 订阅后过这么久再取一次历史. 要比订阅经 router 传到发布端的时间长, 局域网上是毫秒级
const HISTORY_AGAIN_DELAY: Duration = Duration::from_millis(500);
/// 记住最近这么多个发布端的最新序号: 只需盖住重订交替时还在发的
const PUBLISHERS_MAX: usize = 64;

/// 一个会话上各话题的缓存 (话题名 -> 缓存). 会话的克隆与快照共用.
pub(crate) type Caches = Mutex<Vec<(String, Weak<Inner>)>>;

/// 一个话题的缓存. 克隆共享.
#[derive(Clone)]
pub struct Cache {
    inner: Arc<Inner>,
}

pub(crate) struct Inner {
    store: Arc<Store>,
    /// 后台任务已按当时的发布端处理过一遍. 后台任务持发送端, 据接收端全没了得知该退订
    ready: watch::Receiver<bool>,
}

struct Store {
    topic: String,
    registry: Arc<Registry>,
    state: Mutex<State>,
    /// 收到消息或得知类型时通知
    changed: Notify,
    /// 缓存放大时通知后台任务
    deepened: Notify,
}

#[derive(Default)]
struct State {
    depth: usize,
    /// 从旧到新, 至多 `depth` 条
    entries: VecDeque<Entry>,
    /// 各发布端 (gid) 收到过的最大序号, 最近收到的在后
    last_sequences: VecDeque<([u8; 16], i64)>,
    /// 所订的发布端的类型
    info: Option<Arc<TopicInfo>>,
}

struct Entry {
    /// 发布端 gid 与序号
    source: Option<([u8; 16], i64)>,
    message: Arc<Message>,
}

impl Session {
    /// `topic` 的缓存, 留最近 `depth` 条 (至少 1). 还没有发布端也能建, 上线即订; 现在就有的, 返回时已订上
    /// (订阅失败则告警并在后台重试).
    ///
    /// 本会话 (含克隆与 [`Session::snapshot`]) 对同一话题得到同一份, 深度取各次的最大值, 类型定义用首次的.
    /// 全部 [`Cache`] drop 后退订.
    pub async fn cache(&self, topic: &str, depth: usize) -> Result<Cache, Error> {
        if depth == 0 {
            return Err(Error::InvalidArgument("缓存深度至少为 1".into()));
        }
        let topic = transport::qualify_topic(self.transport(), topic)?;
        let cache = {
            let mut caches = self.caches().lock().unwrap_or_else(PoisonError::into_inner);
            caches.retain(|(_, cache)| cache.strong_count() > 0);
            let existing = caches.iter().find(|(name, _)| *name == topic).and_then(|(_, cache)| cache.upgrade());
            let inner = match existing {
                Some(inner) => inner,
                None => {
                    let inner = Inner::start(self, topic.clone(), depth);
                    caches.push((topic, Arc::downgrade(&inner)));
                    inner
                }
            };
            Cache { inner }
        };
        cache.inner.store.deepen(depth);
        // 出错即后台任务已结束, 只在运行时关闭时有
        let _ = cache.inner.ready.clone().wait_for(|ready| *ready).await;
        Ok(cache)
    }
}

impl Inner {
    fn start(session: &Session, topic: String, depth: usize) -> Arc<Inner> {
        let store = Arc::new(Store {
            topic,
            registry: session.registry(),
            state: Mutex::new(State { depth, ..State::default() }),
            changed: Notify::new(),
            deepened: Notify::new(),
        });
        let (ready_tx, ready) = watch::channel(false);
        tokio::spawn(run(session.transport().clone(), store.clone(), ready_tx));
        Arc::new(Inner { store, ready })
    }
}

impl Cache {
    /// 带首 `/` 的话题名.
    pub fn topic(&self) -> &str {
        &self.inner.store.topic
    }

    /// 最新一条, 还没收到过为 None.
    pub fn latest(&self) -> Option<Arc<Message>> {
        self.inner.store.state().entries.back().map(|entry| entry.message.clone())
    }

    /// 最近至多 `count` 条, 从旧到新.
    pub fn history(&self, count: usize) -> Vec<Arc<Message>> {
        let state = self.inner.store.state();
        let skipped = state.entries.len().saturating_sub(count);
        state.entries.iter().skip(skipped).map(|entry| entry.message.clone()).collect()
    }

    /// 缓存里最早到达的, Header.stamp 严格晚于 `stamp_ns` (Unix 纳秒) 的一条; 没有就等, 到时限为 None.
    /// 不保证逐条不漏: 等的期间也可能有消息被挤出缓存.
    ///
    /// 还没有过发布端 (类型未知) 时也等. 得知的类型没有 Header, 或解不了 (没有定义, hash 不符) 因而取不到 stamp,
    /// 为 [`Error::InvalidArgument`].
    pub async fn wait_newer(&self, stamp_ns: i64, timeout: Duration) -> Result<Option<Arc<Message>>, Error> {
        let store = &self.inner.store;
        let found = tokio::time::timeout(timeout, async {
            loop {
                let changed = store.changed.notified();
                tokio::pin!(changed);
                // 先登记再查, 查的同时到的也会唤醒
                changed.as_mut().enable();
                if let Some(found) = store.first_newer(stamp_ns).transpose() {
                    return found;
                }
                changed.await;
            }
        });
        match found.await {
            Ok(found) => found.map(Some),
            Err(_) => store.first_newer(stamp_ns),
        }
    }
}

impl Store {
    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn first_newer(&self, stamp_ns: i64) -> Result<Option<Arc<Message>>, Error> {
        let state = self.state();
        let Some(info) = &state.info else { return Ok(None) };
        let problem = match info.decodability.reason() {
            Some(reason) => Some(format!("解不了: {reason}")),
            None if !self.registry.has_header(&info.type_name) => Some("没有 Header".into()),
            None => None,
        };
        if let Some(problem) = problem {
            let text = format!("{} 的类型 {} {problem}, 不能按 header.stamp 等新消息", self.topic, info.type_name);
            return Err(Error::InvalidArgument(text));
        }
        let mut messages = state.entries.iter().map(|entry| &entry.message);
        Ok(messages.find(|message| message.sample_time_ns.is_some_and(|stamp| stamp > stamp_ns)).cloned())
    }

    /// 深度放大到 `depth`; 已不小于则不变.
    fn deepen(&self, depth: usize) {
        let mut state = self.state();
        if depth > state.depth {
            state.depth = depth;
            self.deepened.notify_one();
        }
    }

    fn on_sample(&self, info: &TopicInfo, sample: RawSample) {
        let source = sample.attachment.map(|a| (a.gid, a.sequence));
        let message = Arc::new(Message::new(info, sample, self.registry.clone()));
        self.state().insert(Entry { source, message });
        self.changed.notify_waiters();
    }
}

impl State {
    /// 放进新到的一条, 满了挤掉最旧的. 序号不大于该发布端已到过的 (重复的, 或晚到的历史) 不当作新的:
    /// 放到该发布端较新的一条之前, 没有较新的就丢掉. 缓存满时只能换掉最旧的一条, 且它须是同一发布端更旧的, 否则也丢掉:
    /// 免得已挤出去的重复到达时, 又挤掉别的发布端的. 没有序号 (不是 rmw_zenoh 格式的发布端) 的总当作新的.
    fn insert(&mut self, entry: Entry) {
        let Some((gid, sequence)) = entry.source else { return self.push(entry) };
        let known = self.last_sequences.iter().position(|(known, _)| *known == gid);
        let last = known.and_then(|index| self.last_sequences.remove(index)).map(|(_, last)| last);
        self.last_sequences.push_back((gid, last.map_or(sequence, |last| last.max(sequence))));
        if self.last_sequences.len() > PUBLISHERS_MAX {
            self.last_sequences.pop_front();
        }
        if last.is_none_or(|last| sequence > last) {
            return self.push(entry);
        }
        let not_older = |entry: &Entry| entry.source.is_some_and(|(g, s)| g == gid && s >= sequence);
        let Some(index) = self.entries.iter().position(not_older) else { return };
        if self.entries[index].source == entry.source {
            return;
        }
        if self.entries.len() < self.depth {
            self.entries.insert(index, entry);
        } else if self.entries[0].source.is_some_and(|(g, s)| g == gid && s < sequence) {
            self.entries.insert(index, entry);
            self.entries.pop_front();
        }
    }

    fn push(&mut self, entry: Entry) {
        if self.entries.len() >= self.depth {
            self.entries.pop_front();
        }
        self.entries.push_back(entry);
    }
}

/// 当前的订阅, drop 即退订.
struct Subscribed {
    _subscriber: RawSubscriber,
    dds_type: String,
    type_hash: String,
    qos: Qos,
    /// 到这时再取一次历史; 不用再取为 None
    history_again_at: Option<Instant>,
}

impl Subscribed {
    fn has_type_of(&self, publisher: &Endpoint) -> bool {
        (&self.dds_type, &self.type_hash) == (&publisher.dds_type, &publisher.type_hash)
    }
}

/// 后台任务: 随图变化与缓存放大 (重) 订, 缓存没人持有时退订并结束.
async fn run(transport: Transport, store: Arc<Store>, ready: watch::Sender<bool>) {
    let graph_changed = transport.graph_changed();
    let mut current: Option<Subscribed> = None;
    loop {
        let changed = graph_changed.notified();
        tokio::pin!(changed);
        changed.as_mut().enable();
        if let Some((publisher, qos)) = wanted(&transport, &store, current.as_ref()) {
            match subscribe(&transport, &store, &publisher, qos, current.as_ref()).await {
                // 新订阅建好后再撤旧的, 中间不漏
                Ok(new) => {
                    let old = current.replace(new);
                    let _ = tokio::task::spawn_blocking(move || drop(old)).await;
                }
                Err(error) => {
                    let topic = &store.topic;
                    shm::warn_once(format!("cache {topic}"), format!("订阅 {topic} 失败, 会一直重试: {error}"));
                }
            }
        }
        ready.send_replace(true);
        tokio::select! {
            _ = changed => {}
            _ = store.deepened.notified() => {}
            _ = tokio::time::sleep(RESCAN_INTERVAL) => {}
            _ = ready.closed() => break,
        }
    }
    let _ = tokio::task::spawn_blocking(move || drop((current, transport))).await;
}

/// 要 (重) 订时给出代表发布端与 QoS.
fn wanted(transport: &Transport, store: &Store, current: Option<&Subscribed>) -> Option<(Endpoint, Qos)> {
    let mut publishers: Vec<_> = transport.publishers().into_iter().filter(|p| p.topic == store.topic).collect();
    let current = current.filter(|current| publishers.iter().any(|p| current.has_type_of(p)));
    publishers.retain(|p| current.is_none_or(|current| current.has_type_of(p)));
    let (publisher, _) = transport::by_topic(publishers).into_values().next()?;
    let depth = store.state().depth;
    let transient_local = publisher.qos.transient_local || current.is_some_and(|current| current.qos.transient_local);
    let qos = Qos { transient_local, depth: Some(depth), ..Qos::default() };
    let is_enough = |current: &Subscribed| {
        let history_again = current.history_again_at.is_some_and(|at| at <= Instant::now());
        !transient_local || (current.qos == qos && !history_again)
    };
    (!current.is_some_and(is_enough)).then_some((publisher, qos))
}

async fn subscribe(
    transport: &Transport,
    store: &Arc<Store>,
    publisher: &Endpoint,
    qos: Qos,
    current: Option<&Subscribed>,
) -> Result<Subscribed, zenoh::Error> {
    let started = Instant::now();
    let info = Arc::new(topic_info(&store.registry, publisher, 1));
    // 历史在建立期间就会到, 先记下类型
    store.state().info = Some(info.clone());
    store.changed.notify_waiters();
    let on_sample = {
        let store = store.clone();
        move |sample| store.on_sample(&info, sample)
    };
    let subscriber = transport.subscribe(publisher, qos, on_sample).await?;
    let (dds_type, type_hash) = (publisher.dds_type.clone(), publisher.type_hash.clone());
    let history_again_at = match current {
        // 之前就是 transient_local: 这次若已过了时刻, 取的历史即是再取的那次, 否则仍到时再取 (如中途放大了缓存)
        Some(current) if current.qos.transient_local && current.has_type_of(publisher) => {
            current.history_again_at.filter(|at| *at > started)
        }
        _ => qos.transient_local.then(|| Instant::now() + HISTORY_AGAIN_DELAY),
    };
    Ok(Subscribed { _subscriber: subscriber, dds_type, type_hash, qos, history_again_at })
}
