//! action server (仿 rclpy 命名, 无 executor/spin): [`Session::create_action_server`]. 同时至多执行 1 个 goal, 忙时立即拒绝.
//!
//! 三个线程, 用户代码只在后两个里跑:
//! - 控制: 独占 [`Goals`] 与全部端点, 逐个处理请求 (zenoh 接收线程里只入队), 发 status, 管过期与撤销. 从不等用户代码,
//!   连失败上报也交给别的线程, 所以 handler, accept, on_cancel, 上报卡住都不影响应答. GetResult 在 goal 结束前只记下应答口
//! - 执行: 跑 handler 与失败钩子, 编码结果. feedback 由调用 `publish_feedback` 的线程直接发
//! - 钩子: 跑 accept 与 on_cancel 登记的函数. 只在没有 goal 时才问 accept, 所以两者不会互相等
//!
//! 时序:
//! - 接受: 先回应答, 再依次发 ACCEPTED, EXECUTING 两次 status, 再交给执行线程
//! - 取消: 先置 `cancel_requested` 并通知钩子线程, 再回应答, 发 status. on_cancel 见 [`ServerGoalHandle::on_cancel`]
//! - 结束: handler 返回后不再开始调 on_cancel 登记的函数, 已在调的等它返回, goal 才结束. 所以它打断不到之后的 goal.
//!   先发 status 再回各 GetResult, 此时已能接受下一个 goal
//! - 撤销: 停收新 goal, 取消在途的, 等它结束, 最迟到时限; 再撤端点, 没答的 GetResult 随之结束

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock, PoisonError, Weak};
use std::thread::{self, JoinHandle, ThreadId};
use std::time::{Duration, Instant};

use hiroz::attachment::GidArray;
use rosz_decode::EncodeError;
use tokio::runtime::Handle as Runtime;

use super::goals::{Goals, Lookup, after};
use super::{
    ActionType, CancelCode, GoalId, GoalInfo, GoalStatus, STATUS_QOS, STATUS_TYPE, endpoint_name, goal_id, inner_error,
    message, time_value, uuid_value,
};
use crate::caller::Caller;
use crate::failure::{BoxError, Failure, FailureKind, FailureOptions, panic_error};
use crate::publish::{Publisher, QosProfile};
use crate::service::{Request, Responder, ServerEndpoint, encode_response, qualify};
use crate::session::Session;
use crate::transport::WeakTransport;
use crate::{Error, Registry, Value, now_ns, shm};

/// 同 rclpy `ActionServer` 的默认
const RESULT_TIMEOUT: Duration = Duration::from_secs(900);

/// accept 超过这么久没返回就按拒绝应答: 对端的查询超时可能只有 10 s (zenoh 默认值), 留出余量
const ACCEPT_TIMEOUT: Duration = Duration::from_secs(5);

