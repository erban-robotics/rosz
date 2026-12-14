//! 回调线程: Rust 线程把 "调一次 Python 函数" 交给 Python 线程 (`callback.py`) 执行, 自己等结果, 全程不碰 GIL.
//!
//! 用户回调由 Python 代码调用, 其下没有 Rust 栈帧: 进程退出时还在跑的回调被解释器结束, 不会展开到 Rust 里 (见 [`crate::exit`]).

use std::cell::Cell;
use std::ffi::CStr;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Mutex, OnceLock, PoisonError, mpsc};

use pyo3::ffi::c_str;
use pyo3::prelude::*;
use pyo3::sync::PyOnceLock;
use pyo3::types::PyTuple;
use tokio::sync::Mutex as AsyncMutex;
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};

use crate::RUNTIME;
use crate::exit::{detach, exiting};

const SOURCE: &CStr = c_str!(include_str!("callback.py"));
static MODULE: PyOnceLock<Py<PyModule>> = PyOnceLock::new();

thread_local! {
    /// 当前线程属于哪个 [`CallbackThreads`] (其 id); 0 为都不是
    static CURRENT: Cell<usize> = const { Cell::new(0) };
}

fn module(py: Python<'_>) -> PyResult<&Bound<'_, PyModule>> {
    let load =
        || PyModule::from_code(py, SOURCE, c_str!("rosz/callback.py"), c_str!("rosz._callback")).map(Bound::unbind);
    MODULE.get_or_try_init(py, load).map(|module| module.bind(py))
}

/// `callback.py` 里的函数.
pub(crate) fn function(py: Python<'_>, name: &str) -> PyResult<Py<PyAny>> {
    Ok(module(py)?.getattr(name)?.unbind())
}

/// 记日志的回调线程, 各端点共用, 不受它们自己的回调卡住影响
static LOG_THREAD: OnceLock<CallbackThreads> = OnceLock::new();

/// 起记日志的线程, 并把 rosz 的诊断告警记到 logger "rosz"; 已起过则不做. 建会话前调: 告警与失败都来自会话.
pub(crate) fn start_log_thread(py: Python<'_>) -> PyResult<()> {
    if LOG_THREAD.get().is_none() {
        let _ = LOG_THREAD.set(CallbackThreads::start(py, "rosz-log", 1)?);
        rosz_access::set_warning_hook(|text| {
            let text = text.to_owned();
            log(move |py| Ok((function(py, "log_warning")?, (text,).into_pyobject(py)?.unbind())));
        });
    }
    Ok(())
}

/// 在记日志的线程上调 `prepare` 给出的函数, 等它返回. 调用方不得持 GIL.
pub(crate) fn log(prepare: impl FnOnce(Python<'_>) -> PyResult<Invocation> + Send + 'static) {
    LOG_THREAD.get().and_then(|thread| thread.call(prepare, |_| ()));
}

/// 要调的函数与位置参数.
pub(crate) type Invocation = (Py<PyAny>, Py<PyTuple>);

type Prepare = Box<dyn FnOnce(Python<'_>) -> PyResult<Invocation> + Send>;
type Finish = Box<dyn for<'py> FnOnce(PyResult<Bound<'py, PyAny>>) + Send>;

/// 一组回调线程. 克隆共享; 全部 drop 后线程做完手上的调用即退出.
#[derive(Clone)]
pub(crate) struct CallbackThreads {
    id: usize,
    calls: UnboundedSender<Call>,
}

impl CallbackThreads {
    pub fn start(py: Python<'_>, name: &str, count: usize) -> PyResult<Self> {
        static NEXT_ID: AtomicUsize = AtomicUsize::new(1);
        let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
        let (calls, pending) = unbounded_channel();
        let pending = Calls { id, pending: AsyncMutex::new(pending) };
        module(py)?.call_method1("start", (name, count.max(1), pending))?;
        Ok(CallbackThreads { id, calls })
    }

    /// 在回调线程里: `prepare` 给出函数与参数, 由 Python 代码调用, `finish` 处理返回值或异常 (含 `prepare` 的).
    /// 阻塞到 `finish` 做完并给出其结果; 进程退出中为 None. 调用方不得持 GIL.
    pub fn call<T: Send + 'static>(
        &self,
        prepare: impl FnOnce(Python<'_>) -> PyResult<Invocation> + Send + 'static,
        finish: impl for<'py> FnOnce(PyResult<Bound<'py, PyAny>>) -> T + Send + 'static,
    ) -> Option<T> {
        let (done, outcome) = mpsc::channel();
        let finish: Finish = Box::new(move |result| {
            let _ = done.send(finish(result));
        });
        let call = Call { prepare: Mutex::new(Some(Box::new(prepare))), finish: Mutex::new(Some(finish)) };
        self.calls.send(call).ok()?;
        outcome.recv().ok()
    }

    /// 当前线程是不是其中之一 (即正在它的回调里).
    pub fn is_current(&self) -> bool {
        CURRENT.get() == self.id
    }
}

/// 交给 `callback.py` 的待办: 迭代即取下一个调用, 没有使用方或进程退出时结束.
#[pyclass(module = "rosz", frozen)]
struct Calls {
    id: usize,
    pending: AsyncMutex<UnboundedReceiver<Call>>,
}

#[pymethods]
impl Calls {
    fn __iter__(slf: PyRef<'_, Self>) -> PyRef<'_, Self> {
        slf
    }

    fn __next__(&self, py: Python<'_>) -> PyResult<Option<Call>> {
        CURRENT.set(self.id);
        let next = async {
            tokio::select! {
                biased;
                () = exiting() => None,
                call = async { self.pending.lock().await.recv().await } => call,
            }
        };
        // 不经 block_on: 只在回调线程里跑, 收不到 Ctrl-C; 进程退出由 `exiting()` 结束
        detach(py, || RUNTIME.block_on(next))
    }
}

/// 一次调用. 各方法至多调一次.
#[pyclass(module = "rosz", frozen)]
struct Call {
    prepare: Mutex<Option<Prepare>>,
    finish: Mutex<Option<Finish>>,
}

impl Call {
    fn complete(&self, result: PyResult<Bound<'_, PyAny>>) {
        let finish = self.finish.lock().unwrap_or_else(PoisonError::into_inner).take();
        if let Some(finish) = finish {
            finish(result);
        }
    }
}

#[pymethods]
impl Call {
    fn prepare(&self, py: Python<'_>) -> PyResult<Option<Invocation>> {
        let prepare = self.prepare.lock().unwrap_or_else(PoisonError::into_inner).take();
        prepare.map(|prepare| prepare(py)).transpose()
    }

    fn finish(&self, result: Bound<'_, PyAny>) {
        self.complete(Ok(result));
    }

    fn fail(&self, error: Bound<'_, PyAny>) {
        self.complete(Err(PyErr::from_value(error)));
    }
}
