//! server 端 goal 的记录与规则 (同 rcl_action), 不碰 I/O, 时刻由调用方给. 由控制线程独占, 各请求与 handler 的结束
//! 按控制线程处理的先后生效:
//!
//! - 取消与 handler 结束: 先处理取消则进 CANCELING, 之后仍以 handler 的返回为终态 (可以是 SUCCEEDED);
//!   先处理结束则取消得到 [`CancelCode::GoalTerminated`]
//! - 过期与 GetResult: 查结果时先按当前时刻清过期的, 所以要么得到完整的结果, 要么是没有这个 goal

use std::time::{Duration, Instant};

use super::{CancelCode, GoalId, GoalInfo, GoalStatus};

/// 放不进 [`Instant`] 的时长按这么久算
const FOREVER: Duration = Duration::from_secs(100 * 365 * 24 * 3600);

/// GetResult 应答里 status 的位置: 首字段, 紧跟 4 字节封装头
const STATUS_OFFSET: usize = 4;

/// `now` 之后 `timeout` 的时刻.
pub(super) fn after(now: Instant, timeout: Duration) -> Instant {
    now.checked_add(timeout).unwrap_or(now + FOREVER)
}

/// 还记得的全部 goal, 按接受的先后. `W` 为等结果的一方.
pub(super) struct Goals<W> {
    result_timeout: Duration,
    goals: Vec<Goal<W>>,
}

struct Goal<W> {
    info: GoalInfo,
    state: State<W>,
}

enum State<W> {
    Active { status: GoalStatus, waiters: Vec<W> },
    Ended { status: GoalStatus, response: Vec<u8>, expires: Instant },
}

impl<W> Goal<W> {
    fn status(&self) -> GoalStatus {
        match self.state {
            State::Active { status, .. } | State::Ended { status, .. } => status,
        }
    }
}

/// 查结果的答复.
pub(super) enum Lookup<'a, W> {
    /// 还没结束, 已记下等结果的一方
    Waiting,
    Ended(W, &'a [u8]),
    Unknown(W),
}

impl<W> Goals<W> {
    pub fn new(result_timeout: Duration) -> Self {
        Goals { result_timeout, goals: Vec::new() }
    }

    /// 有没有还没结束的.
    pub fn has_active(&self) -> bool {
        self.goals.iter().any(|goal| !goal.status().is_terminal())
    }

    pub fn contains(&self, id: GoalId) -> bool {
        self.goals.iter().any(|goal| goal.info.id == id)
    }

    /// 记下新接受的 goal (ACCEPTED). id 不得与记着的重复.
    pub fn accept(&mut self, info: GoalInfo) {
        let state = State::Active { status: GoalStatus::Accepted, waiters: Vec::new() };
        self.goals.push(Goal { info, state });
    }

    /// ACCEPTED -> EXECUTING.
    pub fn execute(&mut self, id: GoalId) {
        for goal in self.goals.iter_mut().filter(|goal| goal.info.id == id) {
            if let State::Active { status: status @ GoalStatus::Accepted, .. } = &mut goal.state {
                *status = GoalStatus::Executing;
            }
        }
    }

    /// 按取消请求选出 goal 并转 CANCELING, 给出返回码与选中的. 只选 ACCEPTED 与 EXECUTING 的. id 与时刻都为 0 即全部;
    /// 只给 id 即该 goal, 选不上时返回码说明原因 (已在 CANCELING 的也是 GoalTerminated, 同 rcl);
    /// 给了时刻即该时刻及以前接受的, 另加该 id 的.
    pub fn cancel(&mut self, request: GoalInfo) -> (CancelCode, Vec<GoalInfo>) {
        let by_id = request.id != GoalId::default();
        let only_id = by_id && request.stamp_ns == 0;
        let until_ns = if request == GoalInfo::default() { i64::MAX } else { request.stamp_ns };
        let known = self.contains(request.id);
        let mut selected = Vec::new();
        for goal in &mut self.goals {
            let State::Active { status, .. } = &mut goal.state else { continue };
            let is_cancelable = matches!(status, GoalStatus::Accepted | GoalStatus::Executing);
            let is_target = by_id && goal.info.id == request.id || !only_id && goal.info.stamp_ns <= until_ns;
            if is_cancelable && is_target {
                *status = GoalStatus::Canceling;
                selected.push(goal.info);
            }
        }
        let code = match (only_id && selected.is_empty(), known) {
            (false, _) => CancelCode::None,
            (true, true) => CancelCode::GoalTerminated,
            (true, false) => CancelCode::UnknownGoalId,
        };
        (code, selected)
    }

    /// 以 `outcome` 结束 goal, 给出实际的终态, GetResult 应答与等着的各方. 没有取消请求的 CANCELED 不合状态机, 改为 ABORTED.
    /// `response` 为编码好的应答, 其中的 status 在这里填. 没有这个在执行的 goal 为 None.
    pub fn finish(
        &mut self,
        id: GoalId,
        outcome: GoalStatus,
        mut response: Vec<u8>,
        now: Instant,
    ) -> Option<(GoalStatus, &[u8], Vec<W>)> {
        let goal = self.goals.iter_mut().find(|goal| goal.info.id == id)?;
        let State::Active { status: before, waiters } = &mut goal.state else { return None };
        let status = match (outcome, *before) {
            (GoalStatus::Canceled, GoalStatus::Accepted | GoalStatus::Executing) => GoalStatus::Aborted,
            _ => outcome,
        };
        let waiters = std::mem::take(waiters);
        if let Some(byte) = response.get_mut(STATUS_OFFSET) {
            *byte = status as u8;
        }
        goal.state = State::Ended { status, response, expires: after(now, self.result_timeout) };
        let State::Ended { response, .. } = &goal.state else { return None };
        Some((status, response, waiters))
    }

