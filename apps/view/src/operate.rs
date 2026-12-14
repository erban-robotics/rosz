//! 查看器的写操作: 发布, 调服务, 发与取消 goal, 以及为此要的查询.
//!
//! op 名以 [`Request::parse`] 为准. goal 状态名为 [`GoalStatus::name`] 加上后端合成的 [`REJECTED_STATUS`],
//! 其在页面上的说明在 `apps/view/protocol.json` 的 `goalStatuses`, 单测核对两边一致.
//!
//! 请求都是文本帧, 带本连接内不重复的 `id`, 回应带同一个 `id`. 消息内容 (`json` `feedback` `result`) 一律是 JSON 文本,
//! 不是 JSON 值: 浏览器解析后再写出会丢掉 64 位整数的精度.
//!
//! | 请求 (`op` 与字段) | 成功的回应 |
//! |---|---|
//! | `listTargets` | `reply`: `services` 与 `actions`, 各项为 `{name, types}`, 不含 action 的内部服务 |
//! | `fillMessage` `type` `json` | `reply`: `json` 为补全零值并校验过的内容, 正是会发出去的 (如类型为 `std_srvs/srv/SetBool_Request`) |
//! | `publish` `topic` `type` `json` `stamp` | `reply`: `subscriptions` 为收到的订阅端个数. `stamp` 为 true 时 `header.stamp` 换成发布时刻 |
//! | `call` `name` `type` `json` `timeoutSec` | `reply`: `json` 为应答 |
//! | `sendGoal` `name` `type` `json` | 若干 `goalUpdate` (`status`, 有新的就带 `feedback`), 最后一条 `goalEnd` |
//! | `cancelGoal` (`id` 为那个 goal 的) | 若干 `goalCancel`: `message` 为到此刻的结论, 停没停下只看 `goalEnd` |
//!
//! - 失败为 `failed`: `message`, 以及 `isUnknown` (已经发出, 结果未知, 可能已执行). 为 false 时什么都没发出
//! - `goalEnd`: `status` (终态, `REJECTED` 或 `UNKNOWN`), `result`, 最后一条没发过的 `feedback`, `message`, 以及 `isSettled`
//!   (已确知不在执行; 为 false 时可能仍在执行, 还可以取消)
//! - 每个请求一个任务, 不挡住订阅, 数据帧与取消. 没有应答的请求与没停下的 goal 的个数都有上限. feedback 只留最新一条, 限频发出
//! - 连接断开时撤掉没应答的请求 (已经发出的服务调用照常执行), 并放弃 (在后台取消) 它没停下的 goal. 进程退出前取消全部 goal

use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use rosz_access::{
    ActionClient, CALL_TIMEOUT_MAX, CANCEL_TIMEOUT, CallError, Error, GoalCallbacks, GoalHandle, GoalStatus, Publisher,
    QosProfile, Registry, Session, Value, to_message,
};
use serde_json::{Value as Json, json};
use tokio::sync::{mpsc, watch};
use tokio::task::JoinSet;

/// goal 被拒绝时 `goalEnd` 的状态名, 不在 [`GoalStatus`] 之内
const REJECTED_STATUS: &str = "REJECTED";
/// 一个连接上还没应答的请求数上限 (goal 另计)
const REQUEST_LIMIT: usize = 32;
/// 一个连接上没停下的 goal 数上限
const GOAL_LIMIT: usize = 8;
/// 待发给页面的回应数上限, 满了各任务等着
const REPLY_QUEUE: usize = 32;
/// 留着的发布端数上限, 再多就撤掉最久没用的
const PUBLISHER_LIMIT: usize = 8;
/// 新建发布端后最多等这么久发现订阅端
const SUBSCRIPTION_TIMEOUT: Duration = Duration::from_secs(2);
const SUBSCRIPTION_POLL: Duration = Duration::from_millis(50);
/// 查 goal 状态, 发 feedback 的间隔
const GOAL_UPDATE_INTERVAL: Duration = Duration::from_millis(100);

/// 写操作的请求, 见模块文档的表.
#[derive(Clone, Copy)]
enum Request {
    ListTargets,
    FillMessage,
    Publish,
    Call,
    SendGoal,
    CancelGoal,
}

impl Request {
    fn parse(op: &str) -> Option<Request> {
        match op {
            "listTargets" => Some(Request::ListTargets),
            "fillMessage" => Some(Request::FillMessage),
            "publish" => Some(Request::Publish),
            "call" => Some(Request::Call),
            "sendGoal" => Some(Request::SendGoal),
            "cancelGoal" => Some(Request::CancelGoal),
            _ => None,
        }
    }
}

