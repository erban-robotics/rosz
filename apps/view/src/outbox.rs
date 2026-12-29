//! 一个 WebSocket 连接的发送背压: 每个订阅一个发送队列, 连接的发送循环从中取帧.
//!
//! - 大消息 (图像, 点云, 视频包, 激光扫描, 见 [`LARGE_TYPES`]) 每路只留最新一条; 该路没有待发帧时, 连接待发字节
//!   (各队列里的加正在发的) 低于 [`LARGE_PENDING_LIMIT`] 才入队, 否则丢掉. 降帧是常态, 不通知
//! - 仅留最新的低频大栅格 (`nav_msgs/msg/OccupancyGrid`, 见 [`LATEST_ONLY_TYPES`]) 同样只留最新一条且排在低优先级,
//!   但空队列时无条件入队, 不按 [`LARGE_PENDING_LIMIT`] 丢弃, 保证只发一次的 `transient_local` `/map` 必达
//! - 其余每路为约 [`SMALL_QUEUE_SPAN`] 的有界队列 (按接收时间, 另有条数上限); 满了丢最旧的, 累计条数在该路下一帧前以
//!   status 帧 (`dropped` 字段) 告知前端, 前端据此记一次不连续
//! - 发送次序: 先轮流发各路小消息, 再轮流发大消息 (含仅留最新), 图像和代价地图不挡在小消息前面
//!
//! 转发任务往这里推不等待, rosz 订阅的接收队列 (rosz-access 里满丢新) 因此总被及时取走, 不会在那里丢.

use std::collections::{BTreeMap, VecDeque};
use std::sync::Mutex;

use serde_json::{Value as Json, json};
use tokio::sync::Notify;

/// 只留最新一条且拥塞时可降帧的大消息类型: 单条大或高频流, 晚到的旧帧没有用
const LARGE_TYPES: [&str; 5] = [
    "sensor_msgs/msg/CompressedImage",
    "sensor_msgs/msg/Image",
    "sensor_msgs/msg/PointCloud2",
    "sensor_msgs/msg/LaserScan",
    "foxglove_msgs/msg/CompressedVideo",
];
/// 只留最新一条但空队列必达的低优先级类型: 避免拥塞时丢掉只发一次的 transient_local 地图
const LATEST_ONLY_TYPES: [&str; 1] = ["nav_msgs/msg/OccupancyGrid"];
/// 连接待发字节达到这么多时新的可丢大消息不入队 (约两帧 720p 原始彩色)
const LARGE_PENDING_LIMIT: usize = 4 << 20;
/// 小消息队列留的时长 (纳秒, 按接收时间): 超出即丢最旧的
const SMALL_QUEUE_SPAN: i64 = 1_000_000_000;
/// 小消息队列的条数上限 (时长之外的兜底, 防高频话题攒太多)
const SMALL_QUEUE_LIMIT: usize = 2000;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Policy {
    Small,
    LatestOnly,
    DroppableLarge,
}

impl Policy {
    fn of(type_name: &str) -> Self {
        if LARGE_TYPES.contains(&type_name) {
            Self::DroppableLarge
        } else if LATEST_ONLY_TYPES.contains(&type_name) {
            Self::LatestOnly
        } else {
            Self::Small
        }
    }

    fn is_low_priority(self) -> bool {
        self != Self::Small
    }
}

/// 发送循环取出的下一项
pub enum Outgoing {
    /// 某路丢了帧的通知 (status 文本帧)
    Dropped(Json),
    /// 数据帧 (MessageData 二进制)
    Frame(Vec<u8>),
}

struct Queue {
    /// 第几次 open 建的; 同一订阅号重订后旧转发任务的迟到帧按它认出来丢掉
    generation: u64,
    topic: String,
    policy: Policy,
    /// (接收时间纳秒, 帧)
    frames: VecDeque<(i64, Vec<u8>)>,
    dropped: u64,
}

