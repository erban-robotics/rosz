//! rosz Python 绑定 (同步接口). 消息值为类型对象 (见 [`message`]), 数值数组与图像为 numpy.
//!
//! 取消息的预期内失败用返回值: 超时为 None, 解不了的消息 `value` 为 None 且 `error` 为原因.
//! 服务与 action 调用失败抛 `CallError` 的子类, 查不到变换抛 `TransformError` 的子类; 程序错误 (话题不存在, 用法不对) 与连接失败也抛异常.

mod action;
mod action_client;
mod cache;
mod callback;
mod caller;
mod collect;
mod exit;
mod message;
mod publish;
mod rosout;
mod service;
mod tf;
mod value;

use std::sync::{Arc, LazyLock, Mutex, OnceLock};
use std::time::Duration;

use numpy::{PyArray1, PyArrayMethods};
use pyo3::exceptions::{PyConnectionError, PyIndexError, PyLookupError, PyRuntimeError, PyValueError};
use pyo3::prelude::*;
use pyo3::sync::PyOnceLock;
use rosz_access::{AlignError, DEFAULT_NODE_NAME, Error, Registry};

use exit::{SIGNAL_POLL, block_on, detach};
use message::MessageType;

pyo3::create_exception!(rosz, TopicNotFound, PyLookupError, "话题不存在; `candidates` 为最相近的已知话题");

/// 环境变量: 共享会话的节点名
const NODE_NAME_ENV: &str = "ROSZ_NODE_NAME";

pub(crate) static RUNTIME: LazyLock<tokio::runtime::Runtime> = LazyLock::new(|| {
    tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build().expect("建 tokio 运行时")
});

pub(crate) fn to_py_err(py: Python<'_>, error: Error) -> PyErr {
    let message = error.to_string();
    match error {
        Error::UnknownTopic { candidates, .. } => {
            let err = TopicNotFound::new_err(message);
            let _ = err.value(py).setattr("candidates", candidates);
            err
        }
        Error::NoRouter | Error::Connect { .. } => PyConnectionError::new_err(message),
        Error::Zenoh(_) | Error::Spawn(_) => PyRuntimeError::new_err(message),
        Error::InvalidArgument(_) => PyValueError::new_err(message),
        Error::UnknownType(_) => PyLookupError::new_err(message),
        Error::Encode(e) => value::encode_error(py, &e),
        Error::Call(e) => service::call_error(&e),
        Error::Transform(e) => tf::transform_error(py, e),
        Error::Decode(_) => value::DecodeError::new_err(message),
    }
}

/// 连 Zenoh router. `router` 未给时取环境变量 `ROSZ_ROUTER`; `msg_dirs` 为追加的 `.msg` / `.srv` / `.action` 目录.
/// `node_name` 为会话在 ROS 图里的节点名, 不合 ROS 节点名规则时不连接, 抛 ValueError.
/// `peer_interface` 为绑定指定网卡的 peer 模式所用的网卡, 未给时取环境变量 `ROSZ_PEER_INTERFACE`, 没有或为空为 client.
/// `namespace` 为 Zenoh 会话级命名空间前缀, 未给时取环境变量 `ROSZ_NAMESPACE`, 没有或为空不设前缀 (传 `""` 可忽略环境变量).
/// 网卡用不了或限时内连不上 router 抛 ConnectionError, 不退回 client.
#[pyfunction]
#[pyo3(signature = (router=None, domain=None, msg_dirs=None, node_name="rosz", peer_interface=None, namespace=None))]
fn connect(
    py: Python<'_>,
    router: Option<String>,
    domain: Option<u32>,
    msg_dirs: Option<Vec<String>>,
    node_name: &str,
    peer_interface: Option<String>,
    namespace: Option<String>,
) -> PyResult<Session> {
    callback::start_log_thread(py)?;
    let mut registry = Registry::builtin();
    let msg_dirs = msg_dirs.unwrap_or_default();
    message::load_msg_dirs(&msg_dirs, || msg_dirs.iter().try_for_each(|dir| registry.add_dir(dir).map(drop)))?;
    let node_name = node_name.to_owned();
    let open = async move {
        rosz_access::Session::open_with(
            &node_name,
            router.as_deref(),
            domain,
            registry,
            peer_interface.as_deref(),
            namespace.as_deref(),
        )
        .await
    };
    Ok(Session { inner: block_on(py, open)? })
}

