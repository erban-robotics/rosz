//! `rosz view`: 本机起 HTTP + WebSocket 服务 (嵌入的前端 + `foxglove.websocket.v1` 子集, 见 [`protocol`]),
//! 以浏览器独立窗口打开, 关窗即退出. 后端只转原始 CDR, 解码与渲染在前端 (rosz-ui + rosz-wasm).
//! 服务没有登录, 能连上的人都能看全部话题, 也能发布, 调服务与发 goal (见 [`operate`]). 默认只听 127.0.0.1, 请求来源检查见 [`access`].
//!
//! 退出判定 (先到者): Chromium `--app` 子进程退出且已无连接; 或曾有连接而现在全断超过 [`DISCONNECT_GRACE`];
//! 或 Ctrl+C. 子进程在首个连接前就退出 (同一配置目录已有实例, 窗口归了它) 时不算关窗, 只看 WebSocket;
//! 此时 (以及退回 `xdg-open` 时) 若 [`FIRST_CONNECT_TIMEOUT`] 内一直没有连接, 提示后退出.
//! 不开窗口 ([`Options::open`] 为 false) 时只认 Ctrl+C, 连接全断也不退出, 可以常驻.
//! SIGTERM 与 SIGHUP 同 Ctrl+C, 不论怎么退出都先取消页面发的 goal.

mod access;
mod browser;
mod operate;
mod outbox;
mod protocol;

use std::io::ErrorKind;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use axum::Router;
use axum::extract::{Request, State, WebSocketUpgrade};
use axum::http::{HeaderMap, StatusCode, Uri, header};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::serve::ListenerExt;
use rosz_access::Session;
use rust_embed::RustEmbed;
use thiserror::Error;
use tokio::net::TcpListener;
use tokio::signal::unix::{SignalKind, signal};

use crate::browser::AppWindow;
use crate::operate::Operations;
use crate::protocol::{Hub, SUBPROTOCOL};

/// 默认端口: 固定端口使页面同源, 浏览器的本地存储 (布局记忆) 跨次保留; 被占用时退回随机端口
pub const DEFAULT_PORT: u16 = 7450;
/// WebSocket 全断后等这么久仍无连接即退出 (容许刷新页面)
pub const DISCONNECT_GRACE: Duration = Duration::from_secs(5);
/// 没有自己的窗口可等 (子进程已退出或退回 xdg-open) 时, 这么久仍无首个连接即退出
pub const FIRST_CONNECT_TIMEOUT: Duration = Duration::from_secs(30);
/// 前端未构建时的提示
const NOT_BUILT: &str = "前端未构建 (apps/view/web/dist 为空): 先在仓库根 bindings/wasm/build.sh && npm install && npm run build -w rosz-view-web 再编译";
const POLL_INTERVAL: Duration = Duration::from_millis(200);
/// 来源检查不通过时的提示 (页面上直接看到)
const FORBIDDEN: &str = "拒绝访问: 请用 IP 地址或 localhost 打开 rosz view, 不能用域名, 也不能从别的网页连接";
/// 连接的内核发送缓冲: 默认自动调大到几 MB, 前端读得慢时帧先堆在内核里, 发送队列的取舍 (见 [`outbox`]) 就失效了.
/// 本机回环实测 64 KiB 吞吐与默认无异 (16 KiB 起明显变慢); 内核按设的两倍分配
const SOCKET_SEND_BUFFER: usize = 64 << 10;

#[derive(RustEmbed)]
#[folder = "web/dist"]
#[allow_missing = true]
struct Assets;

pub struct Options {
    /// 监听地址. 127.0.0.1 之外的地址会让网络上的其他电脑也能打开, 没有登录
    pub listen: IpAddr,
    /// 监听端口; None 为 [`DEFAULT_PORT`], 占用时随机
    pub port: Option<u16>,
    /// 是否拉起浏览器窗口; false 时只打印地址, 不因关窗退出 (常驻, 前端开发, 无头验证用)
    pub open: bool,
    /// 首次打开的默认布局文件 (JSON, 格式见 README), 启动时读一次原样交给前端. 内容由前端校验
    pub layout: Option<PathBuf>,
}