pub fn is_operation(op: &str) -> bool {
    Request::parse(op).is_some()
}

struct Failure {
    message: String,
    is_unknown: bool,
}

impl Failure {
    fn reply(&self, id: &Json) -> Json {
        json!({"op": "failed", "id": id, "message": self.message, "isUnknown": self.is_unknown})
    }
}

impl From<String> for Failure {
    fn from(message: String) -> Self {
        Failure { message, is_unknown: false }
    }
}

impl From<Error> for Failure {
    fn from(error: Error) -> Self {
        error.to_string().into()
    }
}

/// 一个连接里的一个 goal
type GoalKey = (u64, u32);

enum Goal {
    /// 还没发出, 此时取消就是去掉这一项
    Preparing,
    Sent {
        client: ActionClient,
        handle: GoalHandle,
        is_canceling: bool,
    },
}

#[derive(Default)]
struct Goals {
    /// 各连接没停下的 goal
    entries: HashMap<GoalKey, Goal>,
    last_connection: u64,
    is_closed: bool,
}

/// 各连接共用的部分.
pub struct Operations {
    session: Session,
    /// 最近用的在后. 不能发完就撤: 撤销可能赶在消息之前到 router
    publishers: Mutex<Vec<Arc<Publisher>>>,
    goals: Mutex<Goals>,
    /// 放弃了而取消还没有结论的 goal 数
    canceling: watch::Sender<usize>,
}

impl Operations {
    pub fn new(session: Session) -> Arc<Operations> {
        Arc::new(Operations {
            session,
            publishers: Mutex::default(),
            goals: Mutex::default(),
            canceling: watch::Sender::new(0),
        })
    }

    /// 接一个连接, 回应从接收端取.
    pub fn connect(self: &Arc<Self>) -> (Operator, mpsc::Receiver<Json>) {
        let connection = {
            let mut goals = self.goals();
            goals.last_connection += 1;
            goals.last_connection
        };
        let (replies, receiver) = mpsc::channel(REPLY_QUEUE);
        let operator = Operator {
            shared: self.clone(),
            connection,
            replies,
            requests: JoinSet::new(),
            goal_tasks: JoinSet::new(),
        };
        (operator, receiver)
    }

    /// 不再发 goal, 取消全部没停下的, 最多等 [`CANCEL_TIMEOUT`]. 退出进程前调: 取消只在本进程还在时进行.
    pub async fn shut_down(self: &Arc<Self>) {
        self.goals().is_closed = true;
        self.abandon(|_| true);
        let mut canceling = self.canceling.subscribe();
        let is_pending = *canceling.borrow() > 0;
        if is_pending {
            eprintln!("正在取消没停下的 goal, 最多等 {} s", CANCEL_TIMEOUT.as_secs());
        }
        let settled = canceling.wait_for(|count| *count == 0);
        if tokio::time::timeout(CANCEL_TIMEOUT, settled).await.is_err() {
            eprintln!("取消没有确认, goal 可能仍在执行");
        }
    }

    fn goals(&self) -> MutexGuard<'_, Goals> {
        self.goals.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// 放弃选中的 goal, 在后台取消. 还没发出的不再发.
    fn abandon(self: &Arc<Self>, is_chosen: impl Fn(&GoalKey) -> bool) {
        let chosen: Vec<Goal> =
            self.goals().entries.extract_if(|key, _| is_chosen(key)).map(|(_, goal)| goal).collect();
        for goal in chosen {
            let Goal::Sent { client, handle, .. } = goal else { continue };
            self.canceling.send_modify(|count| *count += 1);
            handle.abandon();
            let shared = self.clone();
            tokio::spawn(async move {
                client.wait_for_cancels(CALL_TIMEOUT_MAX).await;
                shared.canceling.send_modify(|count| *count -= 1);
            });
        }
    }