/// 进程共享的会话; 进程退出时由 [`exit`] 取走并关闭
/// (异步锁: 连接时持锁, 连接可被打断)
static SHARED: tokio::sync::Mutex<Option<rosz_access::Session>> = tokio::sync::Mutex::const_new(None);

/// 本进程唯一的共享会话: 首次调用时连接 (router 取环境变量 `ROSZ_ROUTER`, 节点名取 `ROSZ_NODE_NAME`, 未设或为空则为 `rosz`,
/// `ROSZ_PEER_INTERFACE` 与 `ROSZ_NAMESPACE` 同 [`connect`]), 之后都返回同一个, 再改环境变量不起作用. 连不上抛异常, 下次调用重连.
/// 使用方不关, 进程退出时自动关. 自定义类型用 `session.add_msg_dirs()` 追加.
#[pyfunction]
fn shared(py: Python<'_>) -> PyResult<&Py<Session>> {
    static OBJECT: PyOnceLock<Py<Session>> = PyOnceLock::new();
    OBJECT.get_or_try_init(py, || {
        callback::start_log_thread(py)?;
        // 别的线程可能正持锁连接, 等锁也在 future 里
        let open = async {
            let mut shared = SHARED.lock().await;
            if let Some(session) = shared.as_ref() {
                return Ok(session.clone());
            }
            let node_name = std::env::var_os(NODE_NAME_ENV).unwrap_or_default();
            let node_name = if node_name.is_empty() { DEFAULT_NODE_NAME.into() } else { node_name.to_string_lossy() };
            let session = rosz_access::Session::open_as(&node_name, None, None, Registry::builtin()).await?;
            // 已开始退出时 atexit 可能已取过 SHARED, 放进去就没人关
            if exit::is_exiting() {
                let _ = session.close().await;
                return Err(Error::Zenoh("进程正在退出, 共享会话已关闭".into()));
            }
            Ok(shared.insert(session).clone())
        };
        let inner = block_on(py, open)?;
        Py::new(py, Session { inner })
    })
}

/// 取走共享会话 (没有, 或正在连接时为 None).
pub(crate) fn take_shared() -> Option<rosz_access::Session> {
    SHARED.try_lock().ok()?.take()
}

#[pyclass(module = "rosz", frozen)]
struct Session {
    inner: rosz_access::Session,
}

#[pymethods]
impl Session {
    /// 追加 `.msg` / `.srv` / `.action` 目录 (同 `connect(msg_dirs=...)`), 对之后新建的端点与订阅生效, 同名类型以后加的为准.
    /// 任一目录失败抛 ValueError, 都不追加.
    fn add_msg_dirs(&self, msg_dirs: Vec<String>) -> PyResult<()> {
        message::load_msg_dirs(&msg_dirs, || self.inner.add_msg_dirs(&msg_dirs))
    }

    /// 当前全部有发布端的话题.
    fn topics(&self) -> Vec<Topic> {
        self.inner.topics().into_iter().map(|t| Topic { inner: t }).collect()
    }

    /// 取话题的下一条消息 (transient_local 话题为缓存的历史); 超时为 None.
    #[pyo3(signature = (topic, timeout=2.0))]
    fn latest(&self, py: Python<'_>, topic: &str, timeout: f64) -> PyResult<Option<Message>> {
        let timeout = Duration::from_secs_f64(timeout.max(0.0));
        let (session, topic) = (self.inner.clone(), topic.to_owned());
        let message = block_on(py, async move { session.latest(&topic, timeout).await })?;
        Ok(message.map(Message::new))
    }

    /// 订阅若干话题, 返回可迭代的订阅流.
    fn subscribe(&self, py: Python<'_>, topics: Vec<String>) -> PyResult<Subscription> {
        let session = self.inner.clone();
        let subscribe = async move {
            let names: Vec<&str> = topics.iter().map(String::as_str).collect();
            session.subscribe(&names).await
        };
        let subscription = block_on(py, subscribe)?;
        Ok(Subscription { inner: Mutex::new(Some(subscription)) })
    }