#[derive(Debug, Error)]
pub enum Error {
    #[error("监听 {address} 失败: {source}")]
    Bind { address: SocketAddr, source: std::io::Error },
    #[error("默认布局 {path}: {message}")]
    Layout { path: PathBuf, message: String },
    #[error("HTTP 服务: {0}")]
    Serve(std::io::Error),
}

/// 起服务, 打开窗口, 直到关窗或 Ctrl+C.
pub async fn run(session: Session, options: Options) -> Result<(), Error> {
    let layout = options.layout.map(read_layout).transpose()?;
    let listener = bind(options.listen, options.port).await?;
    let address = listener.local_addr().map_err(Error::Serve)?;
    let url = page_url(address);
    if !address.ip().is_loopback() {
        eprintln!("注意: 监听 {address}, 能连到这个地址的人都能打开和操作, 没有登录");
    }
    let operations = Operations::new(session.clone());
    let hub = Hub::new(session, layout, operations.clone());
    tokio::spawn(hub.clone().discover());
    let mut connections = hub.connections();
    let app = Router::new()
        .route("/ws", get(websocket))
        .fallback(get(asset))
        .layer(middleware::from_fn(check_access))
        .with_state(hub);
    let listener = listener.tap_io(|tcp| {
        let _ = socket2::SockRef::from(&*tcp).set_send_buffer_size(SOCKET_SEND_BUFFER);
    });
    let server = tokio::spawn(async move { axum::serve(listener, app).await });

    if Assets::get("index.html").is_none() {
        eprintln!("注意: {NOT_BUILT}");
    }
    let mut window = None;
    if options.open {
        match browser::open(&url) {
            Ok(Some(AppWindow { browser, child })) => {
                eprintln!("查看器: {url} (以 {browser} 独立窗口打开, 关窗即退出)");
                window = Some(child);
            }
            Ok(None) => eprintln!("查看器: {url} (没找到 Chromium 系浏览器, 已在默认浏览器打开; 关掉标签页即退出)"),
            Err(e) => eprintln!("查看器: {url} (打不开浏览器: {e}; 请手动打开)"),
        }
    } else {
        eprintln!("查看器: {url} (Ctrl+C 退出)");
    }

    let mut ever_connected = false;
    let mut child_exited = false;
    // 开始等首个连接而没有自己的窗口可等的时刻: 退回 xdg-open 时为启动时, 否则为子进程退出时
    let mut unwatched_since = (options.open && window.is_none()).then(tokio::time::Instant::now);
    let mut idle_since: Option<tokio::time::Instant> = None;
    let mut ticker = tokio::time::interval(POLL_INTERVAL);
    let mut interrupt = std::pin::pin!(stop_signal());
    let mut interrupted = false;
    loop {
        tokio::select! {
            _ = &mut interrupt => {
                interrupted = true;
                break;
            }
            result = async { window.as_mut().unwrap().wait().await }, if window.is_some() && !child_exited => {
                let _ = result;
                child_exited = true;
                unwatched_since.get_or_insert_with(tokio::time::Instant::now);
            }
            _ = connections.changed() => {}
            _ = ticker.tick() => {}
        }
        if server.is_finished() {
            break;
        }
        if !options.open {
            continue;
        }
        let active = *connections.borrow();
        if active > 0 {
            ever_connected = true;
            idle_since = None;
            continue;
        }
        if !ever_connected {
            if unwatched_since.is_some_and(|since| since.elapsed() >= FIRST_CONNECT_TIMEOUT) {
                eprintln!(
                    "{} 秒内没有页面连上来, 退出 (窗口可能没打开, 或交给了已在运行的浏览器)",
                    FIRST_CONNECT_TIMEOUT.as_secs()
                );
                break;
            }
            continue;
        }
        if child_exited {
            break;
        }
        let since = *idle_since.get_or_insert_with(tokio::time::Instant::now);
        if since.elapsed() >= DISCONNECT_GRACE {
            break;
        }
    }
    operations.shut_down().await;
    // Ctrl+C 时窗口一并关掉. 关窗退出时子进程还在, 说明同一配置目录里另一个查看器的窗口还开着 (浏览器主进程归本进程拉起), 不动它
    if let Some(mut child) = window
        && interrupted
        && !child_exited
    {
        let _ = child.start_kill();
        let _ = child.wait().await;
    }
    if server.is_finished() {
        return match server.await {
            Ok(Err(e)) => Err(Error::Serve(e)),
            _ => Ok(()),
        };
    }
    server.abort();
    Ok(())
}