#[derive(Default)]
struct State {
    /// 订阅号 -> 队列; 有序, 轮流取时次序稳定
    queues: BTreeMap<u32, Queue>,
    /// 各队列里待发的字节
    queued_bytes: usize,
    /// 正在发的帧的字节 (发完由 [`Outbox::sent`] 清零)
    in_flight: usize,
    /// 小消息与大消息各自上次取到的订阅号, 轮流取从它之后开始
    cursors: [u32; 2],
    /// 上次 open 给的世代号
    generation: u64,
}

impl State {
    /// 去掉一个队列时从待发字节里减掉它剩下的帧
    fn discard(&mut self, queue: &Queue) {
        self.queued_bytes -= queue.frames.iter().map(|(_, f)| f.len()).sum::<usize>();
    }
}

#[derive(Default)]
pub struct Outbox {
    state: Mutex<State>,
    ready: Notify,
}

impl Outbox {
    /// 新订阅 (或同一订阅号重订) 建一个空队列, 返回其世代号; 转发任务推帧时带上, 不是当前世代的丢弃
    pub fn open(&self, subscription: u32, topic: &str, type_name: &str) -> u64 {
        let mut state = self.state.lock().unwrap();
        state.generation += 1;
        let generation = state.generation;
        let queue = Queue {
            generation,
            topic: topic.into(),
            policy: Policy::of(type_name),
            frames: VecDeque::new(),
            dropped: 0,
        };
        if let Some(previous) = state.queues.insert(subscription, queue) {
            state.discard(&previous);
        }
        generation
    }

    /// 退订: 丢掉该路待发的帧
    pub fn close(&self, subscription: u32) {
        let mut state = self.state.lock().unwrap();
        if let Some(queue) = state.queues.remove(&subscription) {
            state.discard(&queue);
        }
    }

    /// 转发任务推一帧; 不等待. 订阅已关掉或已重订 (`generation` 不是当前的) 的丢弃
    pub fn push(&self, subscription: u32, generation: u64, receive_time_ns: i64, frame: Vec<u8>) {
        let mut guard = self.state.lock().unwrap();
        let state = &mut *guard;
        let pending = state.queued_bytes + state.in_flight;
        let Some(queue) = state.queues.get_mut(&subscription).filter(|q| q.generation == generation) else { return };
        let len = frame.len();
        match queue.policy {
            Policy::DroppableLarge | Policy::LatestOnly => match queue.frames.front_mut() {
                // 换成最新的, 待发字节只差两帧之差
                Some(old) => {
                    state.queued_bytes = state.queued_bytes - old.1.len() + len;
                    *old = (receive_time_ns, frame);
                }
                None if queue.policy == Policy::LatestOnly || pending < LARGE_PENDING_LIMIT => {
                    state.queued_bytes += len;
                    queue.frames.push_back((receive_time_ns, frame));
                }
                None => return,
            },
            Policy::Small => {
                queue.frames.push_back((receive_time_ns, frame));
                state.queued_bytes += len;
                while let Some((oldest, _)) = queue.frames.front()
                    && (receive_time_ns - oldest > SMALL_QUEUE_SPAN || queue.frames.len() > SMALL_QUEUE_LIMIT)
                {
                    let (_, old) = queue.frames.pop_front().unwrap();
                    state.queued_bytes -= old.len();
                    queue.dropped += 1;
                }
            }
        }
        drop(guard);
        self.ready.notify_one();
    }

    /// 等下一项. 取出数据帧后须在发完时调 [`Outbox::sent`]. 可在 `select!` 里用: 只在等待处让出, 取出后不再让出
    pub async fn next(&self) -> Outgoing {
        loop {
            if let Some(item) = self.take() {
                return item;
            }
            self.ready.notified().await;
        }
    }

    /// 上一个数据帧发完了
    pub fn sent(&self) {
        self.state.lock().unwrap().in_flight = 0;
    }

