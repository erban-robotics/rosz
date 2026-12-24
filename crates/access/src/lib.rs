//! rosz 接入: 不装 ROS, 直连 Zenoh router 发现与订阅 rmw_zenoh 的 ROS 2 话题, 按内置 `.msg` 解码.
//!
//! 对外 API: [`connect`], [`Session::topics`], [`Session::services`], [`Session::actions`], [`Session::latest`], [`Session::subscribe`], [`Session::create_publisher`],
//! [`Session::collect`], [`Session::create_service`], [`Session::create_client`], [`Session::create_action_server`],
//! [`Session::create_action_client`], [`Session::tf`], [`Session::cache`].
//! 取消息的预期内失败用返回值 (超时为 `None`, 解不了的消息 [`Message::value`] 返回错误); 服务与 action 调用的失败为 [`CallError`],
//! 查不到变换为 [`TransformError`].

mod action;
mod cache;
mod call;
mod caller;
mod collect;
mod failure;
mod graph;
mod peer;
mod publish;
mod service;
mod session;
mod shm;
mod tf;
mod transform;
mod transport;

use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

pub use action::{
    AcceptCallback, ActionClient, ActionHandler, ActionServer, ActionServerOptions, CANCEL_TIMEOUT, CancelHook,
    CancelOutcome, DoneCallback, FeedbackCallback, GoalCallbacks, GoalHandle, GoalId, GoalStatus, Outcome,
    ServerGoalHandle,
};
pub use cache::Cache;
pub use call::CallError;
pub use caller::{Caller, SessionWatch};
pub use collect::{
    CollectError, CollectOptions, CollectStats, Collector, Compression, DEFAULT_CHUNK_SIZE, LatencyStats, TopicStats,
};
pub use failure::{BoxError, Failure, FailureHook, FailureKind, FailureOptions, FailureReporter};
pub use publish::{Publisher, QosProfile};
pub use rosz_decode::media::{AlignError, DepthImage, ImageKind, MediaError, RgbImage};
use rosz_decode::request::RequestError;
pub use rosz_decode::{Decodability, DecodeError, EncodeError, LoadError, Registry, Value, msg, unknown_field};
pub use service::{CALL_TIMEOUT_MAX, Client, Service, ServiceOptions};
pub use session::{DEFAULT_NODE_NAME, Session, Subscription, connect, resolve_namespace, resolve_router};
pub use shm::set_warning_hook;
pub use tf::TfBuffer;
use thiserror::Error;
pub use transform::{Transform, TransformError, TransformStamped};
use transport::RawSample;

/// 环境变量: router 地址, `--router` 未给时用
pub const ROUTER_ENV: &str = "ROSZ_ROUTER";
/// 环境变量: 只接受连入的 peer 模式所用的网卡, 参数未给时用, 见 [`Session::open_with`]
pub const PEER_INTERFACE_ENV: &str = "ROSZ_PEER_INTERFACE";
/// 环境变量: Zenoh 会话级命名空间前缀 (用于多机器人隔离), 参数未给时用, 见 [`Session::open_with`]
pub const NAMESPACE_ENV: &str = "ROSZ_NAMESPACE";

