//! action client (仿 rclpy 命名, 无 executor/spin): `Session.create_action_client`.
//!
//! - 协议由 `rosz_access` 在后台走完 (见其 action client), 这里的阻塞方法只是在等, 释放 GIL, 每 0.1 s 回 Python 查 Ctrl-C
//! - feedback 与 done 在 client 自有的一个回调线程里逐个跑, 抛异常只记日志. 没有阻塞方法要等这个线程, 所以在回调里都能调
//! - `call` 与 `send_goal` 被 Ctrl-C 打断时先取消 goal, 等到结论 (再按一次 Ctrl-C 就不等) 才抛出.
//!   进程退出时打断的只在后台取消, 不保证发得出去

use std::future::Future;
use std::sync::{Arc, Mutex, PoisonError};

use pyo3::exceptions::{PyRuntimeError, PyTypeError};
use pyo3::prelude::*;
use pyo3::types::PyTuple;
use rosz_access::{CANCEL_TIMEOUT, CancelOutcome, Error, GoalCallbacks, GoalStatus as Status, Registry, Value};
use tokio::sync::oneshot;

use crate::callback::{self, CallbackThreads, Invocation};
use crate::exit::{block_on_interruptible, detach};
use crate::message::MessageType;
use crate::service::duration;
use crate::value::to_value;
use crate::{RUNTIME, Session, to_py_err};

const UUID_TYPE: &str = "unique_identifier_msgs/msg/UUID";
/// `send_goal` 默认等接受应答多久, 秒. server 该立即应答, 同现场 rclpy client 的查询超时
pub(crate) const ACCEPT_TIMEOUT_SEC: f64 = 10.0;
/// `GoalHandle.cancel` 默认等应答多久, 秒
const CANCEL_TIMEOUT_SEC: f64 = CANCEL_TIMEOUT.as_secs_f64();

/// goal 的状态, 值同 `action_msgs/msg/GoalStatus` (去掉前缀 `STATUS_`).
#[pyclass(module = "rosz", frozen)]
struct GoalStatus;

#[pymethods]
impl GoalStatus {
    /// 不知道: server 没有这个 goal 了, 或没等到终态就下线了
    #[classattr]
    const UNKNOWN: i8 = Status::Unknown as i8;
    #[classattr]
    const ACCEPTED: i8 = Status::Accepted as i8;
    #[classattr]
    const EXECUTING: i8 = Status::Executing as i8;
    /// 取消已接受, 还没停下
    #[classattr]
    const CANCELING: i8 = Status::Canceling as i8;
    #[classattr]
    const SUCCEEDED: i8 = Status::Succeeded as i8;
    #[classattr]
    const CANCELED: i8 = Status::Canceled as i8;
    #[classattr]
    const ABORTED: i8 = Status::Aborted as i8;
}

/// 消息类型与回调线程, 建 client 时取好.
struct Shared {
    goal_type: Arc<MessageType>,
    result_type: Arc<MessageType>,
    feedback_type: Arc<MessageType>,
    uuid_type: Arc<MessageType>,
    threads: CallbackThreads,
}

impl Shared {
    /// 终态与结果给 Python: `(状态, 类型对象)`.
    fn outcome<'py>(
        &self,
        py: Python<'py>,
        (status, result): (Status, Value<'static>),
    ) -> PyResult<(i8, Bound<'py, PyAny>)> {
        Ok((status as i8, self.result_type.to_object(py, result)?))
    }

    /// 在回调线程上调用户的函数并等它返回, 抛异常则记日志. `kind` 为回调的名字.
    fn call(&self, kind: &'static str, prepare: impl FnOnce(Python<'_>) -> PyResult<Invocation> + Send + 'static) {
        if let Some(Err(error)) = self.threads.call(prepare, |returned| returned.map(drop)) {
            callback::log(move |py| {
                let arguments = (format!("action client 的 {kind} 出错"), error.into_value(py)).into_pyobject(py)?;
                Ok((callback::function(py, "log_error")?, arguments.unbind()))
            });
        }
    }

    fn feedback_callback(self: &Arc<Self>, function: Py<PyAny>) -> Arc<rosz_access::FeedbackCallback> {
        let (shared, function) = (self.clone(), Arc::new(function));
        Arc::new(move |feedback| {
            let (function, feedback_type) = (function.clone(), shared.feedback_type.clone());
            shared.call("feedback", move |py| {
                let feedback = feedback_type.to_object(py, feedback)?;
                Ok((function.clone_ref(py), (feedback,).into_pyobject(py)?.unbind()))
            });
        })
    }

    fn done_callback(self: &Arc<Self>, function: Py<PyAny>) -> rosz_access::DoneCallback {
        let shared = self.clone();
        Box::new(move |inner| {
            let handle = GoalHandle { inner, shared: shared.clone() };
            shared.call("done", move |py| Ok((function, (handle,).into_pyobject(py)?.unbind())));
        })
    }
}