    /// 开始把 `topics` 采集到 MCAP 文件 `path` (ros2 profile, 覆盖已有文件), 返回 `Collector`.
    /// 清单里现在没有发布端的话题一上线即订上. `compression`: None / "zstd" / "lz4"; `chunk_size` 字节.
    #[pyo3(signature = (path, topics, compression=None, chunk_size=None))]
    fn collect(
        &self,
        py: Python<'_>,
        path: std::path::PathBuf,
        topics: Vec<String>,
        compression: Option<String>,
        chunk_size: Option<u64>,
    ) -> PyResult<collect::Collector> {
        collect::start(py, &self.inner, path, topics, compression, chunk_size)
    }

    /// 指定一对已对齐 (视场相同, 分辨率成整数倍) 的深度与彩色话题, 用于按彩色像素查深度.
    fn aligned(&self, py: Python<'_>, depth: String, color: String) -> PyResult<AlignedPair> {
        // 先确认两个话题都在
        let names = [depth.as_str(), color.as_str()];
        let known = self.inner.topics();
        for name in names {
            let normalized = format!("/{}", name.trim_matches('/'));
            if !known.iter().any(|t| t.name == normalized) {
                let candidates = rosz_access::candidates(name, known.iter().map(|t| t.name.as_str()));
                return Err(to_py_err(py, Error::UnknownTopic { topic: name.into(), candidates }));
            }
        }
        Ok(AlignedPair { session: self.inner.clone(), depth, color })
    }

    /// 建话题发布端 (仿 rclpy): `msg_type` 为 `包/msg/类型`, 须为内置或 `connect(msg_dirs=...)` 追加的类型;
    /// `qos_profile` 为 keep_last 深度 (reliable, volatile) 或 `QoSProfile`, 默认 10. 类型未知抛 LookupError.
    #[pyo3(signature = (msg_type, topic, qos_profile=None))]
    fn create_publisher(
        &self,
        py: Python<'_>,
        msg_type: &str,
        topic: &str,
        qos_profile: Option<publish::QosArg>,
    ) -> PyResult<publish::Publisher> {
        publish::create_publisher(py, self, msg_type, topic, qos_profile)
    }

    /// 建服务端 (仿 rclpy, 无 spin): `callback(request, response) -> response`, 两个参数是类型对象, response 为零值应答;
    /// 返回类型对象或 dict. callback 只在本服务自有的线程里跑 (`workers` 个, 默认 1). 失败时回 `on_failure(error, response)`
    /// 的返回值 (response 为零值应答), 没给时回零值应答; 失败都记日志, 见 README "服务".
    /// `with_caller=True` 时为 `callback(request, response, caller)`, 见 README "发起方".
    #[pyo3(signature = (srv_type, srv_name, callback, workers=1, on_failure=None, with_caller=false))]
    #[allow(clippy::too_many_arguments)]
    fn create_service(
        &self,
        py: Python<'_>,
        srv_type: &str,
        srv_name: &str,
        callback: Py<PyAny>,
        workers: usize,
        on_failure: Option<Py<PyAny>>,
        with_caller: bool,
    ) -> PyResult<service::Service> {
        service::create_service(py, self, srv_type, srv_name, callback, workers, on_failure, with_caller)
    }

    /// 建通用服务客户端 (仿 rclpy): `client.wait_for_service(timeout_sec)`, `client.call(request, timeout_sec)`.
    fn create_client(&self, py: Python<'_>, srv_type: &str, srv_name: &str) -> PyResult<service::Client> {
        service::create_client(py, self, srv_type, srv_name)
    }

    /// 建 action server (仿 rclpy, 无 spin), 同时至多执行 1 个 goal, 忙时立即拒绝. `handler(goal, handle)` 返回结果即 SUCCEEDED,
    /// 返回 `rosz.Canceled(结果)` / `rosz.Aborted(结果)` 为对应终态, 抛异常为 ABORTED, 结果为 `on_failure(error, result)` 的返回值,
    /// 没给时为零值. `accept(goal) -> bool` 决定接受与否, 须快. `handle` 见 `ServerGoalHandle`, 线程与时序见 README "action".
    #[pyo3(signature = (action_type, action_name, handler, accept=None, result_timeout_sec=900.0, on_failure=None))]
    #[allow(clippy::too_many_arguments)]
    fn create_action_server(
        &self,
        py: Python<'_>,
        action_type: &str,
        action_name: &str,
        handler: Py<PyAny>,
        accept: Option<Py<PyAny>>,
        result_timeout_sec: f64,
        on_failure: Option<Py<PyAny>>,
    ) -> PyResult<action::ActionServer> {
        action::create_server(py, self, action_type, action_name, handler, accept, result_timeout_sec, on_failure)
    }

