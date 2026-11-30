//! `rosz send-goal`: 发 goal, 逐行打印 feedback, 等到结束. 信号与超时都先取消, 再限时等终态.
//!
//! - 发 goal 之前就接管信号, 之后的信号都不会未经取消就结束进程. 发 goal 之后到走完取消之前不能提前返回
//! - 写 stderr 可能阻塞或失败 (如终端已断开), 所以先取消再写, 写失败不算错
//! - 第二次信号由单独的任务处理: 主流程卡在写 stdout (如读的一端不读了) 时也退得出

use std::future::poll_fn;
use std::io::Write;
use std::process::ExitCode;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::task::Poll;
use std::time::Duration;

use rosz_access::{CallError, Error, GoalCallbacks, GoalHandle, GoalStatus, Session, Value};
use serde_json::{Value as Json, json};
use tokio::signal::unix::{Signal, SignalKind, signal};
use tokio::sync::oneshot;
use tokio::time::Instant;

use crate::request::{Target, to_message};
use crate::{Failure, print_line};

/// 从开始取消到等到终态最多这么久. 要在 `docker stop` 的 10 s 宽限之内把没有确认的提示写出来
const STOP_TIMEOUT: Duration = Duration::from_secs(8);
/// goal 结束后最多再等这么久打印已收到的 feedback
const FEEDBACK_TIMEOUT: Duration = Duration::from_secs(2);
/// 第一次信号后这么久以内再到的算重复: 终端把信号发给整个进程组, 包装程序 (如 uv run) 可能又转发一次
const REPEAT_WINDOW: Duration = Duration::from_millis(300);
const UNCONFIRMED: &str = "取消没有确认, goal 可能仍在执行";

pub async fn run(session: &Session, target: &Target, json: &Json, timeout: Duration) -> Result<ExitCode, Failure> {
    let action_type = target.resolve_type("action", &session.actions())?;
    let client = session.create_action_client(&action_type, &target.name).await?;
    let goal = to_message(&session.registry(), &format!("{}_Goal", client.action_type()), json)?;

    // 结果之后不再打印 feedback. 在 stdout 的锁里查, 所以不会插到结果后面
    let is_finished = Arc::new(AtomicBool::new(false));
    let feedback = {
        let is_finished = is_finished.clone();
        move |feedback: Value| {
            let _stdout = std::io::stdout().lock();
            if !is_finished.load(Ordering::Acquire) {
                print_line(&json!({ "feedback": feedback.to_json() }));
            }
        }
    };
    let (done, feedback_printed) = oneshot::channel::<()>();
    let on_done = Box::new(move |_handle| {
        let _ = done.send(());
    });
    let callbacks = GoalCallbacks { feedback: Some(Arc::new(feedback)), done: Some(on_done) };

    let signals = Signals::new().map_err(|e| Failure::new("signal", format!("不能接管信号, 没有发 goal: {e}")))?;
    let handle = client.start_goal(goal, callbacks)?;
    let (interrupt, interrupted) = oneshot::channel();
    tokio::spawn(watch_signals(signals, interrupt, handle.clone()));
    note(&format!("goal 已发出 ({action_type}), Ctrl-C 取消"));

    let stopped = tokio::select! {
        biased;
        Ok(name) = interrupted => Some(("interrupted", format!("收到 {name}"))),
        _ = handle.result(None) => None,
        () = tokio::time::sleep(timeout) => Some(("timeout", format!("{} s 内没有结束", timeout.as_secs_f64()))),
    };
    if let Some((_, reason)) = &stopped {
        stop(&handle, reason).await;
    } else if !is_settled(&handle).await {
        stop(&handle, "没有得到终态").await;
    }
    if !is_settled(&handle).await {
        note(UNCONFIRMED);
    }

    let outcome = handle.result(Some(Duration::ZERO)).await;
    if outcome.is_ok() {
        let _ = tokio::time::timeout(FEEDBACK_TIMEOUT, feedback_printed).await;
    }
    is_finished.store(true, Ordering::Release);
    match (outcome, stopped) {
        (Ok((status, result)), stopped) => {
            print_line(&json!({ "status": status_name(status), "result": result.to_json() }));
            let is_success = status == GoalStatus::Succeeded && stopped.is_none();
            Ok(if is_success { ExitCode::SUCCESS } else { ExitCode::FAILURE })
        }
        (Err(Error::Call(CallError::Timeout { .. })), Some((kind, reason))) => {
            Err(Failure::new(kind, format!("{reason}, 取消后也没有等到 goal 的终态")))
        }
        (Err(error), _) => Err(error.into()),
    }
}