/// 等到让它退出的信号: Ctrl+C, SIGTERM 或 SIGHUP (后两个默认会直接杀死进程, 来不及取消 goal).
async fn stop_signal() {
    let wait = async |kind| match signal(kind) {
        Ok(mut signal) => drop(signal.recv().await),
        Err(_) => std::future::pending().await,
    };
    tokio::select! {
        _ = tokio::signal::ctrl_c() => {}
        () = wait(SignalKind::terminate()) => {}
        () = wait(SignalKind::hangup()) => {}
    }
}

fn read_layout(path: PathBuf) -> Result<serde_json::Value, Error> {
    let content = std::fs::read(&path).map_err(|e| e.to_string());
    content
        .and_then(|content| serde_json::from_slice(&content).map_err(|e| format!("不是合法的 JSON: {e}")))
        .map_err(|message| Error::Layout { path, message })
}

/// 本机打开页面用的地址: 听全部地址 (0.0.0.0, ::) 时用回环地址
fn page_url(address: SocketAddr) -> String {
    let mut local = address;
    if address.ip().is_unspecified() {
        local.set_ip(if address.is_ipv4() { Ipv4Addr::LOCALHOST.into() } else { Ipv6Addr::LOCALHOST.into() });
    }
    format!("http://{local}/")
}

async fn bind(listen: IpAddr, port: Option<u16>) -> Result<TcpListener, Error> {
    let bind = async |port| {
        let address = SocketAddr::new(listen, port);
        TcpListener::bind(address).await.map_err(|source| Error::Bind { address, source })
    };
    match port {
        Some(port) => bind(port).await,
        None => match bind(DEFAULT_PORT).await {
            Ok(listener) => Ok(listener),
            Err(Error::Bind { source, .. }) if source.kind() == ErrorKind::AddrInUse => bind(0).await,
            Err(error) => Err(error),
        },
    }
}

async fn check_access(headers: HeaderMap, request: Request, next: Next) -> Response {
    // 读不出的头 (非 ASCII) 按空串算, 不放行
    let read = |name| headers.get(name).map(|value| value.to_str().unwrap_or_default());
    if !access::is_allowed(read(header::HOST).unwrap_or_default(), read(header::ORIGIN)) {
        return (StatusCode::FORBIDDEN, FORBIDDEN).into_response();
    }
    next.run(request).await
}

async fn websocket(State(hub): State<Arc<Hub>>, upgrade: WebSocketUpgrade) -> Response {
    upgrade.protocols([SUBPROTOCOL]).on_upgrade(move |socket| hub.serve(socket))
}

/// 嵌入的前端文件; 路径不存在时回 index.html (单页应用)
async fn asset(uri: Uri) -> Response {
    let path = uri.path().trim_start_matches('/');
    let (path, file) = match Assets::get(path) {
        Some(file) if !path.is_empty() => (path, file),
        _ => match Assets::get("index.html") {
            Some(file) => ("index.html", file),
            None => return (StatusCode::NOT_FOUND, NOT_BUILT).into_response(),
        },
    };
    // 带内容 hash 的构建产物可长期缓存, index.html 每次取新的
    let cache = if path.starts_with("assets/") { "public, max-age=31536000, immutable" } else { "no-cache" };
    (
        [(header::CONTENT_TYPE, file.metadata.mimetype().to_owned()), (header::CACHE_CONTROL, cache.to_owned())],
        file.data,
    )
        .into_response()
}
