//! action (仿 rclpy 命名, 无 executor/spin): `Session.create_action_server`.
//!
//! handler 与 `on_failure` 在一个回调线程里跑, accept 与 on_cancel 登记的函数在另一个里跑, 都与应答请求的控制通路分开,
//! 所以 handler 一直占着 GIL 时也照常应答 (见 `rosz_access` 的 action server). 失败记日志的方式同服务.

use std::sync::{Arc, Mutex, PoisonError};

use pyo3::exceptions::{PyRuntimeError, PyTypeError};
use pyo3::prelude::*;
use pyo3::types::PyTuple;
use rosz_access::{ActionServerOptions, BoxError, CancelHook, Outcome, Value};

use crate::callback::{self, CallbackThreads};
use crate::caller::{self, Caller};
use crate::exit::{block_on, detach};
use crate::message::MessageType;
use crate::service::{DESTROY_TIMEOUT_SEC, duration, failure_options};
use crate::value::to_value;
use crate::{Session, to_py_err};

const UUID_TYPE: &str = "unique_identifier_msgs/msg/UUID";

/// handler 返回它即以 CANCELED 结束: `return rosz.Canceled(result)`.
/// 没有取消请求时 (`handle.cancel_requested` 为 False) 返回它不合状态机, 记日志并改为 ABORTED, 结果照用.
#[pyclass(module = "rosz", frozen, get_all)]
struct Canceled {
    /// 结果 (类型对象或 dict)
    result: Py<PyAny>,
}

#[pymethods]
impl Canceled {
    #[new]
    fn new(result: Py<PyAny>) -> Self {
        Canceled { result }
    }
}

/// handler 返回它即以 ABORTED 结束: `return rosz.Aborted(result)`. 业务失败与带原因的拒绝都用它.
#[pyclass(module = "rosz", frozen, get_all)]
struct Aborted {
    /// 结果 (类型对象或 dict)
    result: Py<PyAny>,
}

#[pymethods]
impl Aborted {
    #[new]
    fn new(result: Py<PyAny>) -> Self {
        Aborted { result }
    }
}

/// 收到的 goal 的类型与回调线程, 建 server 时取好.
struct Handler {
    threads: CallbackThreads,
    hook_threads: CallbackThreads,
    function: Py<PyAny>,
    goal_type: Arc<MessageType>,
    result_type: Arc<MessageType>,
    feedback_type: Arc<MessageType>,
    uuid_type: Arc<MessageType>,
}