/// 取消 goal, 再等它结束, 总共最多 [`STOP_TIMEOUT`]. 没能取消就不等了.
async fn stop(handle: &GoalHandle, reason: &str) {
    let goal = handle.clone();
    let canceling = tokio::spawn(async move { goal.cancel_until_settled().await });
    let stopped = tokio::time::timeout(STOP_TIMEOUT, async {
        note(&format!("{reason}, 正在取消, 最多等 {} s", STOP_TIMEOUT.as_secs()));
        match canceling.await {
            Ok(Ok(conclusion)) => {
                note(&format!("取消的结论: {conclusion}"));
                let _ = handle.result(None).await;
            }
            Ok(Err(problem)) => note(&format!("没能取消: {problem}")),
            Err(error) => note(&format!("没能取消: {error}")),
        }
    });
    if stopped.await.is_err() {
        note(&format!("{} s 内没有等到 goal 结束", STOP_TIMEOUT.as_secs()));
    }
}

/// goal 不在执行: 到了终态, 或被拒绝.
async fn is_settled(handle: &GoalHandle) -> bool {
    handle.status().is_terminal()
        || matches!(handle.result(Some(Duration::ZERO)).await, Err(Error::Call(CallError::GoalRejected(_))))
}

/// 第一次信号交给主流程去取消, 第二次立即退出.
async fn watch_signals(mut signals: Signals, interrupt: oneshot::Sender<&'static str>, handle: GoalHandle) {
    let name = signals.recv().await;
    let interrupted_at = Instant::now();
    let _ = interrupt.send(name);
    loop {
        signals.recv().await;
        if interrupted_at.elapsed() >= REPEAT_WINDOW {
            break;
        }
    }
    if !is_settled(&handle).await {
        note(UNCONFIRMED);
    }
    std::process::exit(1);
}

struct Signals([(&'static str, Signal); 3]);

impl Signals {
    fn new() -> std::io::Result<Signals> {
        Ok(Signals([
            ("SIGINT", signal(SignalKind::interrupt())?),
            ("SIGTERM", signal(SignalKind::terminate())?),
            ("SIGHUP", signal(SignalKind::hangup())?),
        ]))
    }

    /// 等到任一信号, 给出它的名字.
    async fn recv(&mut self) -> &'static str {
        poll_fn(|context| {
            let mut received = self.0.iter_mut().filter_map(|(name, signal)| match signal.poll_recv(context) {
                Poll::Ready(Some(())) => Some(*name),
                _ => None,
            });
            received.next().map_or(Poll::Pending, Poll::Ready)
        })
        .await
    }
}

/// 提示写 stderr, 写不了就算了 (如终端已断开).
fn note(text: &str) {
    let _ = writeln!(std::io::stderr(), "{text}");
}

fn status_name(status: GoalStatus) -> &'static str {
    match status {
        GoalStatus::Unknown => "UNKNOWN",
        GoalStatus::Accepted => "ACCEPTED",
        GoalStatus::Executing => "EXECUTING",
        GoalStatus::Canceling => "CANCELING",
        GoalStatus::Succeeded => "SUCCEEDED",
        GoalStatus::Canceled => "CANCELED",
        GoalStatus::Aborted => "ABORTED",
    }
}
