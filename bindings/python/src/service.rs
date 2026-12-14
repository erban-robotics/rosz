//! 服务 (仿 rclpy 命名, 无 executor/spin): `Session.create_service` 与 `Session.create_client`.
//!
//! - callback 在服务自有的回调线程里跑, 参数为请求与零值应答的类型对象, 返回应答 (类型对象或 dict).
//!   callback 抛异常, 返回值不合定义或请求解不了时, 先经 `logging.getLogger("rosz")` 记 error (带 traceback),
//!   再由 `on_failure(error, response)` 决定应答, 没给时回零值应答.
//! - client 的 `call` / `wait_for_service` 阻塞时释放 GIL, 每 0.1 s 回 Python 查 Ctrl-C. `call` 失败抛 `rosz.CallError` 的子类.

use std::error::Error;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use pyo3::exceptions::{PyException, PyRuntimeError, PyTypeError};
use pyo3::prelude::*;
use pyo3::types::PyTuple;
use rosz_access::{
    BoxError, DecodeError, EncodeError, Failure, FailureHook, FailureKind, FailureOptions, ServiceOptions, Value,
};

use crate::Session;
use crate::callback::{self, CallbackThreads};
use crate::caller::Caller;
use crate::exit::{block_on, detach};
use crate::message::MessageType;
use crate::value::{self, to_value};

/// `destroy` 默认最多等这么久, 秒: 短于 `docker stop` 的 10 s 宽限, 长 callback 拖不到被强杀
pub(crate) const DESTROY_TIMEOUT_SEC: f64 = 5.0;

pyo3::create_exception!(rosz, CallError, PyException, "阻塞调用失败");
pyo3::create_exception!(
    rosz,
    ServiceUnavailable,
    CallError,
    "发送时没有服务端 (同名, 类型与其 hash 一致): 没有发出, 什么都没发生"
);
pyo3::create_exception!(rosz, CallTimeout, CallError, "已发出, 时限内没有应答: 结果未知");
pyo3::create_exception!(
    rosz,
    ServerLost,
    CallError,
    "已发出, 服务端在应答前下线, 或放弃了请求 (不应答即结束): 结果未知"
);
pyo3::create_exception!(rosz, GoalRejected, CallError, "action server 不接受 goal (忙, 或 accept 不同意): 没有执行");

/// 抛给 Python 的调用失败.
pub(crate) fn call_error(error: &rosz_access::CallError) -> PyErr {
    let message = error.to_string();
    match error {
        rosz_access::CallError::ServiceUnavailable(_) => ServiceUnavailable::new_err(message),
        rosz_access::CallError::Timeout { .. } | rosz_access::CallError::GoalTimeout { .. } => {
            CallTimeout::new_err(message)
        }
        rosz_access::CallError::GoalRejected(_) => GoalRejected::new_err(message),
        rosz_access::CallError::ServerLost(_) => ServerLost::new_err(message),
    }
}

/// 服务端失败里的错误转 Python 异常: callback 抛的原样 (带 traceback), 编解码错误为对应的异常, 其余为 RuntimeError.
fn failure_exception(py: Python<'_>, error: &(dyn Error + Send + Sync + 'static)) -> Py<PyAny> {
    let exception = if let Some(e) = error.downcast_ref::<PyErr>() {
        e.clone_ref(py)
    } else if let Some(e) = error.downcast_ref::<EncodeError>() {
        value::encode_error(py, e)
    } else if let Some(e) = error.downcast_ref::<DecodeError>() {
        value::DecodeError::new_err(e.to_string())
    } else {
        PyRuntimeError::new_err(error.to_string())
    };
    exception.into_value(py).into_any()
}

/// 失败记日志, 再在回调线程上调 `on_failure`. `endpoint` 为端点种类, 如 "服务".
pub(crate) fn failure_options(
    endpoint: &'static str,
    threads: &CallbackThreads,
    on_failure: Option<Py<PyAny>>,
    response_type: &Arc<MessageType>,
) -> FailureOptions {
    let report = move |failure: &Failure| {
        let kind = match failure.kind {
            FailureKind::BadRequest => "请求不合定义",
            FailureKind::Handler => "callback 出错",
            FailureKind::BadResponse => "callback 返回值不合定义",
            FailureKind::Accept => "accept 出错, 按拒绝应答",
            FailureKind::OnCancel => "on_cancel 登记的函数出错",
            FailureKind::Hook => "on_failure 出错或返回值不合定义, 改回零值应答",
            FailureKind::Reply => "应答没有发出",
        };
        let (text, error) = (format!("{endpoint} {} {kind}", failure.name), failure.error.clone());
        callback::log(move |py| {
            let arguments = (text, failure_exception(py, &*error)).into_pyobject(py)?.unbind();
            Ok((callback::function(py, "log_error")?, arguments))
        });
    };
    let on_failure = on_failure.map(|function| {
        let (threads, function, response_type) = (threads.clone(), Arc::new(function), response_type.clone());
        let hook = move |failure: &Failure, response: Value<'static>| {
            let (error, ty) = (failure.error.clone(), response_type.clone());
            call_python(&threads, function.clone(), response_type.clone(), move |py| {
                Ok((failure_exception(py, &*error), ty.to_object(py, response)?).into_pyobject(py)?.unbind())
            })
        };
        Arc::new(hook) as Arc<FailureHook>
    });
    FailureOptions { on_failure, report: Some(Arc::new(report)) }
}