    /// 建 action client (仿 rclpy, 无 spin): 阻塞的 `client.call(goal, timeout_sec, feedback)`, 或拿句柄的
    /// `client.send_goal(goal, feedback, done)`. 取消与失败的语义见 README "action client".
    fn create_action_client(
        &self,
        py: Python<'_>,
        action_type: &str,
        action_name: &str,
    ) -> PyResult<action_client::ActionClient> {
        action_client::create_client(py, self, action_type, action_name)
    }

    /// 本会话的 TF 缓存: 首次调用时订阅 `/tf` 与 `/tf_static`, 此后一直收, 再调用得到同一份. 查询用 `tf().lookup(...)`.
    fn tf(&self, py: Python<'_>) -> PyResult<tf::TfBuffer> {
        tf::open(py, self)
    }

    /// `topic` 的缓存订阅, 后台收进来, 留最近 `depth` 条. 还没有发布端也能建. 同一会话同一话题共用一份, 深度取最大;
    /// 要一直收就留着返回的对象, 没人引用即退订. `depth` 小于 1 或话题名不合法抛 ValueError, 见 README "缓存订阅".
    #[pyo3(signature = (topic, depth=1))]
    fn cache(&self, py: Python<'_>, topic: String, depth: usize) -> PyResult<cache::Cache> {
        cache::open(py, self, topic, depth)
    }

    /// 显式关闭底层 Zenoh 会话并释放对端连接; 可幂等重复调用.
    fn close(&self, py: Python<'_>) -> PyResult<()> {
        let session = self.inner.clone();
        block_on(py, async move { session.close().await })?;
        Ok(())
    }

    fn __enter__(slf: PyRef<'_, Self>) -> PyRef<'_, Self> {
        slf
    }

    #[pyo3(signature = (*_args))]
    fn __exit__(&self, py: Python<'_>, _args: &Bound<'_, pyo3::types::PyTuple>) -> PyResult<()> {
        self.close(py)
    }

    fn __repr__(&self) -> String {
        format!("<rosz.Session {} 个话题>", self.inner.topics().len())
    }
}

#[pyclass(module = "rosz", frozen)]
struct Topic {
    inner: rosz_access::TopicInfo,
}

#[pymethods]
impl Topic {
    #[getter]
    fn name(&self) -> &str {
        &self.inner.name
    }
    #[getter]
    fn r#type(&self) -> &str {
        &self.inner.type_name
    }
    #[getter]
    fn type_hash(&self) -> &str {
        &self.inner.type_hash
    }
    #[getter]
    fn transient_local(&self) -> bool {
        self.inner.transient_local
    }
    #[getter]
    fn publishers(&self) -> usize {
        self.inner.publishers
    }
    /// 能否解码 (有定义且 hash 与发布方一致)
    #[getter]
    fn decodable(&self) -> bool {
        self.inner.decodability.is_ok()
    }
    /// 不能解码的原因
    #[getter]
    fn reason(&self) -> Option<String> {
        self.inner.decodability.reason()
    }
    fn __repr__(&self) -> String {
        format!("<rosz.Topic {} {}>", self.inner.name, self.inner.type_name)
    }
}

#[pyclass(module = "rosz", frozen)]
struct Subscription {
    inner: Mutex<Option<rosz_access::Subscription>>,
}

#[pymethods]
impl Subscription {
    /// 下一条消息; `timeout` 秒内没有为 None, 不给则一直等.
    #[pyo3(signature = (timeout=None))]
    fn recv(&self, py: Python<'_>, timeout: Option<f64>) -> PyResult<Option<Message>> {
        let deadline = timeout.map(|t| std::time::Instant::now() + Duration::from_secs_f64(t.max(0.0)));
        loop {
            let wait = deadline
                .map_or(SIGNAL_POLL, |d| d.saturating_duration_since(std::time::Instant::now()).min(SIGNAL_POLL));
            // 不经 block_on: 订阅流要在锁里 recv (close 时取走), 不能交给运行时; 每 SIGNAL_POLL 自己查 Ctrl-C
            let received = detach(py, || {
                let mut guard = self.inner.lock().unwrap();
                let subscription = guard.as_mut()?;
                RUNTIME.block_on(async { tokio::time::timeout(wait, subscription.recv()).await.ok() })
            })?;
            match received {
                Some(Some(message)) => return Ok(Some(Message::new(message))),
                Some(None) => return Ok(None),
                None if deadline.is_some_and(|d| std::time::Instant::now() >= d) => return Ok(None),
                None if self.inner.lock().unwrap().is_none() => return Ok(None),
                None => py.check_signals()?,
            }
        }
    }