#[derive(Debug, Error)]
pub enum Error {
    #[error("未指定 Zenoh router: 用 --router 或环境变量 ROSZ_ROUTER 给出, 如 tcp/192.168.1.10:7447")]
    NoRouter,
    #[error("连不上 router {router}: {source}")]
    Connect { router: String, source: zenoh::Error },
    #[error("没有话题 {topic}{}", candidates_hint(.candidates))]
    UnknownTopic { topic: String, candidates: Vec<String> },
    #[error("没有类型 {0} 的定义 (内置或追加的 .msg 目录里都没有)")]
    UnknownType(String),
    #[error(transparent)]
    Encode(#[from] EncodeError),
    #[error(transparent)]
    Call(#[from] CallError),
    /// 查不到变换, 见 [`TfBuffer::lookup`]
    #[error(transparent)]
    Transform(#[from] TransformError),
    /// 收到的数据不合定义 (如服务应答)
    #[error(transparent)]
    Decode(#[from] DecodeError),
    /// 参数不合法 (如服务名含非法字符)
    #[error("{0}")]
    InvalidArgument(String),
    /// 建线程失败 (系统资源不足等)
    #[error("建线程失败: {0}")]
    Spawn(std::io::Error),
    #[error("zenoh: {0}")]
    Zenoh(zenoh::Error),
}

impl Error {
    /// 请求是否已经发出而结论未知 (可能已执行, 有副作用的请求不要直接重发).
    ///
    /// 只针对服务调用与 goal 的发送, 等待返回的错误 ([`Client::call`], [`ActionClient::call`], [`ActionClient::send_goal`],
    /// [`GoalHandle::result`] 一类): 对这些错误, 为 false 即什么都没发出, 或已确知没有执行 (goal 被拒绝).
    /// 其他场合的错误不按此解读: 建端点失败 (`Zenoh`), 编码请求之前的转换失败 ([`to_message`] 的 `Decode`) 等也可能为 true,
    /// 其实什么都没发出.
    pub fn is_outcome_unknown(&self) -> bool {
        match self {
            Error::Call(error) => !matches!(error, CallError::ServiceUnavailable(_) | CallError::GoalRejected(_)),
            Error::Decode(_) | Error::Zenoh(_) => true,
            Error::NoRouter
            | Error::Connect { .. }
            | Error::UnknownTopic { .. }
            | Error::UnknownType(_)
            | Error::Encode(_)
            | Error::Transform(_)
            | Error::InvalidArgument(_)
            | Error::Spawn(_) => false,
        }
    }
}

impl From<RequestError> for Error {
    fn from(error: RequestError) -> Self {
        match error {
            RequestError::UnknownType(name) => Error::UnknownType(name),
            RequestError::Encode(error) => Error::Encode(error),
            RequestError::Decode(error) => Error::Decode(error),
        }
    }
}

/// JSON 转成类型 `type_name` 的值树, 命令行与查看器的写操作共用. 见 [`rosz_decode::request::to_message`].
pub fn to_message(registry: &Registry, type_name: &str, json: &serde_json::Value) -> Result<Value<'static>, Error> {
    Ok(rosz_decode::request::to_message(registry, type_name, json)?)
}

fn candidates_hint(candidates: &[String]) -> String {
    if candidates.is_empty() { String::new() } else { format!(", 是否要找: {}", candidates.join(", ")) }
}

/// 解不了一条消息的原因.
#[derive(Debug, Error, PartialEq)]
pub enum MessageError {
    #[error("{0}")]
    NotDecodable(String),
    #[error(transparent)]
    Decode(#[from] DecodeError),
    #[error(transparent)]
    Media(#[from] MediaError),
}

/// 一个话题 (按发布端 liveliness token 汇总).
#[derive(Clone, Debug, PartialEq)]
pub struct TopicInfo {
    pub name: String,
    /// `包/msg/类型`
    pub type_name: String,
    pub type_hash: String,
    /// 发布端 transient_local: 订阅时先取发布方缓存的历史
    pub transient_local: bool,
    pub publishers: usize,
    pub decodability: Decodability,
}

/// 收到的一条消息. 值树按需解码, 原始 CDR 保留在 `payload`.
#[derive(Clone, Debug)]
pub struct Message {
    pub topic: String,
    pub type_name: String,
    /// 本机收到时刻, Unix 纳秒
    pub receive_time_ns: i64,
    /// 采样时刻 (Header.stamp), Unix 纳秒; 类型无 Header 为 None
    pub sample_time_ns: Option<i64>,
    /// 发布方发出时刻 (attachment), Unix 纳秒
    pub source_time_ns: Option<i64>,
    /// 发布端自增序号 (attachment), 每个发布端各自从 1 起
    pub sequence: Option<i64>,
    /// 含 4 字节封装头的 CDR
    pub payload: Vec<u8>,
    pub decodability: Decodability,
    registry: Arc<Registry>,
}

impl Message {
    pub(crate) fn new(topic: &TopicInfo, sample: RawSample, registry: Arc<Registry>) -> Self {
        let decodable = topic.decodability.is_ok();
        let payload = sample.payload;
        Message {
            topic: topic.name.clone(),
            type_name: topic.type_name.clone(),
            receive_time_ns: sample.receive_time_ns,
            sample_time_ns: decodable.then(|| registry.header_stamp(&topic.type_name, &payload)).flatten(),
            source_time_ns: sample.attachment.map(|a| a.source_time_ns),
            sequence: sample.attachment.map(|a| a.sequence),
            payload,
            decodability: topic.decodability.clone(),
            registry,
        }
    }

    /// 解码所用的定义.
    pub fn registry(&self) -> &Arc<Registry> {
        &self.registry
    }

    /// 解码值树.
    pub fn value(&self) -> Result<Value<'_>, MessageError> {
        if let Some(reason) = self.decodability.reason() {
            return Err(MessageError::NotDecodable(reason));
        }
        let decoded = self.registry.decode(&self.type_name, &self.payload);
        Ok(decoded.map_err(|e| shm::explain(e, &self.payload, &self.topic))?)
    }

    /// 图像消息是彩色还是深度; 非图像消息或解不了为 None.
    pub fn image_kind(&self) -> Option<ImageKind> {
        rosz_decode::media::kind(&self.type_name, &self.value().ok()?)
    }

    /// 彩色图转 RGB.
    pub fn image(&self) -> Result<RgbImage, MessageError> {
        Ok(rosz_decode::media::image(&self.type_name, &self.value()?)?)
    }

    /// 深度图转 uint16 毫米, 原分辨率.
    pub fn depth(&self) -> Result<DepthImage, MessageError> {
        Ok(rosz_decode::media::depth(&self.type_name, &self.value()?)?)
    }
}

pub(crate) fn now_ns() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_nanos() as i64)
}

/// 与 `name` 最相近的已知话题, 至多 3 个: 先取互相包含的, 再按编辑距离.
pub fn candidates<'a>(name: &str, known: impl IntoIterator<Item = &'a str>) -> Vec<String> {
    let name = name.trim_end_matches('/');
    let mut scored: Vec<(f64, &str)> = known
        .into_iter()
        .map(|k| {
            let contains = k.contains(name.trim_start_matches('/')) || name.contains(k);
            let score = strsim::normalized_levenshtein(name, k) + if contains { 1.0 } else { 0.0 };
            (score, k)
        })
        .filter(|(score, _)| *score >= 0.5)
        .collect();
    scored.sort_by(|a, b| b.0.total_cmp(&a.0).then(a.1.cmp(b.1)));
    scored.into_iter().take(3).map(|(_, k)| k.to_owned()).collect()
}
