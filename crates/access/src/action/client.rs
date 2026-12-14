//! action client (仿 rclpy 命名, 无 executor/spin): [`Session::create_action_client`].
//!
//! 每个 goal 有一个后台任务走完协议: 发 SendGoal, 一被接受就发 GetResult (没有时限), 直到有结论. 调用方的 future 只是在等它,
//! drop 或超时都不影响它. 所以没有人持有 [`GoalHandle`] 时 goal 照常执行, 回调照常调.
//!
//! - 归属: 认 SendGoal 应答所来自的会话上的 server, 此后只认它的应答. 同名另起的 server 回的 "没有这个 goal" 不作数
//! - 下线: 只看该 server 的 token, 与 feedback 来不来无关. token 消失后再等 1 s 应答. 查询没有应答就结束而 token 还在
//!   (如与 router 的连接闪断) 时重发 GetResult: server 留着结果
//! - 状态: status 话题, 取消与取结果的应答都会推进它, 只前进不后退, 见 [`GoalHandle::status`]
//! - feedback: 按 goal id 分给各 goal, 发 SendGoal 之前就已登记, 所以早于接受应答到的也收得到
//! - 回调: feedback 与 done 在本 client 自有的一个线程里逐个调, 不影响收发与结果, 在里面可以调本 client 的任何方法
//! - 放弃 (`call` 或 `send_goal` 超时, 出错, 中途 drop, 或 [`GoalHandle::abandon`]): 后台取消到有结论为止. 还不知道接受与否时
//!   先取消一次, 被接受后再取消. 只在本进程还在时有效, 退出前用 [`ActionClient::wait_for_cancels`] 等

use std::collections::{HashMap, VecDeque};
use std::future::Future;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};
use std::thread;
use std::time::Duration;

use tokio::runtime::Handle as Runtime;
use tokio::sync::watch;
use tokio::task::JoinHandle;

use super::{
    ActionType, CancelCode, GoalId, GoalInfo, GoalStatus, STATUS_QOS, STATUS_TYPE, endpoint_name, goal_id, inner_error,
    message, uuid_value,
};
use crate::call::{CallError, Servers};
use crate::failure::panic_error;
use crate::publish::QosProfile;
use crate::service::{CALL_TIMEOUT_MAX, ClientEndpoint, QUERY_TIMEOUT, SETTLE_TIMEOUT, SrvType, qualify};
use crate::session::Session;
use crate::transport::{self, Endpoint, RawSample, RawSubscriber, Transport};
use crate::{Error, Registry, Value, shm};

/// GetResult 的查询超时, 即没有上限 (同 rmw_zenoh). 线上是 u64 毫秒, 再大会绕回
const RESULT_QUERY_TIMEOUT: Duration = Duration::from_millis(u64::MAX);

/// `call` 与 `send_goal` 失败时最多再等这么久取消的结论, 之后在后台继续. 短于 `docker stop` 的 10 s 宽限
pub const CANCEL_TIMEOUT: Duration = Duration::from_secs(5);

/// 每个 goal 待回调的 feedback 最多这么多条, 再来就丢最旧的
const FEEDBACK_QUEUE: usize = 256;

/// goal 有结果后最多再等这么久, 等已收到的 feedback 回调完. 回调卡住 (如写满的管道) 时不再等
const FEEDBACK_DELIVERY_TIMEOUT: Duration = Duration::from_secs(2);

/// feedback 载荷开头: CDR 封装头, 然后是 goal id
const FEEDBACK_GOAL_ID: std::ops::Range<usize> = 4..20;

/// 收到 feedback 时调, 参数类型为 `包/action/类型_Feedback`. panic 只记日志.
pub type FeedbackCallback = dyn Fn(Value<'static>) + Send + Sync;

/// goal 有结论后调一次, 在它已收到的 feedback 都回调完之后. 此时 [`GoalHandle::result`] 立即返回. panic 只记日志.
pub type DoneCallback = Box<dyn FnOnce(GoalHandle) + Send>;

/// 一个 goal 的回调. goal 被放弃后不再调 (正在调的除外).
#[derive(Default)]
pub struct GoalCallbacks {
    pub feedback: Option<Arc<FeedbackCallback>>,
    pub done: Option<DoneCallback>,
}

/// server 对取消请求的应答. 只有 `Canceling` 是这次取消生效了.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CancelOutcome {
    /// 已接受, goal 转为 CANCELING. 什么时候停下由 server 决定, 也可能照常完成, 以结果为准
    Canceling,
    /// 拒绝 (含 rclpy 的返回码 0 加空列表), goal 照常执行
    Rejected,
    /// server 上没有这个 goal: 还没接受, 或结束后已过期
    UnknownGoal,
    /// 已结束, 或之前的取消已接受而还没停下, 应答分不出是哪种
    Terminated,
}

