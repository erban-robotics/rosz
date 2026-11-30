//! 服务 (仿 rclpy 命名, 无 executor/spin): [`Session::create_service`] 与 [`Session::create_client`].
//!
//! 类型由会话注册表 (内置 + 追加目录的 `.srv`) 运行时解析; 请求/应答按 `包/srv/X_Request` / `_Response` 编解码, 服务 hash 由 `.srv` 算出.
//! 线协议交给 hiroz: server 用其 queryable (`complete=true`) 与 SS token; client 用 hiroz 的实体编号, keyexpr, SC token, gid,
//! attachment, querier 自己声明 (hiroz `ZClient` 的 querier 超时写死 10 s, 不能对齐 rclpy).
//!
//! server: 请求在 zenoh 接收线程里只入队, handler 只在 server 自有工作线程跑 (默认 1 个). 每个请求必回应答, 带回请求序号;
//! 不用 `reply_err` (rmw_zenoh 当作没有应答, rclpy client 一直等). 请求解不了, handler 出错或 panic, 返回值不合定义时
//! 回失败应答, 内容由 [`FailureOptions::on_failure`] 决定 (默认零值应答).
//!
//! client: 失败的分类与判定时序见 [`CallError`].

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use hiroz::attachment::{Attachment, GidArray};
use hiroz::entity::{EndpointEntity, EndpointKind, TypeInfo};
use hiroz::msg::ZService;
use hiroz::service::ZServer;
use zenoh::Wait as _;
use zenoh::bytes::ZBytes;
use zenoh::key_expr::KeyExpr;
use zenoh::liveliness::LivelinessToken;
use zenoh::query::{ConsolidationMode, Querier, Query, QueryTarget};

use crate::call::{CallError, Servers};
use crate::failure::{BoxError, Failure, FailureKind, FailureOptions, panic_error};
use crate::session::Session;
use crate::transport::{self, Transport};
use crate::{Error, Registry, Value, shm};

/// `call` 最多等这么久, 同 rmw_zenoh_cpp 默认配置的 `queries_default_timeout` (600 s).
pub const CALL_TIMEOUT_MAX: Duration = Duration::from_secs(600);

/// 查询超时比 `call` 的最长时限多出的余量: 让本地时限总是先到, 查询不经应答就结束时即可断定不是超时
const QUERY_TIMEOUT_MARGIN: Duration = Duration::from_secs(5);

/// 查询结束与服务端 token 消失谁先到不一定, 先到一个后再等另一个这么久.
/// token 先消失: 它与应答走不同的 zenoh 优先级, 先发出的应答可能后到.
/// 查询先结束 (服务端进程死掉时就是这样, 实测早约 1 ms): 等 token 消失, 免得调用方紧接着再调时又发给死掉的服务端
const SETTLE_TIMEOUT: Duration = Duration::from_secs(1);

/// 只有 CDR 封装头 (小端) 的空消息: 零值应答都编不出时的兜底
const CDR_LE_HEADER: [u8; 4] = [0, 1, 0, 0];

/// 原始字节服务类型占位: 请求与应答都是已编码的 CDR, 从不按它序列化.
struct RawSrv;
impl ZService for RawSrv {
    type Request = Vec<u8>;
    type Response = Vec<u8>;
}

/// 服务端处理函数: `(请求, 零值应答) -> 应答`. 零值应答同 rclpy 回调拿到的空 response, 可改后返回, 也可返回别的值.
pub type Handler = dyn Fn(Value<'static>, Value<'static>) -> Result<Value<'static>, BoxError> + Send + Sync;

/// 服务端选项.
#[derive(Clone)]
pub struct ServiceOptions {
    /// 工作线程数, 至少 1 (0 按 1). 多于 1 时 handler 可能并发.
    pub workers: usize,
    /// 失败的上报与应答
    pub failure: FailureOptions,
}

impl Default for ServiceOptions {
    fn default() -> Self {
        ServiceOptions { workers: 1, failure: FailureOptions::default() }
    }
}

/// 一个服务类型的运行时信息.
#[derive(Clone)]
pub(crate) struct SrvType {
    /// `包/srv/类型`, action 的派生服务为 `包/action/类型_SendGoal` 等
    pub name: String,
    pub request: String,
    pub response: String,
    type_info: TypeInfo,
}