    /// 发给订阅端, 返回其个数. 没有订阅端就不发.
    async fn publish(&self, request: &Json) -> Result<Json, Failure> {
        let (topic, type_name) = (field(request, "topic")?, field(request, "type")?);
        let mut content = parse(field(request, "json")?)?;
        let registry = self.session.registry();
        // 内容有错时不必建发布端
        registry.encode(type_name, &to_message(&registry, type_name, &content)?).map_err(Error::from)?;

        let publisher = self.publisher(type_name, topic).await?;
        let found = async {
            loop {
                let count = publisher.remote_subscription_count();
                if count > 0 {
                    return count;
                }
                tokio::time::sleep(SUBSCRIPTION_POLL).await;
            }
        };
        let subscriptions = tokio::time::timeout(SUBSCRIPTION_TIMEOUT, found).await.map_err(|_| {
            format!("{} 没有订阅者 (类型为 {}, 定义也一致), 没有发布", publisher.topic(), publisher.type_name())
        })?;
        self.keep(publisher.clone());

        if request["stamp"] == true {
            let header = content.pointer_mut("/header").and_then(Json::as_object_mut);
            let header = header.ok_or_else(|| "要填发布时刻, 但内容里没有 header".to_owned())?;
            let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default();
            header.insert("stamp".into(), json!({"sec": now.as_secs(), "nanosec": now.subsec_nanos()}));
        }
        let message = to_message(&registry, type_name, &content)?;
        // 链路拥塞时会阻塞
        let published = tokio::task::spawn_blocking(move || publisher.publish(&message)).await;
        published.map_err(|e| Failure { message: e.to_string(), is_unknown: true })??;
        Ok(json!({ "subscriptions": subscriptions }))
    }

    async fn publisher(&self, type_name: &str, topic: &str) -> Result<Arc<Publisher>, Error> {
        let created = self.session.create_publisher(type_name, topic, QosProfile::default()).await?;
        let mut publishers = self.publishers.lock().unwrap_or_else(PoisonError::into_inner);
        let known = publishers
            .iter()
            .position(|known| known.topic() == created.topic() && known.type_name() == created.type_name());
        Ok(known.map_or_else(|| Arc::new(created), |index| publishers.remove(index)))
    }

    /// 留着发布端, 超出上限的撤掉.
    fn keep(&self, publisher: Arc<Publisher>) {
        let mut publishers = self.publishers.lock().unwrap_or_else(PoisonError::into_inner);
        publishers.push(publisher);
        if publishers.len() > PUBLISHER_LIMIT {
            publishers.remove(0);
        }
    }

    async fn call(&self, request: &Json) -> Result<Json, Failure> {
        let (name, type_name) = (field(request, "name")?, field(request, "type")?);
        let timeout = request["timeoutSec"].as_f64().and_then(|seconds| Duration::try_from_secs_f64(seconds).ok());
        let timeout = timeout.filter(|timeout| !timeout.is_zero()).ok_or_else(|| "超时应为大于 0 的秒数".to_owned())?;
        let content = parse(field(request, "json")?)?;
        let client = self.session.create_client(type_name, name).await?;
        let message = to_message(&self.session.registry(), &format!("{}_Request", client.srv_type()), &content)?;
        let response = client
            .call(&message, Some(timeout))
            .await
            .map_err(|error| Failure { message: error.to_string(), is_unknown: error.is_outcome_unknown() })?;
        Ok(json!({ "json": text(&response) }))
    }