impl Session {
    /// 建 action client. `action_type` 为 `包/action/类型`, 须在会话注册表里 (内置或追加目录的 `.action`).
    /// 线程与时序见所在模块的说明. 所在的 tokio 运行时要一直开着.
    pub async fn create_action_client(&self, action_type: &str, name: &str) -> Result<ActionClient, Error> {
        let registry = self.registry();
        let ActionType { name: action_type, feedback_message, send_goal, cancel_goal, get_result, .. } =
            ActionType::resolve(&registry, action_type)?;
        let transport = self.transport();
        let name = qualify(transport, name)?;
        let endpoint = |endpoint| endpoint_name(&name, endpoint);

        let (jobs, pending) = mpsc::channel();
        let routes = Arc::new(Routes { goals: Mutex::default(), jobs });
        let feedback_topic = endpoint("feedback");
        let on_feedback = {
            let routes = routes.clone();
            move |sample: RawSample| routes.feedback(sample.payload)
        };
        let feedback =
            subscribe(transport, &registry, &feedback_message, &feedback_topic, QosProfile::default(), on_feedback);
        let feedback = feedback.await?;
        let status_topic = endpoint("status");
        let on_status = {
            let (routes, registry, topic) = (routes.clone(), registry.clone(), status_topic.clone());
            move |sample: RawSample| match registry.decode(STATUS_TYPE, &sample.payload) {
                Ok(statuses) => routes.statuses(&statuses),
                Err(error) => warn_undecodable(&topic, error, &sample.payload),
            }
        };
        let status = subscribe(transport, &registry, STATUS_TYPE, &status_topic, STATUS_QOS, on_status).await?;
        let declare = |service, srv: SrvType, query_timeout| {
            ClientEndpoint::declare(transport, &registry, endpoint(service), srv, query_timeout)
        };
        let get_result = declare("get_result", get_result, RESULT_QUERY_TIMEOUT).await?;
        let cancel_goal = declare("cancel_goal", cancel_goal, QUERY_TIMEOUT).await?;
        let send_goal = declare("send_goal", send_goal, QUERY_TIMEOUT).await?;

        let decoder = registry.clone();
        thread::Builder::new()
            .name("rosz-act-cb".into())
            .spawn(move || run_callbacks(&decoder, &feedback_message, &feedback_topic, pending))
            .map_err(Error::Spawn)?;
        let inner = Inner {
            _subscribers: [feedback, status],
            send_goal,
            cancel_goal,
            get_result,
            routes,
            canceling: watch::Sender::new(0),
            runtime: Runtime::current(),
            name,
            action_type,
            registry,
            _transport: transport.clone(),
        };
        Ok(ActionClient { inner: Arc::new(inner) })
    }
}

async fn subscribe(
    transport: &Transport,
    registry: &Registry,
    type_name: &str,
    topic: &str,
    qos: QosProfile,
    on_sample: impl Fn(RawSample) + Send + Sync + 'static,
) -> Result<RawSubscriber, Error> {
    let type_info = transport::type_info(registry, type_name).ok_or_else(|| Error::UnknownType(type_name.into()))?;
    let qos = qos.to_transport();
    let publisher = Endpoint {
        topic: topic.into(),
        dds_type: type_info.name.clone(),
        type_hash: type_info.hash.to_rihs_string(),
        qos,
    };
    transport.subscribe(&publisher, qos, on_sample).await.map_err(Error::Zenoh)
}

fn warn_undecodable(topic: &str, error: rosz_decode::DecodeError, payload: &[u8]) {
    let error = shm::explain(error, payload, topic);
    shm::warn_once(format!("action {topic}"), format!("{topic} 有解不了的消息, 已忽略: {error}"));
}