impl SrvType {
    fn resolve(registry: &Registry, srv_type: &str) -> Result<SrvType, Error> {
        let unknown = || Error::UnknownType(srv_type.into());
        let name = srv_type.trim_matches('/');
        let mut parts = name.split('/');
        if !(parts.next().is_some() && parts.next() == Some("srv") && parts.next().is_some() && parts.next().is_none()) {
            return Err(unknown());
        }
        Self::load(registry, name).ok_or_else(unknown)
    }

    /// 按规范全名取, 不限于 `.srv` 里的服务; 缺定义为 None.
    pub fn load(registry: &Registry, name: &str) -> Option<SrvType> {
        let (request, response) = (format!("{name}_Request"), format!("{name}_Response"));
        if registry.get(&request).is_none() || registry.get(&response).is_none() {
            return None;
        }
        let type_info = transport::type_info(registry, name)?;
        Some(SrvType { name: name.into(), request, response, type_info })
    }
}

/// 收到的一个请求.
pub(crate) struct Request {
    query: Query,
    key_expr: KeyExpr<'static>,
}

impl Request {
    /// 请求 payload 与应答口; 缺 attachment 为 None: 没有请求序号就没法让对端认领应答, 只能不回.
    pub fn open(self) -> Option<(Vec<u8>, Responder)> {
        let attachment = Attachment::try_from(self.query.attachment()?).ok()?;
        let payload = self.query.payload().map(|p| p.to_bytes().into_owned()).unwrap_or_default();
        Some((payload, Responder { request: self, attachment }))
    }
}

/// 一个请求的应答口, 可以留着以后再答. 不答就 drop 时对端的查询结束.
pub(crate) struct Responder {
    request: Request,
    attachment: Attachment,
}

impl Responder {
    /// 回应答, 带回请求的序号与 gid.
    pub fn reply(self, response: Vec<u8>) -> Result<(), zenoh::Error> {
        let Request { query, key_expr } = self.request;
        let attachment = Attachment::new(self.attachment.sequence_number, self.attachment.source_gid);
        query.reply(&key_expr, response).attachment(ZBytes::from(attachment)).wait()
    }
}

/// 服务端点 (queryable 与 SS token). drop 即撤销.
pub(crate) struct ServerEndpoint {
    _server: ZServer<RawSrv, ()>,
}

impl ServerEndpoint {
    /// `service` 须是补全过的服务名. `on_request` 在 zenoh 接收线程里调, 只能入队.
    pub async fn declare(
        transport: &Transport,
        service: &str,
        srv: &SrvType,
        on_request: impl Fn(Request) + Send + Sync + 'static,
    ) -> Result<ServerEndpoint, Error> {
        let builder = transport.node().create_service_impl::<RawSrv>(service, Some(srv.type_info.clone()));
        let mut entity = builder.entity().clone();
        entity.topic = service.into();
        let key_expr: KeyExpr<'static> =
            (*transport.node().keyexpr_format().topic_key_expr(&entity).map_err(Error::Zenoh)?).clone();
        let on_query = move |query| on_request(Request { query, key_expr: key_expr.clone() });
        let server = transport::blocking(move || builder.build_with_callback(on_query)).await.map_err(Error::Zenoh)?;
        Ok(ServerEndpoint { _server: server })
    }
}

/// 按定义编码应答, 编不出时为空消息.
pub(crate) fn encode_response(registry: &Registry, response_type: &str, response: &Value) -> Vec<u8> {
    registry.encode(response_type, response).unwrap_or_else(|_| CDR_LE_HEADER.to_vec())
}

/// 服务或 action 名补全: 相对名按根命名空间补首 `/` (同 rclpy 在根命名空间的节点).
pub(crate) fn qualify(transport: &Transport, name: &str) -> Result<String, Error> {
    let node = transport.node().node_entity();
    hiroz::topic_name::qualify_service_name(name, &node.namespace, &node.name)
        .map_err(|e| Error::InvalidArgument(format!("名字 {name} 不合法: {e}")))
}

