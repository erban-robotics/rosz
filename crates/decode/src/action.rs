//! `.action` 文本解析: 按两个 `---` 行拆成 goal, result, feedback 三段, 各按 `.msg` 规则解析; 再按 rosidl (jazzy)
//! 合成线上用的类型. 两个派生服务与 `.srv` 用同一套合成 (见 [`crate::srv`]).
//!
//! `包/action/A` 得:
//! - `包/action/A_Goal`, `A_Result`, `A_Feedback`: 三段各自的字段
//! - 服务 `包/action/A_SendGoal`: 请求 `goal_id`, `goal`; 应答 `accepted`, `stamp`
//! - 服务 `包/action/A_GetResult`: 请求 `goal_id`; 应答 `status`, `result`
//! - 话题 `包/action/A_FeedbackMessage`: `goal_id`, `feedback`
//! - `包/action/A`: 顶层, 只用于算 action 的 hash, 线上不出现
//!
//! 取消服务 (`action_msgs/srv/CancelGoal`) 与状态话题 (`action_msgs/msg/GoalStatusArray`) 各 action 共用, 不在这里.

use crate::msg::{self, Array, BaseType, MessageDef, ParseError, Primitive};
use crate::srv::{service, synthesized};

const UUID: &str = "unique_identifier_msgs/msg/UUID";
const TIME: &str = "builtin_interfaces/msg/Time";

/// 解析一条 `.action`. `name` 为 `包/action/类型`. 返回上述全部定义 (各服务含 `_Request`, `_Response`, `_Event`).
pub fn parse(name: &str, text: &str) -> Result<Vec<MessageDef>, ParseError> {
    let error = |reason: &str| ParseError { type_name: name.into(), line: 0, reason: reason.into() };
    if name.split('/').nth(1) != Some("action") || msg::normalize_type_name(name, None).is_none() {
        return Err(error("类型名应为 包/action/类型"));
    }
    let lines: Vec<&str> = text.lines().collect();
    let separators: Vec<usize> = (0..lines.len()).filter(|&i| lines[i].trim() == "---").collect();
    let &[first, second] = separators.as_slice() else { return Err(error("应有两个 `---` 分隔行")) };
    let section = |suffix: &str, start: usize, end: usize| {
        msg::parse(&format!("{name}_{suffix}"), &lines[start..end].join("\n"))
            .map_err(|e| ParseError { line: e.line + start, ..e })
    };
    let goal = section("Goal", 0, first)?;
    let result = section("Result", first + 1, second)?;
    let feedback = section("Feedback", second + 1, lines.len())?;

    let message = |name: &str| BaseType::Message(name.into());
    let (send_goal, get_result) = (format!("{name}_SendGoal"), format!("{name}_GetResult"));
    let accepted = BaseType::Primitive(Primitive::Bool);
    let status = BaseType::Primitive(Primitive::I8);
    let mut defs = Vec::new();
    defs.extend(service(
        &send_goal,
        synthesized(
            &format!("{send_goal}_Request"),
            [("goal_id", message(UUID), Array::Single), ("goal", message(&goal.name), Array::Single)],
        ),
        synthesized(
            &format!("{send_goal}_Response"),
            [("accepted", accepted, Array::Single), ("stamp", message(TIME), Array::Single)],
        ),
    ));
    defs.extend(service(
        &get_result,
        synthesized(&format!("{get_result}_Request"), [("goal_id", message(UUID), Array::Single)]),
        synthesized(
            &format!("{get_result}_Response"),
            [("status", status, Array::Single), ("result", message(&result.name), Array::Single)],
        ),
    ));
    let feedback_message = synthesized(
        &format!("{name}_FeedbackMessage"),
        [("goal_id", message(UUID), Array::Single), ("feedback", message(&feedback.name), Array::Single)],
    );
    let top = synthesized(
        name,
        [
            ("goal", message(&goal.name), Array::Single),
            ("result", message(&result.name), Array::Single),
            ("feedback", message(&feedback.name), Array::Single),
            ("send_goal_service", message(&send_goal), Array::Single),
            ("get_result_service", message(&get_result), Array::Single),
            ("feedback_message", message(&feedback_message.name), Array::Single),
        ],
    );
    defs.extend([goal, result, feedback, feedback_message, top]);
    Ok(defs)
}