pub(crate) fn create_client(
    py: Python<'_>,
    session: &Session,
    action_type: &str,
    action_name: &str,
) -> PyResult<ActionClient> {
    let session = session.inner.snapshot();
    let registry: Arc<Registry> = session.registry();
    let get = |part| MessageType::get(py, &registry, &format!("{}_{part}", action_type.trim_matches('/')));
    let shared = Shared {
        goal_type: get("Goal")?,
        result_type: get("Result")?,
        feedback_type: get("Feedback")?,
        uuid_type: MessageType::get(py, &registry, UUID_TYPE)?,
        threads: CallbackThreads::start(py, &format!("rosz {action_name} client"), 1)?,
    };
    let create = || RUNTIME.block_on(session.create_action_client(action_type, action_name));
    let client = detach(py, create)?.map_err(|e| to_py_err(py, e))?;
    Ok(ActionClient { inner: Mutex::new(Some(client)), shared: Arc::new(shared) })
}

fn check_callable(py: Python<'_>, function: Option<&Py<PyAny>>, usage: &str) -> PyResult<()> {
    match function {
        Some(function) if !function.bind(py).is_callable() => Err(PyTypeError::new_err(format!("{usage} 应可调用"))),
        _ => Ok(()),
    }
}

/// 没有交给 Python 就 drop 则放弃 goal: 打断可能恰好发生在刚被接受之后.
struct Unclaimed(Option<rosz_access::GoalHandle>);

impl Drop for Unclaimed {
    fn drop(&mut self) {
        if let Some(handle) = self.0.take() {
            handle.abandon();
        }
    }
}

/// 同 [`block_on_interruptible`], 被打断则等放弃了的 goal 的取消有结论 (最多 [`CANCEL_TIMEOUT`]) 再抛出.
fn block_on_goal<T: Send + 'static>(
    py: Python<'_>,
    client: rosz_access::ActionClient,
    future: impl Future<Output = Result<T, Error>> + Send + 'static,
) -> PyResult<T> {
    // 随 future 或它的结果一起 drop, 排在它们之后, 此时 goal 已放弃
    let (undropped, dropped) = oneshot::channel::<()>();
    let guarded = async move {
        let undropped = undropped;
        let output = future.await;
        (output, undropped)
    };
    let waited = block_on_interruptible(py, guarded);
    let (output, _) = waited.inspect_err(|_| {
        let settle = async move {
            let _ = dropped.await;
            client.wait_for_cancels(CANCEL_TIMEOUT).await
        };
        // 再次被打断就不等了, 抛出的仍是第一次的
        let _ = block_on_interruptible(py, settle);
    })?;
    output.map_err(|e| to_py_err(py, e))
}

/// action client. `destroy()` (或出 `with`) 后不能再发 goal, 已发的不受影响.
#[pyclass(module = "rosz", frozen)]
pub(crate) struct ActionClient {
    inner: Mutex<Option<rosz_access::ActionClient>>,
    shared: Arc<Shared>,
}

impl ActionClient {
    fn client(&self) -> PyResult<rosz_access::ActionClient> {
        let guard = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        guard.clone().ok_or_else(|| PyRuntimeError::new_err("action client 已撤销"))
    }
}

#[pymethods]
impl ActionClient {
    /// 等到有 server (只看 send_goal 的 token); `timeout_sec` 为 None 时一直等. 超时为 False.
    #[pyo3(signature = (timeout_sec=None))]
    fn wait_for_server(&self, py: Python<'_>, timeout_sec: Option<f64>) -> PyResult<bool> {
        let client = self.client()?;
        block_on_interruptible(py, async move { client.wait_for_server(timeout_sec.map(duration)).await })
    }