/// action client. 克隆共享; 克隆与 [`GoalHandle`] 都 drop 了, 且发出的 goal 都有了结论, 即撤销端点.
#[derive(Clone)]
pub struct ActionClient {
    inner: Arc<Inner>,
}

struct Inner {
    _subscribers: [RawSubscriber; 2],
    send_goal: ClientEndpoint,
    cancel_goal: ClientEndpoint,
    get_result: ClientEndpoint,
    routes: Arc<Routes>,
    /// 放弃了而取消还没有结论的 goal 数
    canceling: watch::Sender<usize>,
    /// 跑各 goal 的后台任务
    runtime: Runtime,
    name: String,
    action_type: String,
    registry: Arc<Registry>,
    // 在端点之后 drop
    _transport: Transport,
}

impl ActionClient {
    /// 带首 `/` 的 action 名
    pub fn name(&self) -> &str {
        &self.inner.name
    }

    /// `包/action/类型`
    pub fn action_type(&self) -> &str {
        &self.inner.action_type
    }

    /// 图里有没有 server (同名, 类型与其 hash 一致; 只看 send_goal 的 SS token).
    pub fn server_is_ready(&self) -> bool {
        self.inner.send_goal.is_ready()
    }

    /// 等到有 server; `timeout` 为 None 时一直等. 超时为 false.
    pub async fn wait_for_server(&self, timeout: Option<Duration>) -> bool {
        self.inner.send_goal.wait_ready(timeout).await
    }

    /// 发 goal, 等到它结束, 给出终态与结果 (CANCELED 与 ABORTED 也算成功返回; 终态的 UNKNOWN 见 [`GoalHandle::result`]).
    /// `timeout` 为 None 时一直等它结束, 但接受与否至多等 [`CALL_TIMEOUT_MAX`].
    ///
    /// 没有发出的失败: 目标不合定义为 [`Error::Encode`], 没有 server 为 [`CallError::ServiceUnavailable`].
    /// 没有执行: [`CallError::GoalRejected`]. 结果未知: 超时为 [`CallError::GoalTimeout`], server 下线为
    /// [`CallError::ServerLost`] (goal 可能仍在执行, 也没法取消), 应答解不了为 [`Error::Decode`].
    ///
    /// 超时, 出错与中途 drop 都会放弃 goal (见 [`GoalHandle::abandon`]). 前两种最多再等 [`CANCEL_TIMEOUT`] 取消的结论才返回,
    /// drop 时不等. server 接受了取消不等于 goal 已停下: 要等它停下, 改用 [`ActionClient::send_goal`].
    pub async fn call(
        &self,
        goal: Value<'_>,
        timeout: Option<Duration>,
        feedback: Option<Arc<FeedbackCallback>>,
    ) -> Result<(GoalStatus, Value<'static>), Error> {
        let goal = self.start(goal, GoalCallbacks { feedback, done: None })?;
        goal.or_abandon(timeout, goal.ended()).await
    }

    /// 发 goal, 等到被接受. 之后 goal 与句柄在不在无关, drop 句柄不会取消.
    /// `timeout` 为等接受应答的时限, 最长 (也是 None 时) [`CALL_TIMEOUT_MAX`]. 失败, 超时与中途 drop 时同 [`ActionClient::call`].
    pub async fn send_goal(
        &self,
        goal: Value<'_>,
        timeout: Option<Duration>,
        callbacks: GoalCallbacks,
    ) -> Result<GoalHandle, Error> {
        let goal = self.start(goal, callbacks)?;
        goal.or_abandon(timeout, goal.accepted()).await?;
        Ok(GoalHandle { goal })
    }

    /// 发 goal, 不等接受应答就给出句柄, 适合要在任何时候都能取消并确认它停下的调用方 (如命令行).
    /// 没有发出的失败同 [`ActionClient::call`]; 被拒绝由 [`GoalHandle::result`] 给出, 为 [`CallError::GoalRejected`],
    /// 此时不调 `done`. 之后不会自动取消, 要停下须自己调 [`GoalHandle::cancel_until_settled`] 或 [`GoalHandle::abandon`].
    pub fn start_goal(&self, goal: Value<'_>, callbacks: GoalCallbacks) -> Result<GoalHandle, Error> {
        Ok(GoalHandle { goal: self.start(goal, callbacks)? })
    }