    /// 发 goal 并跟到它有结论. 没发出为错误.
    async fn run_goal(&self, key: GoalKey, request: &Json, replies: &mpsc::Sender<Json>) -> Result<(), Failure> {
        let (name, type_name) = (field(request, "name")?, field(request, "type")?);
        let content = parse(field(request, "json")?)?;
        let client = self.session.create_action_client(type_name, name).await?;
        let goal = to_message(&self.session.registry(), &format!("{}_Goal", client.action_type()), &content)?;

        let latest = Arc::new(Mutex::new(None));
        let feedback = {
            let latest = latest.clone();
            move |feedback: Value<'static>| *lock(&latest) = Some(feedback)
        };
        let callbacks = GoalCallbacks { feedback: Some(Arc::new(feedback)), done: None };
        let handle = {
            // 查与登记之间不能放开锁: 断开或取消要么赶在发出之前, 要么能取消它
            let mut goals = self.goals();
            let entry = goals.entries.get_mut(&key).ok_or_else(|| "已取消, 没有发出".to_owned())?;
            let handle = client.start_goal(goal, callbacks)?;
            *entry = Goal::Sent { client, handle: handle.clone(), is_canceling: false };
            handle
        };

        let id = key.1;
        let take_feedback = || lock(&latest).take().map(|feedback| text(&feedback));
        let mut shown = None;
        let mut ticker = tokio::time::interval(GOAL_UPDATE_INTERVAL);
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        let mut result = std::pin::pin!(handle.result(None));
        let outcome = loop {
            tokio::select! {
                outcome = &mut result => break outcome,
                _ = ticker.tick() => {}
            }
            let (status, feedback) = (handle.status(), take_feedback());
            if shown != Some(status) || feedback.is_some() {
                shown = Some(status);
                let update = json!({"op": "goalUpdate", "id": id, "status": status.name(), "feedback": feedback});
                let _ = replies.send(update).await;
            }
        };
        handle.wait_for_feedback().await;
        let is_rejected = matches!(outcome, Err(Error::Call(CallError::GoalRejected(_))));
        let (status, is_settled) = (handle.status(), handle.is_settled());
        if is_settled {
            self.goals().entries.remove(&key);
        }
        let (result, message) = match outcome {
            Ok((GoalStatus::Unknown, _)) => (None, Some("server 上已没有这个 goal, 怎么结束的未知".to_owned())),
            Ok((_, result)) => (Some(text(&result)), None),
            Err(error) => (None, Some(error.to_string())),
        };
        let end_status = match is_rejected {
            true => REJECTED_STATUS,
            false => status.name(),
        };
        let end = json!({
            "op": "goalEnd",
            "id": id,
            "status": end_status,
            "result": result,
            "feedback": take_feedback(),
            "message": message,
            "isSettled": is_settled,
        });
        let _ = replies.send(end).await;
        Ok(())
    }

    /// 取消到有结论. 迟迟没有结论时先告知一次.
    async fn cancel_goal(&self, key: GoalKey, handle: GoalHandle, replies: &mpsc::Sender<Json>) {
        let report = async |message: String| {
            let _ = replies.send(json!({"op": "goalCancel", "id": key.1, "message": message})).await;
        };
        let mut settling = std::pin::pin!(handle.cancel_until_settled());
        let conclusion = match tokio::time::timeout(CANCEL_TIMEOUT, &mut settling).await {
            Ok(conclusion) => conclusion,
            Err(_) => {
                report(format!("{} s 内没有确认取消, 还在继续", CANCEL_TIMEOUT.as_secs())).await;
                settling.await
            }
        };
        if let Some(Goal::Sent { is_canceling, .. }) = self.goals().entries.get_mut(&key) {
            *is_canceling = false;
        }
        report(conclusion.unwrap_or_else(|problem| format!("没能取消: {problem}"))).await;
    }
}

/// 一个连接上的写操作. drop 即撤掉没应答的请求, 并放弃它没停下的 goal.
pub struct Operator {
    shared: Arc<Operations>,
    connection: u64,
    replies: mpsc::Sender<Json>,
    requests: JoinSet<()>,
    /// 跟 goal 与取消的任务, 个数由 [`GOAL_LIMIT`] 限住. 与 `requests` 分开, 慢的调用占不掉取消的名额
    goal_tasks: JoinSet<()>,
}

impl Drop for Operator {
    fn drop(&mut self) {
        self.shared.abandon(|(connection, _)| *connection == self.connection);
    }
}

impl Operator {
    /// 处理一个请求, 不等待. 当场就拒绝的返回其回应, 其余的回应由任务发出. 不是写操作的 op 不理会.
    pub fn handle(&mut self, op: &str, request: Json) -> Option<Json> {
        let kind = Request::parse(op)?;
        while self.requests.try_join_next().is_some() {}
        while self.goal_tasks.try_join_next().is_some() {}
        let Some(id) = request["id"].as_u64().and_then(|id| u32::try_from(id).ok()) else {
            return Some(Failure::from("请求没有 id".to_owned()).reply(&Json::Null));
        };
        let refused = match kind {
            Request::SendGoal => self.send_goal(id, request),
            Request::CancelGoal => self.cancel_goal(id),
            _ => self.request(kind, request),
        };
        refused.err().map(|message| Failure::from(message).reply(&id.into()))
    }

    fn request(&mut self, kind: Request, request: Json) -> Result<(), String> {
        if self.requests.len() >= REQUEST_LIMIT {
            return Err(format!("还有 {REQUEST_LIMIT} 个请求没有应答, 没有执行这个"));
        }
        let (shared, replies) = (self.shared.clone(), self.replies.clone());
        self.requests.spawn(async move {
            let outcome = match kind {
                Request::ListTargets => Ok(list_targets(&shared.session)),
                Request::FillMessage => fill_message(&shared.session.registry(), &request),
                Request::Publish => shared.publish(&request).await,
                _ => shared.call(&request).await,
            };
            let reply = match outcome {
                Ok(mut reply) => {
                    reply["op"] = "reply".into();
                    reply["id"] = request["id"].clone();
                    reply
                }
                Err(failure) => failure.reply(&request["id"]),
            };
            let _ = replies.send(reply).await;
        });
        Ok(())
    }