    /// 现在有没有 server.
    fn server_is_ready(&self) -> PyResult<bool> {
        Ok(self.client()?.server_is_ready())
    }

    /// 发 goal (类型对象或 dict), 等到它结束, 返回 `(终态, 结果)`. 终态为 `rosz.GoalStatus` 的值, 不是 SUCCEEDED 也不抛异常.
    /// `feedback(feedback)` 在回调线程里跑. `timeout_sec` 为 None 时一直等.
    ///
    /// 什么都没发出: 不合定义抛 `rosz.EncodeError`, 没有 server 抛 `rosz.ServiceUnavailable`. 没有执行: server 拒绝抛
    /// `rosz.GoalRejected`. 结果未知: 超时抛 `rosz.CallTimeout`, server 下线抛 `rosz.ServerLost`.
    ///
    /// 超时或被 Ctrl-C 打断时先取消, 最多再等 5 s 取消的结论才抛出. 抛出时 goal 可能还没停下, 见 README "action client".
    #[pyo3(signature = (goal, timeout_sec=None, feedback=None))]
    fn call<'py>(
        &self,
        py: Python<'py>,
        goal: &Bound<'py, PyAny>,
        timeout_sec: Option<f64>,
        feedback: Option<Py<PyAny>>,
    ) -> PyResult<(i8, Bound<'py, PyAny>)> {
        check_callable(py, feedback.as_ref(), "feedback(feedback)")?;
        let client = self.client()?;
        let goal = to_value(goal, &self.shared.goal_type)?;
        let feedback = feedback.map(|function| self.shared.feedback_callback(function));
        let caller = client.clone();
        let call = async move { caller.call(goal, timeout_sec.map(duration), feedback).await };
        self.shared.outcome(py, block_on_goal(py, client, call)?)
    }

    /// 发 goal (类型对象或 dict), 等到 server 接受, 返回 `GoalHandle`. 之后 goal 不受它影响: 没人持有也照常执行, 照常回调.
    /// `feedback(feedback)` 与 `done(goal_handle)` 在回调线程里跑. `done` 在 goal 有结论 (含 server 下线) 后调一次,
    /// 排在已收到的 feedback 之后, 里面 `goal_handle.result()` 立即返回或抛出.
    ///
    /// `timeout_sec` 为等接受应答的时限, 最长 600 s. 抛的异常与超时, 打断时的取消同 `call`, 此时回调都不会再调.
    #[pyo3(signature = (goal, feedback=None, done=None, timeout_sec=ACCEPT_TIMEOUT_SEC))]
    fn send_goal(
        &self,
        py: Python<'_>,
        goal: &Bound<'_, PyAny>,
        feedback: Option<Py<PyAny>>,
        done: Option<Py<PyAny>>,
        timeout_sec: f64,
    ) -> PyResult<GoalHandle> {
        check_callable(py, feedback.as_ref(), "feedback(feedback)")?;
        check_callable(py, done.as_ref(), "done(goal_handle)")?;
        let client = self.client()?;
        let goal = to_value(goal, &self.shared.goal_type)?;
        let callbacks = GoalCallbacks {
            feedback: feedback.map(|function| self.shared.feedback_callback(function)),
            done: done.map(|function| self.shared.done_callback(function)),
        };
        let sender = client.clone();
        let send = async move {
            let handle = sender.send_goal(goal, Some(duration(timeout_sec)), callbacks).await?;
            Ok(Unclaimed(Some(handle)))
        };
        let inner = block_on_goal(py, client, send)?.0.take().expect("刚放进去");
        Ok(GoalHandle { inner, shared: self.shared.clone() })
    }

    /// 带首 `/` 的 action 名
    #[getter]
    fn action_name(&self) -> PyResult<String> {
        Ok(self.client()?.name().to_owned())
    }

    /// `包/action/类型`
    #[getter]
    fn action_type(&self) -> PyResult<String> {
        Ok(self.client()?.action_type().to_owned())
    }

    /// 撤销: 再调用抛 RuntimeError. 已发的 goal 照常执行, 句柄与回调照常用, 都有了结论且句柄都没人持有后才撤销端点.
    fn destroy(&self, py: Python<'_>) -> PyResult<()> {
        let client = self.inner.lock().unwrap_or_else(PoisonError::into_inner).take();
        detach(py, || drop(client))
    }

    fn __enter__(slf: PyRef<'_, Self>) -> PyRef<'_, Self> {
        slf
    }

    #[pyo3(signature = (*_args))]
    fn __exit__(&self, py: Python<'_>, _args: &Bound<'_, PyTuple>) -> PyResult<()> {
        self.destroy(py)
    }

    fn __repr__(&self) -> String {
        match self.client() {
            Ok(client) => format!("<rosz.ActionClient {} {}>", client.name(), client.action_type()),
            Err(_) => "<rosz.ActionClient 已撤销>".into(),
        }
    }
}