    /// 等到放弃了的 goal 的取消都有结论; 超时为 false. 退出进程前用: 取消只在本进程还在时进行.
    pub async fn wait_for_cancels(&self, timeout: Duration) -> bool {
        let mut canceling = self.inner.canceling.subscribe();
        tokio::time::timeout(timeout, canceling.wait_for(|count| *count == 0)).await.is_ok()
    }

    fn start(&self, goal: Value<'_>, callbacks: GoalCallbacks) -> Result<Arc<Goal>, Error> {
        let inner = &self.inner;
        let id = *hiroz::action::GoalId::new().as_bytes();
        let request = message([("goal_id", uuid_value(id)), ("goal", goal)]);
        let request = inner.registry.encode(&inner.send_goal.srv.request, &request);
        let request = request.map_err(|e| inner_error(e, "goal"))?;
        let servers = inner.send_goal.servers();
        if servers.is_empty() {
            return Err(CallError::ServiceUnavailable(inner.name.clone()).into());
        }
        let goal = Arc::new(Goal {
            id,
            client: inner.clone(),
            sent_to: servers,
            accepted_by: OnceLock::new(),
            progress: watch::Sender::new(Progress { status: GoalStatus::Unknown, phase: Phase::Sending }),
            feedback: Mutex::default(),
            is_delivered: watch::Sender::new(false),
            callbacks: Mutex::new(callbacks),
        });
        inner.routes.goals().insert(id, goal.clone());
        inner.runtime.spawn(goal.clone().run(request));
        Ok(goal)
    }
}

/// 已发出的 goal, 除非来自 [`ActionClient::start_goal`], 都已被接受. 克隆共享. drop 不影响 goal.
#[derive(Clone)]
pub struct GoalHandle {
    goal: Arc<Goal>,
}

impl GoalHandle {
    pub fn goal_id(&self) -> GoalId {
        self.goal.id
    }

    /// 已知的最新状态, 不发请求. 未结束时由 status 话题与取消应答推进, 比 server 的实际状态晚; 结束后为终态, 不再变.
    /// 没等到终态 server 就下线, 或取不到结果 (见 [`GoalHandle::result`]) 时为 [`GoalStatus::Unknown`]: goal 可能仍在执行.
    pub fn status(&self) -> GoalStatus {
        self.goal.progress.borrow().status
    }

    /// 已确知 goal 不在执行: 到了终态, 或被拒绝. 为 false 时可能仍在执行 (含 server 下线而没有终态), 还可以取消.
    pub fn is_settled(&self) -> bool {
        let progress = self.goal.progress.borrow();
        let is_rejected = matches!(progress.phase, Phase::Ended(Err(Error::Call(CallError::GoalRejected(_)))));
        is_rejected || progress.status.is_terminal()
    }

    /// goal 有了结果时, 等它已收到的 feedback 都回调完, 最多 2 s (回调卡住时不再等). 没有结果 (还没结束, 或以失败结束) 时立即返回.
    /// 适合要先交出全部 feedback 再交出结果的调用方: 结果可能先于最后几条 feedback 的回调到.
    pub async fn wait_for_feedback(&self) {
        if !matches!(self.goal.progress.borrow().phase, Phase::Ended(Ok(_))) {
            return;
        }
        let mut is_delivered = self.goal.is_delivered.subscribe();
        let _ =
            tokio::time::timeout(FEEDBACK_DELIVERY_TIMEOUT, is_delivered.wait_for(|is_delivered| *is_delivered)).await;
    }