    /// 查结果; 还没结束时记下 `waiter`.
    pub fn result(&mut self, id: GoalId, waiter: W, now: Instant) -> Lookup<'_, W> {
        self.expire(now);
        match self.goals.iter_mut().find(|goal| goal.info.id == id).map(|goal| &mut goal.state) {
            None => Lookup::Unknown(waiter),
            Some(State::Ended { response, .. }) => Lookup::Ended(waiter, response),
            Some(State::Active { waiters, .. }) => {
                waiters.push(waiter);
                Lookup::Waiting
            }
        }
    }

    /// 忘掉结束满 `result_timeout` 的.
    pub fn expire(&mut self, now: Instant) {
        self.goals.retain(|goal| !matches!(goal.state, State::Ended { expires, .. } if expires <= now));
    }

    /// 下一次有 goal 过期的时刻.
    pub fn next_expiry(&self) -> Option<Instant> {
        let expiry = |goal: &Goal<W>| match goal.state {
            State::Ended { expires, .. } => Some(expires),
            State::Active { .. } => None,
        };
        self.goals.iter().filter_map(expiry).min()
    }

    /// 全部 goal 及其状态.
    pub fn statuses(&self) -> impl Iterator<Item = (GoalInfo, GoalStatus)> {
        self.goals.iter().map(|goal| (goal.info, goal.status()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const TIMEOUT: Duration = Duration::from_secs(10);

    fn info(id: u8, stamp_ns: i64) -> GoalInfo {
        GoalInfo { id: [id; 16], stamp_ns }
    }

    /// 2 号在执行 (200 ns 时接受), 1 号已结束 (100 ns 时接受).
    fn goals(now: Instant) -> Goals<&'static str> {
        let mut goals = Goals::new(TIMEOUT);
        for (id, stamp_ns) in [(1, 100), (2, 200)] {
            goals.accept(info(id, stamp_ns));
            goals.execute([id; 16]);
        }
        goals.finish([1; 16], GoalStatus::Succeeded, vec![0; 8], now);
        goals
    }

    /// 参照 rcl_action 的 `rcl_action_process_cancel_request`.
    #[test]
    fn cancel_selects_like_rcl() {
        let cases = [
            ("全部", info(0, 0), CancelCode::None, true),
            ("按 id", info(2, 0), CancelCode::None, true),
            ("按 id, 已结束", info(1, 0), CancelCode::GoalTerminated, false),
            ("按 id, 没有", info(3, 0), CancelCode::UnknownGoalId, false),
            ("接受的那一刻", info(0, 200), CancelCode::None, true),
            ("更早的时刻", info(0, 199), CancelCode::None, false),
            ("更早的时刻加 id", info(2, 1), CancelCode::None, true),
            ("更早的时刻加没有的 id", info(3, 1), CancelCode::None, false),
        ];
        for (case, request, code, is_selected) in cases {
            let selected = if is_selected { vec![info(2, 200)] } else { vec![] };
            assert_eq!(goals(Instant::now()).cancel(request), (code, selected), "{case}");
        }
        let mut goals = goals(Instant::now());
        goals.cancel(info(0, 0));
        assert_eq!(goals.cancel(info(2, 0)), (CancelCode::GoalTerminated, vec![]), "已在 CANCELING");
    }

    #[test]
    fn canceled_needs_a_cancel_request() {
        let now = Instant::now();
        let finish = |is_requested, outcome| {
            let mut goals = goals(now);
            if is_requested {
                goals.cancel(info(2, 0));
            }
            goals.finish([2; 16], outcome, vec![0; 8], now).map(|(status, response, _)| (status, response[4]))
        };
        assert_eq!(finish(false, GoalStatus::Canceled), Some((GoalStatus::Aborted, 6)));
        assert_eq!(finish(true, GoalStatus::Canceled), Some((GoalStatus::Canceled, 5)));
        assert_eq!(finish(true, GoalStatus::Succeeded), Some((GoalStatus::Succeeded, 4)));
    }

    /// 等着的各方在结束时都得到结果; 过期的那一刻起就是没有这个 goal, 不受还没来得及清理影响.
    #[test]
    fn results_are_kept_until_timeout() {
        let now = Instant::now();
        let mut goals = goals(now);
        assert!(matches!(goals.result([2; 16], "a", now), Lookup::Waiting));
        assert!(matches!(goals.result([2; 16], "b", now), Lookup::Waiting));
        let finished = goals.finish([2; 16], GoalStatus::Succeeded, vec![0; 8], now);
        assert_eq!(finished.map(|(.., waiters)| waiters), Some(vec!["a", "b"]));
        let kept = now + TIMEOUT - Duration::from_nanos(1);
        assert!(matches!(goals.result([2; 16], "c", kept), Lookup::Ended("c", [0, 0, 0, 0, 4, 0, 0, 0])));
        assert_eq!(goals.next_expiry(), Some(now + TIMEOUT));
        assert!(matches!(goals.result([2; 16], "d", now + TIMEOUT), Lookup::Unknown("d")));
        assert!(!goals.contains([2; 16]));
    }
}