/// handler 的返回, 各带结果.
#[derive(Clone, Debug, PartialEq)]
pub enum Outcome {
    /// 取消请求到了也可以照常完成
    Succeeded(Value<'static>),
    /// 没有取消请求 (见 [`ServerGoalHandle::cancel_requested`]) 时返回它不合状态机, 上报并改为 ABORTED, 结果照用
    Canceled(Value<'static>),
    Aborted(Value<'static>),
}

/// 执行函数: `(目标, goal 句柄) -> 终态与结果`. 出错, panic 或结果不合定义时终态为 ABORTED, 结果由失败钩子决定.
pub type ActionHandler = dyn Fn(Value<'static>, ServerGoalHandle) -> Result<Outcome, BoxError> + Send + Sync;

/// 接受与否, 只在没有 goal 时问. 须快: 出错, panic 或超过 5 s 按拒绝; 超时后到它返回之前, 新 goal 一律拒绝.
pub type AcceptCallback = dyn Fn(&Value<'static>) -> Result<bool, BoxError> + Send + Sync;

/// 取消时要调的函数. 须快: 没返回时 goal 不会结束, 新 goal 一律拒绝. 出错只上报, 取消照常.
pub type CancelHook = Box<dyn FnOnce() -> Result<(), BoxError> + Send>;

/// action server 选项.
#[derive(Clone)]
pub struct ActionServerOptions {
    /// None 为空闲时都接受
    pub accept: Option<Arc<AcceptCallback>>,
    /// goal 结束后结果保留多久, 默认 900 s (同 rclpy). 过期后查到的是 [`GoalStatus::Unknown`]
    pub result_timeout: Duration,
    /// 失败的上报与失败时的结果 (类型为 `包/action/类型_Result`)
    pub failure: FailureOptions,
}

impl Default for ActionServerOptions {
    fn default() -> Self {
        ActionServerOptions { accept: None, result_timeout: RESULT_TIMEOUT, failure: FailureOptions::default() }
    }
}

impl Session {
    /// 建 action server. `action_type` 为 `包/action/类型`, 须在会话注册表里 (内置或追加目录的 `.action`).
    /// 线程与时序见所在模块的说明.
    pub async fn create_action_server<H>(
        &self,
        action_type: &str,
        name: &str,
        options: ActionServerOptions,
        handler: H,
    ) -> Result<ActionServer, Error>
    where
        H: Fn(Value<'static>, ServerGoalHandle) -> Result<Outcome, BoxError> + Send + Sync + 'static,
    {
        let session = self.snapshot();
        let registry = session.registry();
        let action = ActionType::resolve(&registry, action_type)?;
        let transport = session.transport();
        let name = qualify(transport, name)?;
        let endpoint = |endpoint| endpoint_name(&name, endpoint);

        // send_goal 最后建: 它在就是 server 已齐备
        let status = session.create_publisher(STATUS_TYPE, &endpoint("status"), STATUS_QOS).await?;
        let feedback = endpoint("feedback");
        let feedback =
            Arc::new(session.create_publisher(&action.feedback_message, &feedback, QosProfile::default()).await?);
        let (events, pending) = mpsc::channel();
        let queue = |event: fn(Request) -> Event| {
            let events = events.clone();
            move |request| {
                let _ = events.send(event(request));
            }
        };
        let (service, on_request) = (endpoint("get_result"), queue(Event::GetResult));
        let get_result = ServerEndpoint::declare(transport, &service, &action.get_result, on_request).await?;
        let (service, on_request) = (endpoint("cancel_goal"), queue(Event::CancelGoal));
        let cancel_goal = ServerEndpoint::declare(transport, &service, &action.cancel_goal, on_request).await?;
        let (service, on_request) = (endpoint("send_goal"), queue(Event::SendGoal));
        let send_goal = ServerEndpoint::declare(transport, &service, &action.send_goal, on_request).await?;

        let shared = Arc::new(Shared {
            name,
            action,
            registry,
            failure: options.failure,
            transport: transport.downgrade(),
            runtime: Runtime::current(),
            hook_thread: OnceLock::new(),
        });
        let spawn = |role: &str, run: Box<dyn FnOnce() + Send>| {
            thread::Builder::new().name(format!("rosz-act-{role}")).spawn(run).map_err(Error::Spawn)
        };
        let (executions, pending_executions) = mpsc::channel();
        let (worker, outcomes) = (shared.clone(), events.clone());
        let execute = move || worker.execute(&handler, &pending_executions, &outcomes);
        let execute_thread = spawn("run", Box::new(execute))?.thread().id();
        let (hooks, pending_hooks) = mpsc::channel();
        let (worker, decisions, accept) = (shared.clone(), events.clone(), options.accept.clone());
        let run_hooks = move || worker.run_hooks(accept.as_deref(), &pending_hooks, &decisions);
        let hook_thread = spawn("hook", Box::new(run_hooks))?.thread().id();
        let _ = shared.hook_thread.set(hook_thread);
        let control = Control {
            _endpoints: [send_goal, cancel_goal, get_result],
            status,
            feedback,
            shared: shared.clone(),
            has_accept: options.accept.is_some(),
            goals: Goals::new(options.result_timeout),
            active: None,
            deciding: None,
            closing: None,
            executions,
            hooks,
        };
        let control = spawn("ctl", Box::new(move || control.run(pending)))?;
        Ok(ActionServer { events, control: Some(control), user_threads: [execute_thread, hook_thread], shared })
    }
}

/// action server. drop 即取消在途 goal 并撤销, 不等 (要等用 [`ActionServer::close`]).
pub struct ActionServer {
    events: Sender<Event>,
    control: Option<JoinHandle<()>>,
    /// 跑用户代码的线程
    user_threads: [ThreadId; 2],
    shared: Arc<Shared>,
}

impl ActionServer {
    /// 带首 `/` 的 action 名
    pub fn name(&self) -> &str {
        &self.shared.name
    }

    /// `包/action/类型`
    pub fn action_type(&self) -> &str {
        &self.shared.action.name
    }

    /// 拒绝新 goal, 取消在途的, 最多等 `timeout` 让它结束 (期间照常应答取消与取结果), 再撤销端点. 超时后不打断 handler,
    /// 但其结果丢弃 (上报), feedback 不再发. 在本 server 的 handler, accept 或 on_cancel 里调时不等, 撤销照样进行.
    /// 在途的都结束后不再等还没到的取结果请求: goal 刚被接受就撤销时, client 可能得不到结果 (rosz 的为 ServerLost).
    pub fn close(self, timeout: Duration) {
        let in_user_thread = self.user_threads.contains(&thread::current().id());
        let control = self.start_close(timeout);
        if !in_user_thread {
            let _ = control.map(JoinHandle::join);
        }
    }

    /// 同 [`ActionServer::close`] 但不等, 撤销在后台进行.
    pub fn close_in_background(self, timeout: Duration) {
        self.start_close(timeout);
    }

    fn start_close(mut self, timeout: Duration) -> Option<JoinHandle<()>> {
        let _ = self.events.send(Event::Close(after(Instant::now(), timeout)));
        self.control.take()
    }
}

impl Drop for ActionServer {
    fn drop(&mut self) {
        if self.control.is_some() {
            let _ = self.events.send(Event::Close(Instant::now()));
        }
    }
}

/// 在执行的 goal 的句柄. 克隆共享, 可以交给别的线程用; goal 结束后各方法不再起作用.
#[derive(Clone)]
pub struct ServerGoalHandle {
    run: Arc<Run>,
}

impl ServerGoalHandle {
    pub fn goal_id(&self) -> GoalId {
        self.run.id
    }

    /// 发来 goal 的一方, 认不出为 None (见 [`Caller`] 所在模块的说明). 它的 token 还没到时最多等 1 s.
    /// 按它的 client 还在不在来认, 所以要在 handler 一开始就取.
    pub async fn caller(&self) -> Option<Caller> {
        let service = endpoint_name(&self.run.shared.name, "send_goal");
        let transport = self.run.shared.transport.upgrade()?;
        Caller::resolve(&transport, &service, self.run.client).await
    }

    /// 已请求取消 (对端取消, 或 server 正在撤销). 要不要停由 handler 决定.
    pub fn cancel_requested(&self) -> bool {
        self.run.cancel_state().requested
    }

    /// 登记取消时要调的函数, 供阻塞在外部调用里的 handler 打断自己. 取消请求到时在钩子线程里调一次.
    ///
    /// - 只留最后登记的, `None` 为撤掉; 返回时之前登记的要么不会再调, 要么已调完
    /// - 登记时取消已经到了也会调, 调完才返回
    /// - handler 返回后不再调
    ///
    /// 会等正在调的函数返回, 所以不能在这些函数里调用, 那样会 panic.
    pub fn on_cancel(&self, hook: Option<CancelHook>) {
        let run = &self.run;
        assert!(run.shared.hook_thread.get() != Some(&thread::current().id()), "不能在 on_cancel 登记的函数里再登记");
        let mut state = run.wait_until(run.cancel_state(), |state| !state.is_running);
        // 换下的函数可能带着要析构的用户数据, 放开锁再 drop
        let replaced = if state.is_ended { hook } else { std::mem::replace(&mut state.hook, hook) };
        if state.requested && state.hook.is_some() {
            run.notify_hook_thread();
            state = run.wait_until(state, |state| state.hook.is_none() && !state.is_running);
        }
        drop(state);
        drop(replaced);
    }

    /// 按定义校验 (`包/action/类型_Feedback`) 后发出, 不合为 [`Error::Encode`]. goal 已结束或 server 已撤销时不发, 不算错.
    pub fn publish_feedback(&self, feedback: Value) -> Result<(), Error> {
        let run = &self.run;
        let Some(publisher) = run.feedback.upgrade().filter(|_| !run.cancel_state().is_ended) else { return Ok(()) };
        let published = publisher.publish(&message([("goal_id", uuid_value(run.id)), ("feedback", feedback)]));
        published.map_err(|error| match error {
            Error::Encode(e) => Error::Encode(inner_error(e, "feedback")),
            other => other,
        })
    }
}

/// 一个在执行的 goal.
struct Run {
    id: GoalId,
    /// 发来 goal 的 client 的 gid
    client: GidArray,
    cancel: Mutex<CancelState>,
    /// `cancel` 变了
    changed: Condvar,
    hooks: Sender<HookJob>,
    /// 端点归控制线程, 撤销后即失效
    feedback: Weak<Publisher>,
    shared: Arc<Shared>,
}

#[derive(Default)]
struct CancelState {
    requested: bool,
    hook: Option<CancelHook>,
    /// 正在调登记的函数
    is_running: bool,
    /// handler 已返回
    is_ended: bool,
}

impl Run {
    /// 调登记的函数时不持这把锁
    fn cancel_state(&self) -> MutexGuard<'_, CancelState> {
        self.cancel.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn wait_until<'a>(
        &self,
        state: MutexGuard<'a, CancelState>,
        condition: impl Fn(&CancelState) -> bool,
    ) -> MutexGuard<'a, CancelState> {
        self.changed.wait_while(state, |state| !condition(state)).unwrap_or_else(PoisonError::into_inner)
    }

    fn notify_hook_thread(self: &Arc<Self>) {
        let _ = self.hooks.send(HookJob::Cancel(self.clone()));
    }

    /// 控制线程: 取消请求到了.
    fn request_cancel(self: &Arc<Self>) {
        let mut state = self.cancel_state();
        state.requested = true;
        if state.hook.is_some() {
            self.notify_hook_thread();
        }
    }

    /// 钩子线程: 调登记的函数, 已撤掉的不调.
    fn run_hook(&self) {
        let hook = {
            let mut state = self.cancel_state();
            let Some(hook) = state.hook.take() else { return };
            state.is_running = true;
            hook
        };
        let result = catch_unwind(AssertUnwindSafe(hook)).unwrap_or_else(|panic| Err(panic_error(panic.as_ref())));
        self.cancel_state().is_running = false;
        self.changed.notify_all();
        if let Err(e) = result {
            self.shared.failure.report(&self.shared.failed(FailureKind::OnCancel, e));
        }
    }

    /// 执行线程: handler 返回了. 登记的函数不再开始调, 已在调的等它返回.
    fn end(&self) {
        let mut state = self.cancel_state();
        state.is_ended = true;
        let hook = state.hook.take();
        drop(self.wait_until(state, |state| !state.is_running));
        self.changed.notify_all();
        drop(hook);
    }
}

/// 交给控制线程的事件.
enum Event {
    SendGoal(Request),
    CancelGoal(Request),
    GetResult(Request),
    /// accept 给出了结果, 带回目标
    Decided {
        goal: Value<'static>,
        is_accepted: bool,
    },
    /// handler 返回了; `response` 为编码好的 GetResult 应答, status 待填
    Finished {
        id: GoalId,
        outcome: GoalStatus,
        response: Vec<u8>,
    },
    /// 撤销, 最迟到这一刻
    Close(Instant),
}

enum HookJob {
    Accept(Value<'static>),
    Cancel(Arc<Run>),
}

/// 要执行的 goal.
type Execution = (Value<'static>, Arc<Run>);

/// 各线程共用的不变部分.
struct Shared {
    name: String,
    action: ActionType,
    registry: Arc<Registry>,
    failure: FailureOptions,
    /// 认发起方用
    transport: WeakTransport,
    /// 替控制线程上报失败
    runtime: Runtime,
    hook_thread: OnceLock<ThreadId>,
}

impl Shared {
    fn failed(&self, kind: FailureKind, error: impl Into<BoxError>) -> Failure {
        Failure { name: self.name.clone(), kind, error: error.into().into() }
    }

    /// 上报而不等: 上报是用户代码.
    fn report_in_background(self: &Arc<Self>, kind: FailureKind, error: impl Into<BoxError>) {
        let (shared, failure) = (self.clone(), self.failed(kind, error));
        self.runtime.spawn_blocking(move || shared.failure.report(&failure));
    }

    /// GetResult 应答的编码, status 留给控制线程填.
    fn encode_result(&self, result: Value) -> Result<Vec<u8>, EncodeError> {
        let response = message([("status", Value::I64(0)), ("result", result)]);
        self.registry.encode(&self.action.get_result.response, &response).map_err(|e| inner_error(e, "result"))
    }

    /// 执行线程.
    fn execute(&self, handler: &ActionHandler, executions: &Receiver<Execution>, events: &Sender<Event>) {
        for (goal, run) in executions {
            let handle = ServerGoalHandle { run: run.clone() };
            let returned = catch_unwind(AssertUnwindSafe(|| handler(goal, handle)))
                .unwrap_or_else(|panic| Err(panic_error(panic.as_ref())));
            run.end();
            let encoded = returned.map_err(|e| self.failed(FailureKind::Handler, e)).and_then(|outcome| {
                let (status, result) = match outcome {
                    Outcome::Succeeded(result) => (GoalStatus::Succeeded, result),
                    Outcome::Canceled(result) => (GoalStatus::Canceled, result),
                    Outcome::Aborted(result) => (GoalStatus::Aborted, result),
                };
                let response = self.encode_result(result);
                Ok((status, response.map_err(|e| self.failed(FailureKind::BadResponse, e))?))
            });
            let (outcome, response) = encoded.unwrap_or_else(|failure| {
                let result = self.failure.response(&failure, &self.registry, &self.action.result);
                (GoalStatus::Aborted, self.encode_result(result).unwrap_or_default())
            });
            if events.send(Event::Finished { id: run.id, outcome, response }).is_err() {
                self.failure.report(&self.failed(FailureKind::Reply, "server 已撤销, 丢弃 goal 的结果"));
            }
        }
    }

    /// 钩子线程.
    fn run_hooks(&self, accept: Option<&AcceptCallback>, jobs: &Receiver<HookJob>, events: &Sender<Event>) {
        for job in jobs {
            match (job, accept) {
                (HookJob::Cancel(run), _) => run.run_hook(),
                (HookJob::Accept(goal), Some(accept)) => {
                    let decided = catch_unwind(AssertUnwindSafe(|| accept(&goal)))
                        .unwrap_or_else(|panic| Err(panic_error(panic.as_ref())));
                    let is_accepted = decided.unwrap_or_else(|e| {
                        self.failure.report(&self.failed(FailureKind::Accept, e));
                        false
                    });
                    let _ = events.send(Event::Decided { goal, is_accepted });
                }
                (HookJob::Accept(_), None) => {}
            }
        }
    }
}

/// 控制线程的状态.
struct Control {
    // 先于 goals 里没答的应答口 drop; send_goal 在最前
    _endpoints: [ServerEndpoint; 3],
    status: Publisher,
    feedback: Arc<Publisher>,
    shared: Arc<Shared>,
    has_accept: bool,
    goals: Goals<Responder>,
    /// 在执行的 goal
    active: Option<Arc<Run>>,
    /// accept 还没返回
    deciding: Option<Deciding>,
    /// 正在撤销, 最迟到这一刻
    closing: Option<Instant>,
    executions: Sender<Execution>,
    hooks: Sender<HookJob>,
}

struct Deciding {
    id: GoalId,
    /// None 为已按拒绝应答, 只等 accept 返回
    responder: Option<Responder>,
    deadline: Instant,
}

impl Control {
    fn run(mut self, events: Receiver<Event>) {
        loop {
            let now = Instant::now();
            self.goals.expire(now);
            if self.deciding.as_ref().is_some_and(|deciding| deciding.deadline <= now)
                && let Some(responder) = self.deciding.as_mut().and_then(|deciding| deciding.responder.take())
            {
                self.reply_send_goal(responder, None);
                let error = format!("accept 超过 {} s 没返回, 按拒绝应答", ACCEPT_TIMEOUT.as_secs());
                self.shared.report_in_background(FailureKind::Accept, error);
            }
            if self.closing.is_some_and(|deadline| deadline <= now || !self.goals.has_active()) {
                // 先断开, 之后结束的 goal 由执行线程上报
                drop(events);
                return;
            }
            let undecided = self.deciding.as_ref().filter(|deciding| deciding.responder.is_some());
            let wakes = [self.goals.next_expiry(), undecided.map(|deciding| deciding.deadline), self.closing];
            let event = match wakes.into_iter().flatten().min() {
                Some(wake) => events.recv_timeout(wake.saturating_duration_since(now)),
                None => events.recv().map_err(RecvTimeoutError::from),
            };
            match event {
                Ok(event) => self.handle(event),
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => return,
            }
        }
    }

    fn handle(&mut self, event: Event) {
        match event {
            Event::SendGoal(request) => self.send_goal(request),
            Event::CancelGoal(request) => self.cancel_goal(request),
            Event::GetResult(request) => self.get_result(request),
            Event::Decided { goal, is_accepted } => self.decided(goal, is_accepted),
            Event::Finished { id, outcome, response } => self.finished(id, outcome, response),
            Event::Close(deadline) => {
                self.closing = Some(deadline);
                if let Some(responder) = self.deciding.as_mut().and_then(|deciding| deciding.responder.take()) {
                    self.reply_send_goal(responder, None);
                }
                if self.cancel(GoalInfo::default()).1 {
                    self.publish_status();
                }
            }
        }
    }

    fn open(&self, request: Request) -> Option<(Vec<u8>, Responder)> {
        let opened = request.open();
        if opened.is_none() {
            let error = "请求缺 rmw_zenoh attachment, 不应答";
            self.shared.report_in_background(FailureKind::BadRequest, error);
        }
        opened
    }

    /// 按定义解请求, 解不了则上报.
    fn decode(&self, request_type: &str, endpoint: &str, payload: &[u8]) -> Option<Value<'static>> {
        let decoded = self.shared.registry.decode(request_type, payload).map(Value::into_owned);
        let explain = |e| shm::explain(e, payload, &endpoint_name(&self.shared.name, endpoint));
        decoded.map_err(|e| self.shared.report_in_background(FailureKind::BadRequest, explain(e))).ok()
    }

    /// 应答是否发出, 没发出则上报.
    fn reply(&self, responder: Responder, response: Vec<u8>) -> bool {
        let replied = responder.reply(response);
        replied.map_err(|e| self.shared.report_in_background(FailureKind::Reply, e)).is_ok()
    }

    /// `stamp_ns` 为接受的时刻, None 为拒绝 (时刻为 0, 同 rclpy).
    fn reply_send_goal(&self, responder: Responder, stamp_ns: Option<i64>) -> bool {
        let stamp = time_value(stamp_ns.unwrap_or(0));
        let response = message([("accepted", Value::Bool(stamp_ns.is_some())), ("stamp", stamp)]);
        let Shared { registry, action, .. } = &*self.shared;
        self.reply(responder, encode_response(registry, &action.send_goal.response, &response))
    }

    fn publish_status(&self) {
        let status = |(info, status): (GoalInfo, GoalStatus)| {
            message([("goal_info", info.to_value()), ("status", Value::I64(status as i64))])
        };
        let list = message([("status_list", Value::List(self.goals.statuses().map(status).collect()))]);
        if let Err(e) = self.status.publish(&list) {
            self.shared.report_in_background(FailureKind::Reply, e);
        }
    }

    fn send_goal(&mut self, request: Request) {
        let Some((payload, responder)) = self.open(request) else { return };
        if self.closing.is_some() || self.deciding.is_some() || self.goals.has_active() {
            self.reply_send_goal(responder, None);
            return;
        }
        let decoded = self.decode(&self.shared.action.send_goal.request, "send_goal", &payload);
        let id = decoded.as_ref().and_then(goal_id).filter(|id| !self.goals.contains(*id));
        let (Some(id), Some(Value::Message(fields))) = (id, decoded) else {
            self.reply_send_goal(responder, None);
            return;
        };
        let goal = fields.into_iter().find(|(name, _)| &**name == "goal");
        let goal = goal.map_or(Value::Message(Vec::new()), |(_, goal)| goal);
        if self.has_accept {
            self.deciding =
                Some(Deciding { id, responder: Some(responder), deadline: after(Instant::now(), ACCEPT_TIMEOUT) });
            let _ = self.hooks.send(HookJob::Accept(goal));
        } else {
            self.start(id, goal, responder);
        }
    }

    fn decided(&mut self, goal: Value<'static>, is_accepted: bool) {
        let Some(Deciding { id, responder: Some(responder), .. }) = self.deciding.take() else { return };
        if is_accepted {
            self.start(id, goal, responder);
        } else {
            self.reply_send_goal(responder, None);
        }
    }

    /// 接受并开始执行. 应答发不出去就不执行: 对端不知道已接受, 也就不会去取消.
    fn start(&mut self, id: GoalId, goal: Value<'static>, responder: Responder) {
        // 应答, status 与按时刻取消都用这一个时刻 (rclpy 的应答里是另一个稍早的, 拿它取消会漏掉这个 goal)
        let info = GoalInfo { id, stamp_ns: now_ns() };
        let client = responder.gid();
        if !self.reply_send_goal(responder, Some(info.stamp_ns)) {
            return;
        }
        self.goals.accept(info);
        self.publish_status();
        self.goals.execute(id);
        self.publish_status();
        let run = Arc::new(Run {
            id,
            client,
            cancel: Mutex::default(),
            changed: Condvar::new(),
            hooks: self.hooks.clone(),
            feedback: Arc::downgrade(&self.feedback),
            shared: self.shared.clone(),
        });
        self.active = Some(run.clone());
        let _ = self.executions.send((goal, run));
    }

    /// 取消选中的 goal, 给出应答与是否有 goal 因此转 CANCELING.
    fn cancel(&mut self, request: GoalInfo) -> (Value<'static>, bool) {
        let (code, selected) = self.goals.cancel(request);
        let run = self.active.as_ref().filter(|run| selected.iter().any(|info| info.id == run.id));
        if let Some(run) = run {
            run.request_cancel();
        }
        let is_changed = !selected.is_empty();
        (cancel_response(code, selected), is_changed)
    }

    fn cancel_goal(&mut self, request: Request) {
        let Some((payload, responder)) = self.open(request) else { return };
        let decoded = self.decode(&self.shared.action.cancel_goal.request, "cancel_goal", &payload);
        let target = decoded.as_ref().and_then(|request| GoalInfo::from_value(request.get("goal_info")?));
        let (response, is_changed) = match target {
            Some(target) => self.cancel(target),
            None => (cancel_response(CancelCode::Rejected, Vec::new()), false),
        };
        let Shared { registry, action, .. } = &*self.shared;
        self.reply(responder, encode_response(registry, &action.cancel_goal.response, &response));
        if is_changed {
            self.publish_status();
        }
    }

    fn get_result(&mut self, request: Request) {
        let Some((payload, responder)) = self.open(request) else { return };
        let decoded = self.decode(&self.shared.action.get_result.request, "get_result", &payload);
        let lookup = match decoded.as_ref().and_then(goal_id) {
            Some(id) => self.goals.result(id, responder, Instant::now()),
            None => Lookup::Unknown(responder),
        };
        match lookup {
            Lookup::Waiting => {}
            Lookup::Ended(responder, response) => {
                let response = response.to_vec();
                self.reply(responder, response);
            }
            Lookup::Unknown(responder) => {
                let Shared { registry, action, .. } = &*self.shared;
                let response_type = &action.get_result.response;
                // 零值的 status 就是 GoalStatus::Unknown
                let response = registry.zero_value(response_type).unwrap_or(Value::Message(Vec::new()));
                self.reply(responder, encode_response(registry, response_type, &response));
            }
        }
    }

    fn finished(&mut self, id: GoalId, outcome: GoalStatus, response: Vec<u8>) {
        self.active = None;
        let Some((status, response, waiters)) = self.goals.finish(id, outcome, response, Instant::now()) else {
            return;
        };
        let response = response.to_vec();
        if status != outcome {
            let error = "handler 返回了 Canceled, 但没有取消请求, 终态改为 ABORTED";
            self.shared.report_in_background(FailureKind::Handler, error);
        }
        self.publish_status();
        for responder in waiters {
            self.reply(responder, response.clone());
        }
    }
}

fn cancel_response(code: CancelCode, selected: Vec<GoalInfo>) -> Value<'static> {
    let selected = selected.into_iter().map(GoalInfo::to_value).collect();
    message([("return_code", Value::I64(code as i64)), ("goals_canceling", Value::List(selected))])
}