impl Handler {
    /// 在回调线程上调 handler.
    fn call(
        self: &Arc<Self>,
        goal: Value<'static>,
        handle: rosz_access::ServerGoalHandle,
    ) -> Result<Outcome, BoxError> {
        let (prepared, finished) = (self.clone(), self.clone());
        let outcome = self.threads.call(
            move |py| {
                let goal = prepared.goal_type.to_object(py, goal)?;
                let handle = Py::new(py, ServerGoalHandle { inner: handle, server: prepared.clone() })?;
                Ok((prepared.function.clone_ref(py), (goal, handle).into_pyobject(py)?.unbind()))
            },
            move |returned| {
                let returned = returned?;
                let py = returned.py();
                let result = |result: &Bound<'_, PyAny>| to_value(result, &finished.result_type);
                if let Ok(canceled) = returned.cast::<Canceled>() {
                    result(canceled.get().result.bind(py)).map(Outcome::Canceled)
                } else if let Ok(aborted) = returned.cast::<Aborted>() {
                    result(aborted.get().result.bind(py)).map(Outcome::Aborted)
                } else {
                    result(&returned).map(Outcome::Succeeded)
                }
            },
        );
        Ok(outcome.ok_or("进程正在退出")??)
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn create_server(
    py: Python<'_>,
    session: &Session,
    action_type: &str,
    action_name: &str,
    handler: Py<PyAny>,
    accept: Option<Py<PyAny>>,
    result_timeout_sec: f64,
    on_failure: Option<Py<PyAny>>,
) -> PyResult<ActionServer> {
    if !handler.bind(py).is_callable() {
        return Err(PyTypeError::new_err("handler 应可调用: handler(goal, handle) -> result"));
    }
    if accept.as_ref().is_some_and(|function| !function.bind(py).is_callable()) {
        return Err(PyTypeError::new_err("accept 应可调用: accept(goal) -> bool"));
    }
    if on_failure.as_ref().is_some_and(|function| !function.bind(py).is_callable()) {
        return Err(PyTypeError::new_err("on_failure 应可调用: on_failure(error, result) -> result"));
    }
    let session = session.inner.snapshot();
    let registry = session.registry();
    let get = |part| MessageType::get(py, &registry, &format!("{}_{part}", action_type.trim_matches('/')));
    let handler = Arc::new(Handler {
        goal_type: get("Goal")?,
        result_type: get("Result")?,
        feedback_type: get("Feedback")?,
        uuid_type: MessageType::get(py, &registry, UUID_TYPE)?,
        threads: CallbackThreads::start(py, &format!("rosz {action_name}"), 1)?,
        hook_threads: CallbackThreads::start(py, &format!("rosz {action_name} hook"), 1)?,
        function: handler,
    });
    let options = ActionServerOptions {
        accept: accept.map(|accept| accept_callback(&handler, accept)),
        result_timeout: duration(result_timeout_sec),
        failure: failure_options("action", &handler.threads, on_failure, &handler.result_type),
    };
    let run = {
        let handler = handler.clone();
        move |goal, handle| handler.call(goal, handle)
    };
    let create = {
        let (session, action_type, action_name) = (session.clone(), action_type.to_owned(), action_name.to_owned());
        async move { session.create_action_server(&action_type, &action_name, options, run).await }
    };
    let server = block_on(py, create)?;
    Ok(ActionServer {
        name: server.name().to_owned(),
        action_type: server.action_type().to_owned(),
        inner: Mutex::new(Some(server)),
        handler,
    })
}

/// 在钩子线程上调 accept, 返回值取真假.
fn accept_callback(handler: &Arc<Handler>, accept: Py<PyAny>) -> Arc<rosz_access::AcceptCallback> {
    let (threads, goal_type) = (handler.hook_threads.clone(), handler.goal_type.clone());
    let accept = Arc::new(accept);
    Arc::new(move |goal: &Value<'static>| {
        let (accept, goal_type, goal) = (accept.clone(), goal_type.clone(), goal.clone());
        let outcome = threads.call(
            move |py| {
                let arguments = (accept.clone_ref(py), goal_type.to_object(py, goal)?).into_pyobject(py)?.unbind();
                Ok((callback::function(py, "is_accepted")?, arguments))
            },
            |returned| returned?.extract::<bool>(),
        );
        Ok(outcome.ok_or("进程正在退出")??)
    })
}

/// action server. `destroy()` (或出 `with`) 取消在途 goal, 限时等它结束, 再撤销.
#[pyclass(module = "rosz", frozen)]
pub(crate) struct ActionServer {
    inner: Mutex<Option<rosz_access::ActionServer>>,
    handler: Arc<Handler>,
    name: String,
    action_type: String,
}

#[pymethods]
impl ActionServer {
    /// 带首 `/` 的 action 名
    #[getter]
    fn action_name(&self) -> &str {
        &self.name
    }

    /// `包/action/类型`
    #[getter]
    fn action_type(&self) -> &str {
        &self.action_type
    }

    /// 拒绝新 goal, 取消在途的, 最多等 `timeout_sec` 让它结束 (期间照常应答取消与取结果), 再撤销全部端点. 超时后不打断
    /// handler, 但其结果丢弃 (记日志), feedback 不再发. 在本 server 的 handler, accept, on_failure 或 on_cancel 登记的函数里调时不等,
    /// 撤销照样在后台进行.
    #[pyo3(signature = (timeout_sec=DESTROY_TIMEOUT_SEC))]
    fn destroy(&self, py: Python<'_>, timeout_sec: f64) -> PyResult<()> {
        let inner = self.inner.lock().unwrap_or_else(PoisonError::into_inner).take();
        let Some(server) = inner else { return Ok(()) };
        let in_callback = self.handler.threads.is_current() || self.handler.hook_threads.is_current();
        let timeout = duration(timeout_sec);
        // 不可打断: server 已取出, 撤销要做完; 等待有 `timeout_sec` 时限
        detach(py, || if in_callback { server.close_in_background(timeout) } else { server.close(timeout) })
    }