    /// 退订.
    fn close(&self) {
        self.inner.lock().unwrap().take();
    }

    fn __iter__(slf: PyRef<'_, Self>) -> PyRef<'_, Self> {
        slf
    }

    fn __next__(&self, py: Python<'_>) -> PyResult<Option<Message>> {
        self.recv(py, None)
    }

    fn __enter__(slf: PyRef<'_, Self>) -> PyRef<'_, Self> {
        slf
    }

    #[pyo3(signature = (*_args))]
    fn __exit__(&self, _args: &Bound<'_, pyo3::types::PyTuple>) {
        self.close();
    }
}

/// 一条消息. `value` 按需解码并缓存.
#[pyclass(module = "rosz", frozen)]
struct Message {
    inner: Arc<rosz_access::Message>,
    value: OnceLock<Option<Py<PyAny>>>,
}

impl Message {
    fn new(inner: impl Into<Arc<rosz_access::Message>>) -> Self {
        Message { inner: inner.into(), value: OnceLock::new() }
    }
}

#[pymethods]
impl Message {
    #[getter]
    fn topic(&self) -> &str {
        &self.inner.topic
    }
    #[getter]
    fn r#type(&self) -> &str {
        &self.inner.type_name
    }
    /// 本机收到时刻, Unix 纳秒
    #[getter]
    fn receive_time_ns(&self) -> i64 {
        self.inner.receive_time_ns
    }
    /// 采样时刻 (Header.stamp), Unix 纳秒; 类型无 Header 为 None
    #[getter]
    fn sample_time_ns(&self) -> Option<i64> {
        self.inner.sample_time_ns
    }
    /// 发布方发出时刻, Unix 纳秒
    #[getter]
    fn source_time_ns(&self) -> Option<i64> {
        self.inner.source_time_ns
    }
    /// 发布端自增序号 (attachment); 无 attachment 为 None
    #[getter]
    fn sequence(&self) -> Option<i64> {
        self.inner.sequence
    }
    /// 原始 CDR (含 4 字节封装头)
    #[getter]
    fn payload<'py>(&self, py: Python<'py>) -> Bound<'py, pyo3::types::PyBytes> {
        pyo3::types::PyBytes::new(py, &self.inner.payload)
    }
    /// 类型对象 (`rosz.message_class(msg.type)` 的实例, 见其说明); 解不了为 None, 原因见 `error`
    #[getter]
    fn value(&self, py: Python<'_>) -> PyResult<Option<Py<PyAny>>> {
        if let Some(cached) = self.value.get() {
            return Ok(cached.as_ref().map(|v| v.clone_ref(py)));
        }
        let converted = match self.inner.value() {
            Ok(value) => {
                let message_type = MessageType::get(py, self.inner.registry(), &self.inner.type_name)?;
                Some(message_type.to_object(py, value)?.unbind())
            }
            Err(_) => None,
        };
        Ok(self.value.get_or_init(|| converted).as_ref().map(|v| v.clone_ref(py)))
    }
    /// 解不了的原因; 能解为 None
    #[getter]
    fn error(&self) -> Option<String> {
        self.inner.value().err().map(|e| e.to_string())
    }
    /// 彩色图为 `(高, 宽, 3)` uint8 RGB 数组.
    fn image<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyAny>> {
        let rgb = self.inner.image().map_err(|e| PyValueError::new_err(e.to_string()))?;
        let shape = [rgb.height as usize, rgb.width as usize, 3];
        Ok(PyArray1::from_vec(py, rgb.data).reshape(shape)?.into_any())
    }
    /// 深度图为 `(高, 宽)` uint16 数组, 单位毫米, 0 为无效, 原分辨率.
    fn depth<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyAny>> {
        let depth = self.inner.depth().map_err(|e| PyValueError::new_err(e.to_string()))?;
        let shape = [depth.height as usize, depth.width as usize];
        Ok(PyArray1::from_vec(py, depth.data).reshape(shape)?.into_any())
    }
    fn __repr__(&self) -> String {
        format!("<rosz.Message {} {}>", self.inner.topic, self.inner.type_name)
    }
}