    /// 等到 goal 结束, 给出终态与结果. `timeout` 为 None 时一直等. 可以反复调, 也可以多方同时等.
    /// 不等已收到的 feedback 都回调完, 要等用 [`GoalCallbacks::done`].
    ///
    /// 终态为 [`GoalStatus::Unknown`] 而结果为零值: server 在线但没有这个 goal 了 (结果保留时间很短, 已过期), 怎么结束的未知.
    /// 超时为 [`CallError::Timeout`], 不取消. server 下线为 [`CallError::ServerLost`], goal 可能仍在执行; 结果解不了为 [`Error::Decode`].
    pub async fn result(&self, timeout: Option<Duration>) -> Result<(GoalStatus, Value<'static>), Error> {
        let Some(timeout) = timeout else { return self.goal.ended().await };
        let ended = tokio::time::timeout(timeout, self.goal.ended()).await;
        ended.map_err(|_| CallError::Timeout { name: self.goal.client.get_result.service.clone(), timeout })?
    }

    /// 请求取消, 等 server 应答 (最长 [`CALL_TIMEOUT_MAX`]). 各种应答见 [`CancelOutcome`]. 已知 goal 结束时不发, 为
    /// [`CancelOutcome::Terminated`]. 失败时取消有没有生效未知: 时限内没有应答为 [`CallError::Timeout`], 请求可能随后仍会生效;
    /// 等应答时 server 下线为 [`CallError::ServerLost`]. server 已不在 (同名另起的不算) 则不发, 为
    /// [`CallError::ServiceUnavailable`], 此时 goal 可能仍在执行.
    pub async fn cancel(&self, timeout: Duration) -> Result<CancelOutcome, Error> {
        self.goal.cancel(timeout).await
    }

    /// 取消到有结论为止, 规则同放弃, 但回调照常调. Ok 的文字说明怎么有结论的 (server 已接受取消, goal 已结束或被拒绝等),
    /// Err 的说明为什么没能取消. 只有 [`GoalHandle::status`] 到了终态才算停下. 没有总时限, 要限时就放到单独的任务里跑:
    /// 中途 drop 后不再继续取消.
    pub async fn cancel_until_settled(&self) -> Result<String, String> {
        self.goal.cancel_until_settled().await
    }

    /// 放弃: 不再调它的回调, 在后台取消到有结论为止 (没能取消则告警). server 拒绝取消时不再试. 立即返回, 要等结论用
    /// [`ActionClient::wait_for_cancels`].
    pub fn abandon(self) {
        drop(self.goal.abandon());
    }
}

/// 由 zenoh 接收线程分发给各 goal.
struct Routes {
    /// 没有结论的 goal. 持锁时放回调任务, 使每个 goal 的 done 排在它的 feedback 之后
    goals: Mutex<HashMap<GoalId, Arc<Goal>>>,
    jobs: Sender<Job>,
}

/// 交给回调线程.
enum Job {
    /// 取 goal 的一条 feedback 回调
    Feedback(Arc<Goal>),
    Done(Arc<Goal>),
}

impl Routes {
    fn goals(&self) -> MutexGuard<'_, HashMap<GoalId, Arc<Goal>>> {
        self.goals.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn feedback(&self, payload: Vec<u8>) {
        let Some(id) = payload.get(FEEDBACK_GOAL_ID).and_then(|id| GoalId::try_from(id).ok()) else { return };
        let goals = self.goals();
        let Some(goal) = goals.get(&id).filter(|goal| goal.callbacks().feedback.is_some()) else { return };
        let mut pending = goal.pending_feedback();
        pending.push_back(payload);
        if pending.len() > FEEDBACK_QUEUE {
            pending.pop_front();
        } else {
            let _ = self.jobs.send(Job::Feedback(goal.clone()));
        }
    }

    fn statuses(&self, statuses: &Value) {
        let Some(Value::List(statuses)) = statuses.get("status_list") else { return };
        let goals = self.goals();
        for entry in statuses {
            let goal = entry.get("goal_info").and_then(goal_id).and_then(|id| goals.get(&id));
            if let (Some(goal), Some(status)) = (goal, entry.get("status").and_then(GoalStatus::from_value)) {
                goal.advance(status);
            }
        }
    }

    /// goal 有结论了: 不再收它的 feedback 与状态. 被接受过的排上 done.
    fn remove(&self, goal: &Arc<Goal>) {
        let mut goals = self.goals();
        goals.remove(&goal.id);
        if goal.accepted_by.get().is_some() {
            let _ = self.jobs.send(Job::Done(goal.clone()));
        }
    }
}