impl Session {
    /// 建服务端并声明 SS token. `srv_type` 为 `包/srv/类型`, 须在会话注册表里 (内置或追加目录的 `.srv`).
    /// handler 只在本服务自有的工作线程里跑, 见模块说明.
    pub async fn create_service<H>(
        &self,
        srv_type: &str,
        name: &str,
        options: ServiceOptions,
        handler: H,
    ) -> Result<Service, Error>
    where
        H: Fn(Value<'static>, Value<'static>) -> Result<Value<'static>, BoxError> + Send + Sync + 'static,
    {
        let registry = self.registry();
        let srv = SrvType::resolve(&registry, srv_type)?;
        let transport = self.transport().clone();
        let service = qualify(&transport, name)?;
        let (tx, rx) = mpsc::channel();
        let sender = Arc::new(Mutex::new(Some(tx)));
        let queue = sender.clone();
        // zenoh 接收线程里只入队
        let on_request = move |request| {
            if let Some(tx) = queue.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
                let _ = tx.send(request);
            }
        };
        let server = ServerEndpoint::declare(&transport, &service, &srv, on_request).await?;

        let worker = Arc::new(Worker {
            service: service.clone(),
            srv: srv.clone(),
            registry,
            handler: Box::new(handler),
            failure: options.failure,
            queue: Mutex::new(rx),
            abandoned: AtomicBool::new(false),
            exited: Mutex::new(0),
            on_exit: Condvar::new(),
        });
        let mut threads = Vec::new();
        for i in 0..options.workers.max(1) {
            let worker = worker.clone();
            let thread = thread::Builder::new()
                .name(format!("rosz-srv-{i}"))
                .spawn(move || worker.run())
                .map_err(Error::Spawn)?;
            threads.push(thread);
        }
        Ok(Service {
            server: Some(server),
            sender,
            worker,
            threads,
            service,
            srv_type: srv.name,
            _transport: transport,
        })
    }

    /// 建通用客户端并声明 SC token. `srv_type` 为 `包/srv/类型`.
    pub async fn create_client(&self, srv_type: &str, name: &str) -> Result<Client, Error> {
        let registry = self.registry();
        let srv = SrvType::resolve(&registry, srv_type)?;
        let transport = self.transport().clone();
        let service = qualify(&transport, name)?;
        let blocking = transport.clone();
        let entity_service = service.clone();
        let type_info = srv.type_info.clone();
        let (querier, token, gid) = transport::blocking(move || {
            let node = blocking.node();
            let entity = EndpointEntity {
                id: node.next_entity_id(),
                node: Some(node.node_entity().clone()),
                kind: EndpointKind::Client,
                topic: entity_service,
                type_info: Some(type_info),
                qos: Default::default(),
            };
            let format = node.keyexpr_format();
            let session = node.session();
            let querier = session
                .declare_querier((*format.topic_key_expr(&entity)?).clone())
                .target(QueryTarget::AllComplete)
                .consolidation(ConsolidationMode::None)
                .timeout(CALL_TIMEOUT_MAX + QUERY_TIMEOUT_MARGIN)
                .wait()?;
            let token = session.liveliness().declare_token((*format.liveliness_key_expr(&entity, &session.zid())?).clone()).wait()?;
            let gid = hiroz::entity::endpoint_gid(&entity).ok_or("客户端实体缺节点身份")?;
            Ok((querier, token, gid))
        })
        .await
        .map_err(Error::Zenoh)?;
        Ok(Client {
            inner: Arc::new(ClientInner {
                querier,
                _token: token,
                gid,
                sequence: AtomicI64::new(1),
                service,
                srv,
                registry,
                transport,
            }),
        })
    }
}

/// 服务端. drop 即撤销 (撤 queryable 与 token), 工作线程处理完已收到的请求后退出; 要等它们处理完用 [`Service::close`].
pub struct Service {
    server: Option<ServerEndpoint>,
    sender: Arc<Mutex<Option<Sender<Request>>>>,
    worker: Arc<Worker>,
    threads: Vec<JoinHandle<()>>,
    service: String,
    srv_type: String,
    // 在 server 之后 drop: 端点先撤, 节点与会话后关
    _transport: Transport,
}

