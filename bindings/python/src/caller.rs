//! 请求的发起方与其会话的监视: 服务 callback 的 `caller` 参数, action 的 `handle.caller()`.

use pyo3::prelude::*;

use crate::exit::{block_on_interruptible, detach};
use crate::service::duration;
use crate::{RUNTIME, to_py_err};

/// 请求的发起方. 由对端自报的 gid 认出, 不能用来做鉴权; 只认得 rosz 的 client, 见 README "发起方".
#[pyclass(module = "rosz", frozen)]
pub(crate) struct Caller {
    inner: rosz_access::Caller,
}

impl From<rosz_access::Caller> for Caller {
    fn from(inner: rosz_access::Caller) -> Self {
        Caller { inner }
    }
}

#[pymethods]
impl Caller {
    /// 发起方的会话 id. 同一会话上的 client 都相同, 各会话不同, 进程重启后也不同.
    #[getter]
    fn session_id(&self) -> String {
        self.inner.session_id()
    }

    /// 从现在起监视发起方的会话. 已经下线的, 返回时 `is_gone` 就为 True.
    fn watch(&self, py: Python<'_>) -> PyResult<SessionWatch> {
        let caller = self.inner.clone();
        let inner = block_on_interruptible(py, async move { caller.watch().await })?;
        Ok(SessionWatch { inner: Some(inner.map_err(|e| to_py_err(py, e))?) })
    }

    fn __repr__(&self) -> String {
        format!("<rosz.Caller {}>", self.inner.session_id())
    }
}

/// 对一个会话的监视. 没人引用即停止. 判为下线后不再变回, 断开又重连的也算下线过; 本端与 router 断开时, 其他会话都算下线.
#[pyclass(module = "rosz", frozen)]
pub(crate) struct SessionWatch {
    /// 只在析构时取走
    inner: Option<rosz_access::SessionWatch>,
}

impl SessionWatch {
    fn get(&self) -> &rosz_access::SessionWatch {
        self.inner.as_ref().expect("只在析构时取走")
    }
}

impl Drop for SessionWatch {
    fn drop(&mut self) {
        // 退订会等网络, 放到运行时的阻塞线程里做, 不占 GIL
        let inner = self.inner.take();
        RUNTIME.spawn_blocking(move || drop(inner));
    }
}

#[pymethods]
impl SessionWatch {
    /// 会话是否下线过
    #[getter]
    fn is_gone(&self) -> bool {
        self.get().is_gone()
    }

    /// 等到会话下线; `timeout_sec` 为 None 时一直等. 超时为 False. 可以有几个线程同时等.
    #[pyo3(signature = (timeout_sec=None))]
    fn wait(&self, py: Python<'_>, timeout_sec: Option<f64>) -> PyResult<bool> {
        let gone = self.get().gone();
        let Some(timeout) = timeout_sec.map(duration) else {
            return block_on_interruptible(py, gone).map(|()| true);
        };
        block_on_interruptible(py, async move { tokio::time::timeout(timeout, gone).await.is_ok() })
    }
}

/// action 的 `handle.caller()`.
pub(crate) fn of_goal(py: Python<'_>, handle: &rosz_access::ServerGoalHandle) -> PyResult<Option<Caller>> {
    Ok(detach(py, || RUNTIME.block_on(handle.caller()))?.map(Caller::from))
}

pub(crate) fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    m.add_class::<Caller>()?;
    m.add_class::<SessionWatch>()?;
    Ok(())
}