    fn take(&self) -> Option<Outgoing> {
        let mut guard = self.state.lock().unwrap();
        let state = &mut *guard;
        // 先小后大 (含仅留最新); 同类里从上次那路之后轮流
        let (pick, low_priority) = [false, true].into_iter().find_map(|low_priority| {
            let cursor = state.cursors[low_priority as usize];
            let ready = |(id, queue): (&u32, &Queue)| {
                (queue.policy.is_low_priority() == low_priority && !queue.frames.is_empty()).then_some(*id)
            };
            let pick = state
                .queues
                .range(cursor + 1..)
                .find_map(ready)
                .or_else(|| state.queues.range(..=cursor).find_map(ready));
            pick.map(|pick| (pick, low_priority))
        })?;
        let queue = state.queues.get_mut(&pick).unwrap();
        if queue.dropped > 0 {
            let dropped = std::mem::take(&mut queue.dropped);
            return Some(Outgoing::Dropped(json!({
                "op": "status",
                "level": 1,
                "message": format!("{} 已丢 {dropped} 条 (前端处理不过来)", queue.topic),
                "subscriptionId": pick,
                "dropped": dropped,
            })));
        }
        let (_, frame) = queue.frames.pop_front().unwrap();
        state.queued_bytes -= frame.len();
        state.in_flight = frame.len();
        state.cursors[low_priority as usize] = pick;
        Some(Outgoing::Frame(frame))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn take_frame(outbox: &Outbox) -> Option<Vec<u8>> {
        match outbox.take()? {
            Outgoing::Frame(frame) => {
                outbox.sent();
                Some(frame)
            }
            Outgoing::Dropped(_) => panic!("不应产生 dropped 通知"),
        }
    }

    #[test]
    fn occupancy_grid_replaces_without_drop_and_always_enqueues_when_empty() {
        let outbox = Outbox::default();
        let scan_gen = outbox.open(1, "/scan", "sensor_msgs/msg/LaserScan");
        let map_gen = outbox.open(2, "/map", "nav_msgs/msg/OccupancyGrid");

        // 先用 LaserScan 占满超过 4 MB 的待发字节
        outbox.push(1, scan_gen, 1, vec![1u8; LARGE_PENDING_LIMIT + 1]);
        // 空队列的 OccupancyGrid 仍必须无条件入队, 以免只发一次的 /map 丢失
        outbox.push(2, map_gen, 2, vec![2u8; 16]);
        // 再推一帧 OccupancyGrid 应覆盖旧帧且不产生 dropped 通知
        outbox.push(2, map_gen, 3, vec![3u8; 16]);
        // 新的 LaserScan 在超上限且已有帧时会覆盖, 空队列超上限时会被丢弃
        assert_eq!(take_frame(&outbox).unwrap().len(), LARGE_PENDING_LIMIT + 1);
        assert_eq!(take_frame(&outbox).unwrap(), vec![3u8; 16]);
        assert!(outbox.take().is_none());
    }

    #[test]
    fn laser_scan_drops_when_pending_exceeds_limit() {
        let outbox = Outbox::default();
        let map_gen = outbox.open(1, "/map", "nav_msgs/msg/OccupancyGrid");
        let scan_gen = outbox.open(2, "/scan", "sensor_msgs/msg/LaserScan");

        outbox.push(1, map_gen, 1, vec![1u8; LARGE_PENDING_LIMIT + 1]);
        outbox.push(2, scan_gen, 2, vec![2u8; 16]);
        assert_eq!(take_frame(&outbox).unwrap().len(), LARGE_PENDING_LIMIT + 1);
        assert!(outbox.take().is_none());
    }

    #[test]
    fn small_topic_has_priority_over_grid_and_scan() {
        let outbox = Outbox::default();
        let map_gen = outbox.open(1, "/map", "nav_msgs/msg/OccupancyGrid");
        let scan_gen = outbox.open(2, "/scan", "sensor_msgs/msg/LaserScan");
        let tf_gen = outbox.open(3, "/tf", "tf2_msgs/msg/TFMessage");

        outbox.push(1, map_gen, 1, vec![10]);
        outbox.push(2, scan_gen, 2, vec![20]);
        outbox.push(3, tf_gen, 3, vec![30]);
        assert_eq!(take_frame(&outbox).unwrap(), vec![30]);
        assert_eq!(take_frame(&outbox).unwrap(), vec![10]);
        assert_eq!(take_frame(&outbox).unwrap(), vec![20]);
    }
}