impl Service {
    /// 带首 `/` 的服务名
    pub fn name(&self) -> &str {
        &self.service
    }

    /// `包/srv/类型`
    pub fn srv_type(&self) -> &str {
        &self.srv_type
    }

    /// 不再收请求 (新到的不应答即结束), 最多等 `timeout` 让工作线程处理完已收到的请求, 再撤销. 期间 token 仍在,
    /// 等应答的对端不会当作服务端下线. 超时后还没开始的请求不再处理, 正在跑的 handler 不打断但其应答丢弃 (都上报).
    /// 在本服务的 handler 里调时不等自己.
    pub fn close(mut self, timeout: Duration) {
        self.stop_receiving();
        let current = thread::current().id();
        self.threads.retain(|thread| thread.thread().id() != current);
        if !self.worker.wait_exited(self.threads.len(), timeout) {
            self.worker.abandoned.store(true, Ordering::Release);
        }
    }

    fn stop_receiving(&self) {
        self.sender.lock().unwrap_or_else(|e| e.into_inner()).take();
    }
}

impl Drop for Service {
    fn drop(&mut self) {
        self.server.take();
        self.stop_receiving();
    }
}

struct Worker {
    service: String,
    srv: SrvType,
    registry: Arc<Registry>,
    handler: Box<Handler>,
    failure: FailureOptions,
    queue: Mutex<Receiver<Request>>,
    /// 已限时撤销而没处理完: 不再处理与应答
    abandoned: AtomicBool,
    /// 已退出的工作线程数
    exited: Mutex<usize>,
    on_exit: Condvar,
}

impl Worker {
    fn run(&self) {
        while let Some(request) = self.next_request() {
            if self.is_abandoned() {
                self.failure.report(&self.failed(FailureKind::Reply, "服务端已撤销, 请求没有处理"));
            } else {
                self.serve(request);
            }
        }
        *self.exited.lock().unwrap_or_else(|e| e.into_inner()) += 1;
        self.on_exit.notify_all();
    }

    fn next_request(&self) -> Option<Request> {
        self.queue.lock().unwrap_or_else(|e| e.into_inner()).recv().ok()
    }

    fn is_abandoned(&self) -> bool {
        self.abandoned.load(Ordering::Acquire)
    }

    /// 等到有 `count` 个工作线程退出; 超时为 false.
    fn wait_exited(&self, count: usize, timeout: Duration) -> bool {
        let exited = self.exited.lock().unwrap_or_else(|e| e.into_inner());
        let wait = self.on_exit.wait_timeout_while(exited, timeout, |exited| *exited < count);
        *wait.unwrap_or_else(|e| e.into_inner()).0 >= count
    }

    fn failed(&self, kind: FailureKind, error: impl Into<BoxError>) -> Failure {
        Failure { name: self.service.clone(), kind, error: error.into().into() }
    }

    fn serve(&self, request: Request) {
        let Some((payload, responder)) = request.open() else {
            let failure = self.failed(FailureKind::BadRequest, "请求缺 rmw_zenoh attachment, 不应答");
            return self.failure.report(&failure);
        };
        let response = self.respond(&payload).unwrap_or_else(|failure| {
            let response = self.failure.response(&failure, &self.registry, &self.srv.response);
            encode_response(&self.registry, &self.srv.response, &response)
        });
        if self.is_abandoned() {
            return self.failure.report(&self.failed(FailureKind::Reply, "服务端已撤销, 丢弃应答"));
        }
        if let Err(e) = responder.reply(response) {
            self.failure.report(&self.failed(FailureKind::Reply, e));
        }
    }

    /// 请求 payload -> 应答 CDR.
    fn respond(&self, payload: &[u8]) -> Result<Vec<u8>, Failure> {
        let request = self.registry.decode(&self.srv.request, payload).map(Value::into_owned);
        let request = request.map_err(|e| {
            let e = shm::explain(e, payload, &self.service);
            self.failed(FailureKind::BadRequest, e)
        })?;
        let zero = self.registry.zero_value(&self.srv.response).unwrap_or(Value::Message(Vec::new()));
        let response = catch_unwind(AssertUnwindSafe(|| (self.handler)(request, zero)))
            .unwrap_or_else(|panic| Err(panic_error(panic.as_ref())))
            .map_err(|e| self.failed(FailureKind::Handler, e))?;
        self.registry.encode(&self.srv.response, &response).map_err(|e| self.failed(FailureKind::BadResponse, e))
    }
}