    fn send_goal(&mut self, id: u32, request: Json) -> Result<(), String> {
        let key = (self.connection, id);
        {
            let mut goals = self.shared.goals();
            if goals.is_closed {
                return Err("rosz view 正在退出, 没有发出".into());
            }
            if goals.entries.contains_key(&key) {
                return Err(format!("编号 {id} 的 goal 还没停下, 没有发出新的"));
            }
            if goals.entries.keys().filter(|(connection, _)| *connection == self.connection).count() >= GOAL_LIMIT {
                return Err(format!("已有 {GOAL_LIMIT} 个没停下的 goal, 没有发出这个"));
            }
            goals.entries.insert(key, Goal::Preparing);
        }
        let (shared, replies) = (self.shared.clone(), self.replies.clone());
        self.goal_tasks.spawn(async move {
            if let Err(failure) = shared.run_goal(key, &request, &replies).await {
                shared.goals().entries.remove(&key);
                let _ = replies.send(failure.reply(&request["id"])).await;
            }
        });
        Ok(())
    }

    fn cancel_goal(&mut self, id: u32) -> Result<(), String> {
        let key = (self.connection, id);
        let handle = {
            let mut goals = self.shared.goals();
            match goals.entries.get_mut(&key) {
                Some(Goal::Sent { handle, is_canceling, .. }) => {
                    // 上一次还没有结论, 等它就行
                    if std::mem::replace(is_canceling, true) {
                        return Ok(());
                    }
                    handle.clone()
                }
                // 没发出的由发它的任务报告, 已停下的已经报告过
                _ => {
                    goals.entries.remove(&key);
                    return Ok(());
                }
            }
        };
        let (shared, replies) = (self.shared.clone(), self.replies.clone());
        self.goal_tasks.spawn(async move { shared.cancel_goal(key, handle, &replies).await });
        Ok(())
    }
}

fn list_targets(session: &Session) -> Json {
    let list = |targets: std::collections::BTreeMap<String, std::collections::BTreeSet<String>>| {
        let targets = targets.into_iter().filter(|(name, _)| !name.contains("/_action/"));
        targets.map(|(name, types)| json!({"name": name, "types": types})).collect::<Json>()
    };
    json!({"services": list(session.services()), "actions": list(session.actions())})
}

fn fill_message(registry: &Registry, request: &Json) -> Result<Json, Failure> {
    let type_name = field(request, "type")?;
    let message = to_message(registry, type_name, &parse(field(request, "json")?)?)?;
    // 编码再解码, 与实际发出的一致 (如 float32 取整后的值)
    let payload = registry.encode(type_name, &message).map_err(Error::from)?;
    Ok(json!({ "json": text(&registry.decode(type_name, &payload).map_err(Error::from)?) }))
}

fn field<'a>(request: &'a Json, name: &str) -> Result<&'a str, Failure> {
    request[name].as_str().ok_or_else(|| format!("请求缺少 {name}").into())
}

fn parse(text: &str) -> Result<Json, Failure> {
    serde_json::from_str(text).map_err(|e| format!("不是合法的 JSON: {e}").into())
}

fn text(value: &Value) -> String {
    format!("{:#}", value.to_json())
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::*;

    /// 后端会发出的每个 goal 状态名在页面上都有说明
    #[test]
    fn goal_statuses_match_page() {
        let protocol: BTreeMap<String, BTreeMap<String, String>> =
            serde_json::from_str(include_str!("../protocol.json")).unwrap();
        let page = &protocol["goalStatuses"];
        let all = [
            GoalStatus::Unknown,
            GoalStatus::Accepted,
            GoalStatus::Executing,
            GoalStatus::Canceling,
            GoalStatus::Succeeded,
            GoalStatus::Canceled,
            GoalStatus::Aborted,
        ];
        for name in all.map(GoalStatus::name).into_iter().chain([REJECTED_STATUS]) {
            assert!(page.contains_key(name), "protocol.json 的 goalStatuses 缺 {name}");
        }
    }
}