/// 回调线程. client 与各 goal 都 drop 后退出.
fn run_callbacks(registry: &Registry, feedback_message: &str, feedback_topic: &str, jobs: Receiver<Job>) {
    for job in jobs {
        let called = match job {
            Job::Feedback(goal) => {
                let payload = goal.pending_feedback().pop_front();
                let callback = goal.callbacks().feedback.clone();
                let (Some(payload), Some(callback)) = (payload, callback) else { continue };
                let feedback = match registry.decode(feedback_message, &payload) {
                    Ok(message) => message.get("feedback").cloned().map(Value::into_owned),
                    Err(error) => {
                        warn_undecodable(feedback_topic, error, &payload);
                        None
                    }
                };
                catch_unwind(AssertUnwindSafe(|| feedback.map(|feedback| callback(feedback)))).map(drop)
            }
            Job::Done(goal) => {
                let callbacks = std::mem::take(&mut *goal.callbacks());
                let handle = GoalHandle { goal: goal.clone() };
                let called = catch_unwind(AssertUnwindSafe(|| callbacks.done.map(|done| done(handle)))).map(drop);
                goal.is_delivered.send_replace(true);
                called
            }
        };
        if let Err(panic) = called {
            tracing::warn!(topic = %feedback_topic, "action client 的回调出错: {}", panic_error(panic.as_ref()));
        }
    }
}

/// 一个发出的 goal.
struct Goal {
    id: GoalId,
    client: Arc<Inner>,
    /// 发出时图里的 server
    sent_to: Servers,
    /// 接受了它的 server
    accepted_by: OnceLock<Servers>,
    progress: watch::Sender<Progress>,
    /// 待回调的 feedback 载荷
    feedback: Mutex<VecDeque<Vec<u8>>>,
    /// 有结论前收到的 feedback 与 done 都已回调完 (被接受过的才会有)
    is_delivered: watch::Sender<bool>,
    /// 调回调时不持这把锁
    callbacks: Mutex<GoalCallbacks>,
}

struct Progress {
    status: GoalStatus,
    phase: Phase,
}