/// 已被接受的 goal. 丢掉它不会取消 goal.
#[pyclass(module = "rosz", frozen)]
struct GoalHandle {
    inner: rosz_access::GoalHandle,
    shared: Arc<Shared>,
}

#[pymethods]
impl GoalHandle {
    /// goal 的 id, `unique_identifier_msgs/msg/UUID` 的类型对象
    #[getter]
    fn goal_id<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyAny>> {
        let uuid = Value::Bytes(self.inner.goal_id().to_vec().into());
        self.shared.uuid_type.to_object(py, Value::Message(vec![("uuid".into(), uuid)]))
    }

    /// 已知的最新状态 (`rosz.GoalStatus` 的值), 不发请求. 未结束时来自 status 话题与取消应答, 比 server 晚; 结束后为终态.
    /// 没等到终态 server 就下线, 或 server 没有这个 goal 了, 为 UNKNOWN: goal 可能仍在执行.
    #[getter]
    fn status(&self) -> i8 {
        self.inner.status() as i8
    }

    /// 等到 goal 结束, 返回 `(终态, 结果)`, 可以反复调. `timeout_sec` 为 None 时一直等, 超时抛 `rosz.CallTimeout`,
    /// 超时与 Ctrl-C 都不取消 goal. server 下线抛 `rosz.ServerLost`, goal 可能仍在执行.
    /// 终态为 UNKNOWN (结果为零值) 是 server 在线但没有这个 goal 了, 怎么结束的未知.
    #[pyo3(signature = (timeout_sec=None))]
    fn result<'py>(&self, py: Python<'py>, timeout_sec: Option<f64>) -> PyResult<(i8, Bound<'py, PyAny>)> {
        let handle = self.inner.clone();
        let outcome = block_on_interruptible(py, async move { handle.result(timeout_sec.map(duration)).await })?;
        self.shared.outcome(py, outcome.map_err(|e| to_py_err(py, e))?)
    }

    /// 请求取消, 等 server 应答. 只有 server 接受了这次请求才返回 True. 接受不等于已停下, 停下与否看 `result()`.
    ///
    /// 返回 False 时 goal 可能仍在执行: server 拒绝, 已在取消或已结束 (应答分不出这两种), 或 server 没有这个 goal 了.
    /// 取消有没有生效未知: `timeout_sec` 内没有应答抛 `rosz.CallTimeout`, 等应答时 server 下线抛 `rosz.ServerLost`.
    /// server 已不在则不发, 抛 `rosz.ServiceUnavailable`, goal 可能仍在执行.
    #[pyo3(signature = (timeout_sec=CANCEL_TIMEOUT_SEC))]
    fn cancel(&self, py: Python<'_>, timeout_sec: f64) -> PyResult<bool> {
        let handle = self.inner.clone();
        let canceled = block_on_interruptible(py, async move { handle.cancel(duration(timeout_sec)).await })?;
        Ok(canceled.map_err(|e| to_py_err(py, e))? == CancelOutcome::Canceling)
    }

    fn __repr__(&self) -> String {
        format!("<rosz.GoalHandle {:?}>", self.inner.status())
    }
}

pub(crate) fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    m.add_class::<ActionClient>()?;
    m.add_class::<GoalHandle>()?;
    m.add_class::<GoalStatus>()?;
    Ok(())
}