/// 在回调线程上以 `arguments` 调 `function`, 返回的 `response_type` 应答转值树.
fn call_python(
    threads: &CallbackThreads,
    function: Arc<Py<PyAny>>,
    response_type: Arc<MessageType>,
    arguments: impl FnOnce(Python<'_>) -> PyResult<Py<PyTuple>> + Send + 'static,
) -> Result<Value<'static>, BoxError> {
    let outcome = threads.call(
        move |py| Ok((function.clone_ref(py), arguments(py)?)),
        move |returned| to_value(&returned?, &response_type),
    );
    Ok(outcome.ok_or("进程正在退出")??)
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn create_service(
    py: Python<'_>,
    session: &Session,
    srv_type: &str,
    srv_name: &str,
    callback: Py<PyAny>,
    workers: usize,
    on_failure: Option<Py<PyAny>>,
    with_caller: bool,
) -> PyResult<Service> {
    if !callback.bind(py).is_callable() {
        return Err(PyTypeError::new_err("callback 应可调用: callback(request, response) -> response"));
    }
    if on_failure.as_ref().is_some_and(|function| !function.bind(py).is_callable()) {
        return Err(PyTypeError::new_err("on_failure 应可调用: on_failure(error, response) -> response"));
    }
    let session = session.inner.snapshot();
    let (request_type, response_type) = service_types(py, &session, srv_type)?;
    let threads = CallbackThreads::start(py, &format!("rosz {srv_name}"), workers)?;
    let options = ServiceOptions { workers, failure: failure_options("服务", &threads, on_failure, &response_type) };
    let (handler_threads, callback) = (threads.clone(), Arc::new(callback));
    // caller: 外层 None 为不给这个参数, 内层 None 为认不出
    let handler = move |request: Value<'static>, response: Value<'static>, caller: Option<Option<Caller>>| {
        let (request_type, ty) = (request_type.clone(), response_type.clone());
        call_python(&handler_threads, callback.clone(), response_type.clone(), move |py| {
            let (request, response) = (request_type.to_object(py, request)?, ty.to_object(py, response)?);
            Ok(match caller {
                Some(caller) => (request, response, caller).into_pyobject(py)?.unbind(),
                None => (request, response).into_pyobject(py)?.unbind(),
            })
        })
    };
    let (create_session, srv_type, srv_name) = (session.clone(), srv_type.to_owned(), srv_name.to_owned());
    let create = async move {
        if with_caller {
            let handler = move |request, response, caller: Option<rosz_access::Caller>| {
                handler(request, response, Some(caller.map(Caller::from)))
            };
            create_session.create_service_with_caller(&srv_type, &srv_name, options, handler).await
        } else {
            let handler = move |request, response| handler(request, response, None);
            create_session.create_service(&srv_type, &srv_name, options, handler).await
        }
    };
    let service = block_on(py, create)?;
    Ok(Service {
        name: service.name().to_owned(),
        srv_type: service.srv_type().to_owned(),
        inner: Mutex::new(Some((service, threads))),
    })
}

pub(crate) fn create_client(py: Python<'_>, session: &Session, srv_type: &str, srv_name: &str) -> PyResult<Client> {
    let session = session.inner.snapshot();
    let (request_type, response_type) = service_types(py, &session, srv_type)?;
    let create = {
        let (session, srv_type, srv_name) = (session.clone(), srv_type.to_owned(), srv_name.to_owned());
        async move { session.create_client(&srv_type, &srv_name).await }
    };
    let client = block_on(py, create)?;
    Ok(Client { inner: Mutex::new(Some(client)), request_type, response_type })
}

/// 服务的请求与应答类型.
fn service_types(
    py: Python<'_>,
    session: &rosz_access::Session,
    srv_type: &str,
) -> PyResult<(Arc<MessageType>, Arc<MessageType>)> {
    let get = |part| MessageType::get(py, &session.registry(), &format!("{}_{part}", srv_type.trim_matches('/')));
    Ok((get("Request")?, get("Response")?))
}

/// 服务端. `destroy()` (或出 `with`) 限时等已收到的请求处理完, 再撤销.
#[pyclass(module = "rosz", frozen)]
pub(crate) struct Service {
    inner: Mutex<Option<(rosz_access::Service, CallbackThreads)>>,
    name: String,
    srv_type: String,
}

#[pymethods]
impl Service {
    /// 带首 `/` 的服务名
    #[getter]
    fn srv_name(&self) -> &str {
        &self.name
    }

    /// `包/srv/类型`
    #[getter]
    fn srv_type(&self) -> &str {
        &self.srv_type
    }

    /// 不再收请求, 最多等 `timeout_sec` 让已收到的请求处理完, 再撤销 (撤 queryable 与 token). 超时后还没开始的
    /// 请求不再处理, 正在跑的 callback 不打断但其应答丢弃 (都记日志). 在本服务的 callback 里调时不等, 应答照发.
    #[pyo3(signature = (timeout_sec=DESTROY_TIMEOUT_SEC))]
    fn destroy(&self, py: Python<'_>, timeout_sec: f64) -> PyResult<()> {
        let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner()).take();
        let Some((service, threads)) = inner else { return Ok(()) };
        let in_callback = threads.is_current();
        let timeout = duration(timeout_sec);
        // 不可打断: 服务已取出, 撤销要做完; 等待有 `timeout_sec` 时限
        detach(py, || if in_callback { drop(service) } else { service.close(timeout) })
    }

    fn __enter__(slf: PyRef<'_, Self>) -> PyRef<'_, Self> {
        slf
    }

    #[pyo3(signature = (*_args))]
    fn __exit__(&self, py: Python<'_>, _args: &Bound<'_, PyTuple>) -> PyResult<()> {
        self.destroy(py, DESTROY_TIMEOUT_SEC)
    }

    fn __repr__(&self) -> String {
        format!("<rosz.Service {} {}>", self.name, self.srv_type)
    }
}

/// 通用服务客户端. `destroy()` (或出 `with`) 即撤销.
#[pyclass(module = "rosz", frozen)]
pub(crate) struct Client {
    inner: Mutex<Option<rosz_access::Client>>,
    request_type: Arc<MessageType>,
    response_type: Arc<MessageType>,
}

impl Client {
    fn client(&self) -> PyResult<rosz_access::Client> {
        let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        guard.clone().ok_or_else(|| PyRuntimeError::new_err("客户端已撤销"))
    }
}

/// 秒数转时长; 负数为 0, 大到放不下 (如 inf) 为最长.
pub(crate) fn duration(sec: f64) -> Duration {
    Duration::try_from_secs_f64(sec.max(0.0)).unwrap_or(Duration::MAX)
}

#[pymethods]
impl Client {
    /// 等到有服务端 (只看 SS token); `timeout_sec` 为 None 时一直等 (同 rclpy). 超时为 False.
    #[pyo3(signature = (timeout_sec=None))]
    fn wait_for_service(&self, py: Python<'_>, timeout_sec: Option<f64>) -> PyResult<bool> {
        let client = self.client()?;
        block_on(py, async move { Ok(client.wait_for_service(timeout_sec.map(duration)).await) })
    }

    /// 现在有没有服务端.
    fn service_is_ready(&self) -> PyResult<bool> {
        Ok(self.client()?.service_is_ready())
    }

    /// 按定义校验请求 (类型对象或 dict) 后调用, 返回应答的类型对象. 请求不合定义抛 `rosz.EncodeError`, 没有服务端抛 `rosz.ServiceUnavailable`,
    /// 都什么也不发. 发出后结果未知的失败: 时限内没有应答抛 `rosz.CallTimeout`, 服务端下线抛 `rosz.ServerLost`.
    /// `timeout_sec` 最长 600 s, 为 None 时取此值 (同 rmw_zenoh 默认).
    #[pyo3(signature = (request, timeout_sec=None))]
    fn call(&self, py: Python<'_>, request: &Bound<'_, PyAny>, timeout_sec: Option<f64>) -> PyResult<Py<PyAny>> {
        let client = self.client()?;
        let value = to_value(request, &self.request_type)?;
        let timeout = timeout_sec.map(duration);
        let response = block_on(py, async move { client.call(&value, timeout).await })?;
        Ok(self.response_type.to_object(py, response)?.unbind())
    }

    /// 带首 `/` 的服务名
    #[getter]
    fn srv_name(&self) -> PyResult<String> {
        Ok(self.client()?.name().to_owned())
    }

    /// `包/srv/类型`
    #[getter]
    fn srv_type(&self) -> PyResult<String> {
        Ok(self.client()?.srv_type().to_owned())
    }

    /// 撤销 (撤 querier 与 token). 再调用抛 RuntimeError.
    fn destroy(&self) {
        self.inner.lock().unwrap_or_else(|e| e.into_inner()).take();
    }

    fn __enter__(slf: PyRef<'_, Self>) -> PyRef<'_, Self> {
        slf
    }

    #[pyo3(signature = (*_args))]
    fn __exit__(&self, _args: &Bound<'_, PyTuple>) {
        self.destroy();
    }

    fn __repr__(&self) -> String {
        match self.client() {
            Ok(c) => format!("<rosz.Client {} {}>", c.name(), c.srv_type()),
            Err(_) => "<rosz.Client 已撤销>".into(),
        }
    }
}

pub(crate) fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    m.add_class::<Service>()?;
    m.add_class::<Client>()?;
    m.add("CallError", m.py().get_type::<CallError>())?;
    m.add("ServiceUnavailable", m.py().get_type::<ServiceUnavailable>())?;
    m.add("CallTimeout", m.py().get_type::<CallTimeout>())?;
    m.add("ServerLost", m.py().get_type::<ServerLost>())?;
    m.add("GoalRejected", m.py().get_type::<GoalRejected>())?;
    Ok(())
}