/// 通用服务客户端. 克隆共享; 最后一个 drop 即撤销 (撤 querier 与 token).
#[derive(Clone)]
pub struct Client {
    inner: Arc<ClientInner>,
}

struct ClientInner {
    querier: Querier<'static>,
    _token: LivelinessToken,
    gid: GidArray,
    sequence: AtomicI64,
    service: String,
    srv: SrvType,
    registry: Arc<Registry>,
    // 在 querier 与 token 之后 drop
    transport: Transport,
}

impl Client {
    /// 带首 `/` 的服务名
    pub fn name(&self) -> &str {
        &self.inner.service
    }

    /// `包/srv/类型`
    pub fn srv_type(&self) -> &str {
        &self.inner.srv.name
    }

    /// 图里有没有服务端 (同名, 类型与其 hash 一致; 只看 SS token).
    pub fn service_is_ready(&self) -> bool {
        !self.servers().is_empty()
    }

    fn servers(&self) -> Servers {
        Servers::now(&self.inner.transport, &self.inner.service, &self.inner.srv.type_info)
    }

    /// 等到有服务端 (只看 SS token); `timeout` 为 None 时一直等. 超时为 false.
    pub async fn wait_for_service(&self, timeout: Option<Duration>) -> bool {
        let ready = self.inner.transport.graph_until(|| self.service_is_ready());
        match timeout {
            Some(timeout) => tokio::time::timeout(timeout, ready).await.is_ok() || self.service_is_ready(),
            None => {
                ready.await;
                true
            }
        }
    }

    /// 按定义校验并编码请求后调用, 返回应答值树. `timeout` 为 None 或更长时取 [`CALL_TIMEOUT_MAX`].
    /// 请求不合定义为 [`Error::Encode`], 没有服务端为 [`CallError::ServiceUnavailable`], 都什么也不发; 发出后
    /// 时限内没有应答为 [`CallError::Timeout`], 服务端下线为 [`CallError::ServerLost`]; 应答解不了为 [`Error::Decode`].
    pub async fn call(&self, request: &Value<'_>, timeout: Option<Duration>) -> Result<Value<'static>, Error> {
        let inner = &self.inner;
        let payload = inner.registry.encode(&inner.srv.request, request)?;
        let name = || inner.service.clone();
        let servers = self.servers();
        if servers.is_empty() {
            return Err(CallError::ServiceUnavailable(name()).into());
        }
        let timeout = timeout.map_or(CALL_TIMEOUT_MAX, |t| t.min(CALL_TIMEOUT_MAX));
        let sequence = inner.sequence.fetch_add(1, Ordering::AcqRel);
        let attachment = ZBytes::from(Attachment::new(sequence, inner.gid));
        let replies = inner.querier.get().payload(payload).attachment(attachment).await.map_err(Error::Zenoh)?;
        let first = async {
            while let Ok(reply) = replies.recv_async().await {
                // reply_err 不算应答 (同 rmw_zenoh)
                if let Ok(sample) = reply.result() {
                    return Some(sample.payload().to_bytes().into_owned());
                }
            }
            None
        };
        let lost = async {
            servers.gone().await;
            tokio::time::sleep(SETTLE_TIMEOUT).await;
        };
        let deadline = tokio::time::Instant::now() + timeout;
        let payload = tokio::select! {
            biased;
            first = first => first,
            () = lost => None,
            () = tokio::time::sleep_until(deadline) => {
                return Err(CallError::Timeout { name: name(), timeout }.into());
            }
        };
        let Some(payload) = payload else {
            let settled = deadline.min(tokio::time::Instant::now() + SETTLE_TIMEOUT);
            let _ = tokio::time::timeout_at(settled, servers.gone()).await;
            return Err(CallError::ServerLost(name()).into());
        };
        let response = inner.registry.decode(&inner.srv.response, &payload);
        Ok(response.map_err(|e| shm::explain(e, &payload, &inner.service))?.into_owned())
    }
}
