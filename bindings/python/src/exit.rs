//! 进程退出: 让解释器收尾 (finalization) 开始后没有线程带着 Rust 栈帧去拿 GIL.
//!
//! Python 3.14 之前, 解释器收尾后线程一拿 GIL 就被 `pthread_exit` 强制展开. 展开经过 Rust 栈帧是未定义行为:
//! 本机编的 wheel 里 pyo3 能把线程挂起挡住, zig 编的发版 wheel 静态链了自己的 unwinder, 与 glibc 用的 libgcc 不配, 直接段错误.
//! 所以释放 GIL 一律经 [`detach`]: 模块导入时登记的 atexit ([`shut_down`]) 先让在等的都带着 `SystemExit` 回到 Python,
//! 之后再想释放 GIL 的也抛 `SystemExit`; 时限内回不来的, 完事后就地挂起, 不再回 Python.
//! Python 回调不在 Rust 栈帧之上跑, 见 [`crate::callback`].
//!
//! 阻塞等 future 的一律经 [`block_on`], 可 Ctrl-C. 直接用 [`detach`] 的只有不可打断的: 同步调用 (发布, 登记钩子),
//! 撤销端点与停采集 (东西已取出, 打断就做不完), 以及自己查信号或退出的等待 (回调线程取待办, 订阅流 `recv`).

use std::future::Future;
use std::sync::{Condvar, LazyLock, Mutex, MutexGuard, PoisonError};
use std::thread;
use std::time::Duration;

use pyo3::exceptions::{PyRuntimeError, PySystemExit};
use pyo3::prelude::*;
use rosz_access::Error;
use tokio::sync::watch;

use crate::{RUNTIME, to_py_err};

/// 阻塞等待时每隔这么久回到 Python 检查一次 Ctrl-C 与进程退出
pub(crate) const SIGNAL_POLL: Duration = Duration::from_millis(100);
/// 退出时最多等阻塞调用返回这么久: 经 [`block_on`] 的至多 [`SIGNAL_POLL`] 就返回, 打断不了的是撤销端点, 停采集之类
const RETURN_TIMEOUT: Duration = Duration::from_secs(2);
/// 退出时关共享会话的时限
const CLOSE_TIMEOUT: Duration = Duration::from_secs(2);

struct State {
    /// 已释放 GIL 还没做完的线程数
    detached: usize,
    /// 做完了, 正在重新拿 GIL 的线程数
    returning: usize,
    /// 正在退出: 不再释放 GIL
    exiting: bool,
    /// 不再等了: 做完的就地挂起
    closed: bool,
}

static STATE: Mutex<State> = Mutex::new(State { detached: 0, returning: 0, exiting: false, closed: false });
static RETURNED: Condvar = Condvar::new();
static EXITING: LazyLock<watch::Sender<bool>> = LazyLock::new(|| watch::Sender::new(false));

fn state() -> MutexGuard<'static, State> {
    STATE.lock().unwrap_or_else(PoisonError::into_inner)
}

/// 进程是否已开始退出.
pub(crate) fn is_exiting() -> bool {
    state().exiting
}

/// 异步里等到进程开始退出.
pub(crate) async fn exiting() {
    let _ = EXITING.subscribe().wait_for(|exiting| *exiting).await;
}

/// 释放 GIL 跑 `f`, 代替 [`Python::detach`]. 进程正在退出时不跑, 抛 `SystemExit` (线程里未捕获时静默结束线程).
pub(crate) fn detach<T: Send>(py: Python<'_>, f: impl FnOnce() -> T + Send) -> PyResult<T> {
    {
        let mut state = state();
        if state.exiting {
            return Err(PySystemExit::new_err("进程正在退出, rosz 已关闭"));
        }
        state.detached += 1;
    }
    // 用 drop 记账, `f` panic 时也成立: 内层在拿 GIL 之前, 外层在拿到之后
    let _attached = Attached;
    Ok(py.detach(|| {
        let _done = Done;
        f()
    }))
}

struct Done;
impl Drop for Done {
    fn drop(&mut self) {
        let mut state = state();
        if state.closed {
            drop(state);
            loop {
                thread::park();
            }
        }
        state.detached -= 1;
        state.returning += 1;
    }
}

struct Attached;
impl Drop for Attached {
    fn drop(&mut self) {
        state().returning -= 1;
        RETURNED.notify_all();
    }
}

/// 阻塞调用的唯一入口: 在运行时里跑 `future`, 期间释放 GIL, 每 [`SIGNAL_POLL`] 查一次 Ctrl-C 与进程退出, 有则取消 future
/// 并抛 `KeyboardInterrupt` / `SystemExit`; future 的错误按 [`to_py_err`] 映射.
///
/// 错误不是 [`Error`] 的 (如采集的 `CollectError`), 或要区分打断与失败的, 让 future 返回 `Ok(原结果)`, 自己再映射.
pub(crate) fn block_on<T, F>(py: Python<'_>, future: F) -> PyResult<T>
where
    F: Future<Output = Result<T, Error>> + Send + 'static,
    T: Send + 'static,
{
    let mut handle = RUNTIME.spawn(future);
    loop {
        let poll = || RUNTIME.block_on(async { tokio::time::timeout(SIGNAL_POLL, &mut handle).await });
        let interrupted = match detach(py, poll) {
            Ok(Ok(joined)) => {
                let output = joined.map_err(|e| PyRuntimeError::new_err(e.to_string()))?;
                return output.map_err(|e| to_py_err(py, e));
            }
            Ok(Err(_)) => py.check_signals(),
            Err(e) => Err(e),
        };
        if let Err(e) = interrupted {
            handle.abort();
            return Err(e);
        }
    }
}

/// atexit: 让阻塞调用返回, 再关共享会话.
#[pyfunction]
fn shut_down(py: Python<'_>) {
    state().exiting = true;
    EXITING.send_replace(true);
    py.detach(|| {
        let wait = RETURNED.wait_timeout_while(state(), RETURN_TIMEOUT, |s| s.detached + s.returning > 0);
        let mut state = wait.unwrap_or_else(PoisonError::into_inner).0;
        state.closed = true;
        // 已过挂起判断的只差拿 GIL, 等它们拿到
        drop(RETURNED.wait_while(state, |s| s.returning > 0));
        if let Some(session) = crate::take_shared() {
            let _ = RUNTIME.block_on(async { tokio::time::timeout(CLOSE_TIMEOUT, session.close()).await });
        }
    });
}

pub(crate) fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    let shut_down = wrap_pyfunction!(shut_down, m)?;
    m.py().import("atexit")?.call_method1("register", (shut_down,))?;
    Ok(())
}