enum Phase {
    /// 还不知道接受与否
    Sending,
    Accepted,
    /// 有了结论
    Ended(Result<(GoalStatus, Value<'static>), Error>),
}

impl Goal {
    fn callbacks(&self) -> MutexGuard<'_, GoalCallbacks> {
        self.callbacks.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn pending_feedback(&self) -> MutexGuard<'_, VecDeque<Vec<u8>>> {
        self.feedback.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn server(&self) -> &Servers {
        self.accepted_by.get().unwrap_or(&self.sent_to)
    }

    /// 状态只前进不后退 (协议值的大小就是先后, 终态互不相替), 有了结论就不再变.
    fn advance(&self, status: GoalStatus) {
        self.progress.send_if_modified(|progress| {
            let is_ahead = !progress.status.is_terminal() && status as i8 > progress.status as i8;
            let is_changed = is_ahead && !matches!(progress.phase, Phase::Ended(_));
            if is_changed {
                progress.status = status;
            }
            is_changed
        });
    }

    /// 后台任务: 走完协议, 记下结论.
    async fn run(self: Arc<Self>, request: Vec<u8>) {
        let outcome = self.execute(request).await;
        self.progress.send_modify(|progress| {
            progress.status = match &outcome {
                Ok((status, _)) => *status,
                // 可能先从 status 话题得知了终态
                Err(_) if progress.status.is_terminal() => progress.status,
                Err(_) => GoalStatus::Unknown,
            };
            progress.phase = Phase::Ended(outcome);
        });
        self.client.routes.remove(&self);
    }

    async fn execute(&self, request: Vec<u8>) -> Result<(GoalStatus, Value<'static>), Error> {
        let Inner { send_goal, get_result, registry, name, .. } = &*self.client;
        let reply = send_goal.request(request, &self.sent_to, Some(CALL_TIMEOUT_MAX)).await?;
        if send_goal.decode(&reply)?.get("accepted") != Some(&Value::Bool(true)) {
            return Err(CallError::GoalRejected(name.clone()).into());
        }
        let server = self.accepted_by.get_or_init(|| self.sent_to.clone().on_session(reply.server));
        self.progress.send_modify(|progress| progress.phase = Phase::Accepted);
        self.advance(GoalStatus::Accepted);

        let request = registry.encode(&get_result.srv.request, &message([("goal_id", uuid_value(self.id))]))?;
        let reply = loop {
            match get_result.request(request.clone(), server, None).await {
                // 报告之前已等过 token 消失, 所以不会空转
                Err(Error::Call(CallError::ServerLost(_))) if server.any_alive() => {}
                reply => break reply?,
            }
        };
        let Value::Message(fields) = get_result.decode(&reply)? else { unreachable!("服务应答都是消息") };
        let response = Value::Message(fields);
        let status = response.get("status").and_then(GoalStatus::from_value).unwrap_or(GoalStatus::Unknown);
        // 同一会话里撤销又另建的 server 也会这样回
        if status == GoalStatus::Unknown && tokio::time::timeout(SETTLE_TIMEOUT, server.gone()).await.is_ok() {
            return Err(CallError::ServerLost(get_result.service.clone()).into());
        }
        let result = response.get("result").cloned().unwrap_or(Value::Message(Vec::new()));
        Ok((status, result))
    }

    async fn wait_for(&self, condition: impl Fn(&Phase) -> bool) {
        let mut progress = self.progress.subscribe();
        // 发送端就在 self 里, 不会先断开
        let _ = progress.wait_for(|progress| condition(&progress.phase)).await;
    }

    /// 等到被接受. 有了结论但被接受过也算.
    async fn accepted(&self) -> Result<(), Error> {
        self.wait_for(|phase| !matches!(phase, Phase::Sending)).await;
        match &self.progress.borrow().phase {
            Phase::Ended(Err(error)) if self.accepted_by.get().is_none() => Err(copy_error(error)),
            _ => Ok(()),
        }
    }

    /// 等到有结论.
    async fn ended(&self) -> Result<(GoalStatus, Value<'static>), Error> {
        self.wait_for(|phase| matches!(phase, Phase::Ended(_))).await;
        match &self.progress.borrow().phase {
            Phase::Ended(Ok(outcome)) => Ok(outcome.clone()),
            Phase::Ended(Err(error)) => Err(copy_error(error)),
            Phase::Sending | Phase::Accepted => unreachable!("刚等到有结论, 有了就不再变"),
        }
    }

    /// 等 `wait`. 没等到或出错时先放弃 goal, 等一会儿取消的结论再返回; 中途 drop 也放弃.
    async fn or_abandon<T>(
        self: &Arc<Self>,
        timeout: Option<Duration>,
        wait: impl Future<Output = Result<T, Error>>,
    ) -> Result<T, Error> {
        let mut unfinished = AbandonOnDrop(Some(self.clone()));
        let waited = match timeout {
            Some(timeout) => tokio::time::timeout(timeout, wait)
                .await
                .unwrap_or_else(|_| Err(CallError::Timeout { name: self.client.name.clone(), timeout }.into())),
            None => wait.await,
        };
        unfinished.0 = None;
        let error = match waited {
            Ok(value) => return Ok(value),
            Err(error) => error,
        };
        let canceled = tokio::time::timeout(CANCEL_TIMEOUT, self.abandon()).await;
        let cancel = match canceled {
            Ok(Ok(conclusion)) => conclusion,
            _ => "还没有得到 server 的确认, 在后台继续, goal 可能仍在执行".into(),
        };
        Err(match error {
            Error::Call(CallError::Timeout { timeout, .. }) => {
                CallError::GoalTimeout { name: self.client.name.clone(), timeout, cancel }.into()
            }
            other => other,
        })
    }

    async fn cancel(&self, timeout: Duration) -> Result<CancelOutcome, Error> {
        if let Phase::Ended(Ok((status, _))) = &self.progress.borrow().phase
            && status.is_terminal()
        {
            return Ok(CancelOutcome::Terminated);
        }
        let Inner { cancel_goal, registry, .. } = &*self.client;
        let server = self.server();
        if !server.any_alive() {
            return Err(CallError::ServiceUnavailable(cancel_goal.service.clone()).into());
        }
        let target = GoalInfo { id: self.id, stamp_ns: 0 };
        let request = registry.encode(&cancel_goal.srv.request, &message([("goal_info", target.to_value())]))?;
        let reply = cancel_goal.request(request, server, Some(timeout.min(CALL_TIMEOUT_MAX))).await?;
        let response = cancel_goal.decode(&reply)?;
        let code = response.get("return_code").and_then(Value::as_i64);
        let is_canceling = matches!(response.get("goals_canceling"), Some(Value::List(goals))
            if goals.iter().any(|info| goal_id(info) == Some(self.id)));
        Ok(if code == Some(CancelCode::None as i64) && is_canceling {
            self.advance(GoalStatus::Canceling);
            CancelOutcome::Canceling
        } else if code == Some(CancelCode::UnknownGoalId as i64) {
            CancelOutcome::UnknownGoal
        } else if code == Some(CancelCode::GoalTerminated as i64) {
            CancelOutcome::Terminated
        } else {
            CancelOutcome::Rejected
        })
    }

    /// 放弃, 见 [`GoalHandle::abandon`]. 任务给出取消的结论.
    fn abandon(self: &Arc<Self>) -> JoinHandle<String> {
        // 回调可能带着要析构的用户数据, 放开锁再 drop
        let callbacks = std::mem::take(&mut *self.callbacks());
        drop(callbacks);
        let goal = self.clone();
        let counted = Canceling::new(&self.client);
        self.client.runtime.spawn(async move {
            let _counted = counted;
            goal.cancel_until_settled().await.unwrap_or_else(|problem| {
                let text = format!("{} 的 goal 已放弃但没能取消: {problem}", goal.client.name);
                shm::warn_once(format!("action goal {:?}", goal.id), text);
                problem
            })
        })
    }

    /// 取消到有结论. Err 为没能取消的原因.
    async fn cancel_until_settled(&self) -> Result<String, String> {
        loop {
            let is_sending = match &self.progress.borrow().phase {
                Phase::Sending => true,
                Phase::Ended(Ok((status, _))) if status.is_terminal() => return Ok("goal 已结束".into()),
                Phase::Ended(Err(Error::Call(CallError::GoalRejected(_)))) => {
                    return Ok("goal 被拒绝, 没有执行".into());
                }
                Phase::Accepted | Phase::Ended(_) => false,
            };
            let problem = match self.cancel(CALL_TIMEOUT_MAX).await {
                Ok(CancelOutcome::Canceling) => return Ok("server 已接受, 但 goal 可能还没停下".into()),
                Ok(CancelOutcome::Terminated) => return Ok("goal 已结束, 或已在取消".into()),
                Ok(CancelOutcome::Rejected) => return Err("server 拒绝取消, goal 可能仍在执行".into()),
                Ok(CancelOutcome::UnknownGoal) => "server 上没有这个 goal".into(),
                // 报告之前已等过 token 消失, 所以不会空转
                Err(Error::Call(CallError::ServerLost(_))) if self.server().any_alive() => continue,
                Err(error) => format!("{error}; goal 可能仍在执行"),
            };
            if !is_sending {
                return Err(problem);
            }
            // SendGoal 可能随后才被处理, 有了应答再取消一次
            self.wait_for(|phase| !matches!(phase, Phase::Sending)).await;
        }
    }
}

/// 没有清空就 drop 则放弃 goal.
struct AbandonOnDrop(Option<Arc<Goal>>);

impl Drop for AbandonOnDrop {
    fn drop(&mut self) {
        if let Some(goal) = &self.0 {
            drop(goal.abandon());
        }
    }
}

/// [`Inner::canceling`] 里的一个.
struct Canceling(Arc<Inner>);

impl Canceling {
    fn new(client: &Arc<Inner>) -> Canceling {
        client.canceling.send_modify(|count| *count += 1);
        Canceling(client.clone())
    }
}

impl Drop for Canceling {
    fn drop(&mut self) {
        self.0.canceling.send_modify(|count| *count -= 1);
    }
}

/// 结论里的错误要给出多次. 结论里只有这几种.
fn copy_error(error: &Error) -> Error {
    match error {
        Error::Call(error) => error.clone().into(),
        Error::Decode(error) => error.clone().into(),
        other => Error::Zenoh(other.to_string().into()),
    }
}