/// 一对已对齐的深度与彩色话题.
#[pyclass(module = "rosz", frozen)]
struct AlignedPair {
    session: rosz_access::Session,
    depth: String,
    color: String,
}

#[pymethods]
impl AlignedPair {
    /// 两边各取最新一条; 任一超时为 None.
    #[pyo3(signature = (timeout=2.0))]
    fn latest(&self, py: Python<'_>, timeout: f64) -> PyResult<Option<AlignedFrame>> {
        let timeout = Duration::from_secs_f64(timeout.max(0.0));
        let (session, depth, color) = (self.session.clone(), self.depth.clone(), self.color.clone());
        let latest = async move {
            let (d, c) = tokio::join!(session.latest(&depth, timeout), session.latest(&color, timeout));
            Ok::<_, Error>((d?, c?))
        };
        let (depth, color) = block_on(py, latest)?;
        let (Some(depth), Some(color)) = (depth, color) else { return Ok(None) };
        let decoded = depth.depth().map_err(|e| e.to_string()).and_then(|d| {
            let rgb_size = color.image().map(|c| (c.width, c.height)).map_err(|e| e.to_string())?;
            Ok((d, rgb_size))
        });
        let (depth_image, color_size, error) = match decoded {
            Ok((d, size)) => {
                // 先用左上角像素检查是否对齐
                let error = d.at_color_pixel(size.0, size.1, 0, 0).err().map(|e| e.to_string());
                (Some(d), size, error)
            }
            Err(error) => (None, (0, 0), Some(error)),
        };
        Ok(Some(AlignedFrame { depth_message: depth, color_message: color, depth_image, color_size, error }))
    }
}

/// 一帧对齐的深度与彩色.
#[pyclass(module = "rosz", frozen)]
struct AlignedFrame {
    depth_message: rosz_access::Message,
    color_message: rosz_access::Message,
    depth_image: Option<rosz_access::DepthImage>,
    color_size: (u32, u32),
    error: Option<String>,
}

#[pymethods]
impl AlignedFrame {
    #[getter]
    fn depth_message(&self) -> Message {
        Message::new(self.depth_message.clone())
    }
    #[getter]
    fn color_message(&self) -> Message {
        Message::new(self.color_message.clone())
    }
    /// 不支持按彩色像素查深度的原因 (如未对齐); 支持为 None
    #[getter]
    fn error(&self) -> Option<String> {
        self.error.clone()
    }
    /// 彩色图像素 `(u, v)` (u 为列, v 为行) 处的深度, 毫米, 0 为无效; 不支持时 (见 `error`) 为 None.
    fn depth_at(&self, u: u32, v: u32) -> PyResult<Option<u16>> {
        let Some(depth) = self.depth_image.as_ref().filter(|_| self.error.is_none()) else { return Ok(None) };
        match depth.at_color_pixel(self.color_size.0, self.color_size.1, u, v) {
            Ok(d) => Ok(Some(d)),
            Err(e @ AlignError::OutOfImage { .. }) => Err(PyIndexError::new_err(e.to_string())),
            Err(_) => Ok(None),
        }
    }
}

#[pymodule]
fn rosz(m: &Bound<'_, PyModule>) -> PyResult<()> {
    m.add("__version__", env!("CARGO_PKG_VERSION"))?;
    m.add("TopicNotFound", m.py().get_type::<TopicNotFound>())?;
    m.add_function(wrap_pyfunction!(connect, m)?)?;
    m.add_function(wrap_pyfunction!(shared, m)?)?;
    m.add_class::<Session>()?;
    m.add_class::<Topic>()?;
    m.add_class::<Subscription>()?;
    m.add_class::<Message>()?;
    m.add_class::<AlignedPair>()?;
    m.add_class::<AlignedFrame>()?;
    m.add_class::<collect::Collector>()?;
    value::register(m)?;
    message::register(m)?;
    publish::register(m)?;
    rosout::register(m)?;
    service::register(m)?;
    action::register(m)?;
    action_client::register(m)?;
    caller::register(m)?;
    tf::register(m)?;
    cache::register(m)?;
    exit::register(m)?;
    Ok(())
}
