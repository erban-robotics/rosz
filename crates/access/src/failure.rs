//! 服务端失败的统一处理: 每次失败都上报, 再由钩子决定失败应答, 没有钩子时回零值应答.

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::Arc;

use rosz_decode::{Registry, Value};

/// handler 与钩子返回的错误: 任意错误类型. 成为 [`Failure::error`] 后可向下转型取回.
pub type BoxError = Box<dyn std::error::Error + Send + Sync>;

/// 服务端的一次失败.
#[derive(Debug)]
pub struct Failure {
    /// 带首 `/` 的服务名或 action 名
    pub name: String,
    pub kind: FailureKind,
    pub error: Arc<dyn std::error::Error + Send + Sync>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FailureKind {
    /// 请求 payload 不合定义 (error 为 [`crate::DecodeError`]), 或缺 attachment 而无法应答
    BadRequest,
    /// handler 返回错误 (error 即该错误) 或 panic
    Handler,
    /// handler 返回值不合应答 (action 为结果) 的定义 (error 为 [`crate::EncodeError`])
    BadResponse,
    /// action 的 accept 出错, panic 或超时, 已按拒绝应答
    Accept,
    /// action 的 [`crate::ServerGoalHandle::on_cancel`] 登记的函数出错或 panic, 取消照常
    OnCancel,
    /// [`FailureOptions::on_failure`] 自己出错或返回值不合应答定义, 已改回零值应答
    Hook,
    /// 应答 (含 action 的状态) 发不出去, 或服务端已撤销而丢弃
    Reply,
}

/// 失败钩子: `(失败, 零值应答) -> 失败应答`.
pub type FailureHook = dyn Fn(&Failure, Value<'static>) -> Result<Value<'static>, BoxError> + Send + Sync;

/// 失败上报.
pub type FailureReporter = dyn Fn(&Failure) + Send + Sync;

/// 服务端失败时怎么办. 两个回调都不在 zenoh 线程里调, panic 不影响服务端.
#[derive(Clone, Default)]
pub struct FailureOptions {
    /// 决定失败应答的内容 (请求解不了, handler 出错, 返回值不合定义时), action 为 handler 出错与返回值不合定义时的结果; None 为零值应答
    pub on_failure: Option<Arc<FailureHook>>,
    /// 每次失败都先调, 包括无法应答的; None 为 `tracing::warn!`
    pub report: Option<Arc<FailureReporter>>,
}

impl FailureOptions {
    pub(crate) fn report(&self, failure: &Failure) {
        match &self.report {
            Some(report) => {
                let _ = catch_unwind(AssertUnwindSafe(|| report(failure)));
            }
            None => tracing::warn!(name = %failure.name, kind = ?failure.kind, "{}", failure.error),
        }
    }

    /// 上报失败并给出失败应答, 保证合 `response_type` 的定义.
    pub(crate) fn response(&self, failure: &Failure, registry: &Registry, response_type: &str) -> Value<'static> {
        self.report(failure);
        let zero = || registry.zero_value(response_type).unwrap_or(Value::Message(Vec::new()));
        let Some(hook) = &self.on_failure else { return zero() };
        let outcome = catch_unwind(AssertUnwindSafe(|| hook(failure, zero())))
            .unwrap_or_else(|panic| Err(panic_error(panic.as_ref())))
            .and_then(|response| {
                registry.encode(response_type, &response)?;
                Ok(response)
            });
        outcome.unwrap_or_else(|error| {
            self.report(&Failure { name: failure.name.clone(), kind: FailureKind::Hook, error: error.into() });
            zero()
        })
    }
}

/// `catch_unwind` 得到的 panic 转错误.
pub(crate) fn panic_error(panic: &(dyn std::any::Any + Send)) -> BoxError {
    let text = panic.downcast_ref::<&str>().map(|s| s.to_string()).or_else(|| panic.downcast_ref::<String>().cloned());
    format!("panic: {}", text.unwrap_or_default()).into()
}