    fn __enter__(slf: PyRef<'_, Self>) -> PyRef<'_, Self> {
        slf
    }

    #[pyo3(signature = (*_args))]
    fn __exit__(&self, py: Python<'_>, _args: &Bound<'_, PyTuple>) -> PyResult<()> {
        self.destroy(py, DESTROY_TIMEOUT_SEC)
    }

    fn __repr__(&self) -> String {
        format!("<rosz.ActionServer {} {}>", self.name, self.action_type)
    }
}

/// 在执行的 goal 的句柄, 传给 handler. 可以交给别的线程用; goal 结束后各方法不再起作用.
#[pyclass(module = "rosz", frozen)]
struct ServerGoalHandle {
    inner: rosz_access::ServerGoalHandle,
    server: Arc<Handler>,
}

#[pymethods]
impl ServerGoalHandle {
    /// goal 的 id, `unique_identifier_msgs/msg/UUID` 的类型对象
    #[getter]
    fn goal_id<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyAny>> {
        let uuid = Value::Bytes(self.inner.goal_id().to_vec().into());
        self.server.uuid_type.to_object(py, Value::Message(vec![("uuid".into(), uuid)]))
    }

    /// 发来 goal 的一方 (`rosz.Caller`), 认不出为 None, 见 README "发起方". 它的 token 还没到时最多等 1 s.
    /// 要在 handler 一开始就取: 对方撤销 client 之后就认不出了.
    fn caller(&self, py: Python<'_>) -> PyResult<Option<Caller>> {
        caller::of_goal(py, &self.inner)
    }

    /// 已请求取消 (对端取消, 或 `destroy` 正在等). 要不要停由 handler 决定.
    #[getter]
    fn cancel_requested(&self) -> bool {
        self.inner.cancel_requested()
    }

    /// 登记取消时要调的函数 (无参数, 须快), 供阻塞在外部调用里的 handler 打断自己. 取消请求到时在钩子线程里调一次.
    /// 只留最后登记的, None 为撤掉; 返回时之前登记的要么不会再调, 要么已调完. 登记时取消已经到了也会调, 调完才返回.
    /// handler 返回后不再调. 在这些函数里再登记抛 RuntimeError.
    fn on_cancel(&self, py: Python<'_>, function: Option<Py<PyAny>>) -> PyResult<()> {
        if function.as_ref().is_some_and(|function| !function.bind(py).is_callable()) {
            return Err(PyTypeError::new_err("on_cancel 的参数应为可调用对象 (无参数) 或 None"));
        }
        if self.server.hook_threads.is_current() {
            return Err(PyRuntimeError::new_err("不能在 on_cancel 登记的函数里再登记"));
        }
        let hook = function.map(|function| {
            let threads = self.server.hook_threads.clone();
            Box::new(move || {
                let invoke = move |py: Python<'_>| Ok((function, PyTuple::empty(py).unbind()));
                threads.call(invoke, |returned| returned.map(drop)).unwrap_or(Ok(()))?;
                Ok(())
            }) as CancelHook
        });
        detach(py, || self.inner.on_cancel(hook))
    }

    /// 按定义校验 (`包/action/类型_Feedback` 的类型对象或 dict) 并发出; 不合定义抛 `rosz.EncodeError`, 什么也不发.
    /// goal 已结束或 server 已撤销时不发, 也不抛异常.
    fn publish_feedback(&self, py: Python<'_>, feedback: &Bound<'_, PyAny>) -> PyResult<()> {
        let value = to_value(feedback, &self.server.feedback_type)?;
        detach(py, || self.inner.publish_feedback(value))?.map_err(|e| to_py_err(py, e))
    }
}

pub(crate) fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    m.add_class::<ActionServer>()?;
    m.add_class::<ServerGoalHandle>()?;
    m.add_class::<Canceled>()?;
    m.add_class::<Aborted>()?;
    Ok(())
}
