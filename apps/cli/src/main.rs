//! `rosz`: 不装 ROS 查看与采集 ROS 2 话题, 调服务与 action. 终端里为人读格式, 管道或 `--json` 时为结构固定的 JSON.

mod call;
mod collect;
mod format;
mod request;
mod send_goal;
mod snapshot;
mod stats;
mod topics;

use std::io::{IsTerminal, Write};
use std::net::{IpAddr, Ipv4Addr};
use std::path::PathBuf;
use std::process::ExitCode;
use std::time::Duration;

use clap::{Parser, Subcommand};
use rosz_access::{CallError, Error, Registry, Session};
use serde_json::json;

#[derive(Parser)]
#[command(
    name = "rosz",
    version,
    about = "不装 ROS 查看 ROS 2 (rmw_zenoh) 话题, 调服务与 action",
    after_help = "只读: topics, echo, snapshot, stats, collect.\n\
        会写: call, send-goal. 机器人可能因此动起来, 没有确认步骤, 能不能执行由 server 把关.\n\
        view 的页面上能看, 也能发布, 调服务与发 goal, 每次操作在页面上确认.\n\
        退出码: 0 成功; 1 失败; 2 用法错 (参数或 JSON 有错, 请求或 goal 不合定义, 没有类型的定义等), 什么都没发."
)]
struct Cli {
    /// Zenoh router 地址, 如 tcp/192.168.1.10:7447 (未给时取环境变量 ROSZ_ROUTER)
    #[arg(long, global = true)]
    router: Option<String>,
    /// 输出 JSON (stdout 不是终端时自动开启)
    #[arg(long, global = true)]
    json: bool,
    /// ROS domain (未给时取 ROS_DOMAIN_ID, 默认 0)
    #[arg(long, global = true)]
    domain: Option<u32>,
    /// Zenoh 会话级命名空间前缀, 如 NAWA2D11CE21003 (未给时取环境变量 ROSZ_NAMESPACE)
    #[arg(long, global = true)]
    namespace: Option<String>,
    /// 追加 .msg 目录 (内含 <包>/msg/<类型>.msg), 可多次给出
    #[arg(long = "msg-dir", global = true)]
    msg_dirs: Vec<PathBuf>,
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// 列出话题: 名称, 类型, 能否解码, 约 1 秒实测频率
    Topics {
        /// 不测频率 (不订阅任何话题)
        #[arg(long)]
        no_rate: bool,
    },
    /// 打印话题消息; 大数组只显长度与开头几个
    Echo {
        topic: String,
        /// 收到这么多条后退出 (默认一直收)
        #[arg(long, short = 'n')]
        count: Option<usize>,
        /// 等第一条的秒数, 超时报错
        #[arg(long, default_value_t = 5.0)]
        timeout: f64,
    },
    /// 每话题取一条落文件 (彩色 JPEG, 深度 16 位 PNG + 伪彩色预览, 其他 JSON), 输出清单
    Snapshot {
        /// 话题 (默认全部图像话题)
        topics: Vec<String>,
        /// 输出目录 (默认 ./rosz-snapshot-<时刻>)
        #[arg(long)]
        out: Option<PathBuf>,
        /// 每话题等待秒数
        #[arg(long, default_value_t = 3.0)]
        timeout: f64,
    },
    /// 统计一段时间: 频率, 消息大小, 数值字段最小 / 最大 / 均值
    Stats {
        #[arg(required = true)]
        topics: Vec<String>,
        #[arg(long, default_value_t = 3.0)]
        seconds: f64,
    },
    /// 按话题清单录 MCAP (ros2 profile): 还没上线的话题一上线即订上, 到时长或 Ctrl-C 停止并封口, 输出每话题统计
    Collect {
        #[arg(required = true)]
        topics: Vec<String>,
        /// 输出文件 (默认 ./rosz-collect-<时刻>.mcap)
        #[arg(long)]
        out: Option<PathBuf>,
        /// 录这么多秒后停止 (默认直到 Ctrl-C / SIGTERM)
        #[arg(long)]
        seconds: Option<f64>,
        /// chunk 压缩: none, zstd, lz4
        #[arg(long, default_value = "none")]
        compression: rosz_access::Compression,
        /// chunk 大小 (字节)
        #[arg(long, default_value_t = rosz_access::DEFAULT_CHUNK_SIZE)]
        chunk_size: u64,
        /// 每隔这么多秒输出一次统计 (默认只在结束时输出)
        #[arg(long)]
        stats_interval: Option<f64>,
    },
    /// [会写] 调一次服务, 应答打印为一行 JSON. 机器人可能因此动起来
    ///
    /// Ctrl-C 或超时后只是不再等应答, 请求照常处理.
    Call {
        #[command(flatten)]
        target: request::Target,
        /// 从发出到收到应答的最长秒数, 最大 600, 更大按 600
        #[arg(long, default_value = "60", value_parser = request::parse_timeout)]
        timeout: Duration,
    },
    /// [会写] 发 goal 并等到它结束, 逐行打印 feedback, 最后一行为终态与结果 (都是 JSON). 机器人可能因此动起来
    ///
    /// 只有终态为 SUCCEEDED, 且没有超时或被打断时, 退出码才为 0.
    ///
    /// Ctrl-C (SIGINT), SIGTERM, SIGHUP (断开终端, nohup 也挡不住) 与超时都先取消 goal, 再等它结束, 总共最多 8 秒,
    /// 所以总用时可能比 --timeout 多约 10 秒. server 接受取消不等于 goal 已停下, 收到终态才算. 确认不了时 stderr 写明
    /// "取消没有确认, goal 可能仍在执行". 再发一次信号 (0.3 秒内重复的不算) 就不等了, 立即退出.
    ///
    /// 被 SIGKILL 等直接杀死, 崩溃或断网时不会取消, Ctrl-Z 只挂起本进程, goal 都照常执行.
    SendGoal {
        #[command(flatten)]
        target: request::Target,
        /// 从发出到 goal 结束的最长秒数, 超时就取消
        #[arg(long, default_value = "60", value_parser = request::parse_timeout)]
        timeout: Duration,
    },
    /// 查看器: 以浏览器独立窗口打开 (话题树 + 图像面板), 关窗即退出
    View {
        /// 监听地址 (IP). 默认只有本机能打开; 给局域网地址 (0.0.0.0 为全部) 则能连到它的人都能打开和操作. 没有登录
        #[arg(long, default_value_t = IpAddr::V4(Ipv4Addr::LOCALHOST))]
        listen: IpAddr,
        /// 监听端口 (默认 7450, 被占用时随机)
        #[arg(long)]
        port: Option<u16>,
        /// 不拉起浏览器, 只打印地址, 一直运行到 Ctrl+C
        #[arg(long)]
        no_open: bool,
        /// 默认布局文件 (JSON), 只在浏览器首次打开时用, 不覆盖已存的布局. 给了就不再自动挑图像
        #[arg(long)]
        layout: Option<PathBuf>,
    },
}

/// 输出方式
#[derive(Clone, Copy)]
pub struct Output {
    pub json: bool,
}

impl Output {
    pub fn print_json(&self, value: &serde_json::Value) {
        println!("{value}");
    }
}

/// 往 stdout 写一行 JSON 并刷新. 读的一端已关 (如 `| head`) 时丢弃: 不能因此中断正在等的调用.
pub fn print_line(value: &serde_json::Value) {
    let mut stdout = std::io::stdout().lock();
    let _ = writeln!(stdout, "{value}").and_then(|()| stdout.flush());
}

/// 命令行给的东西有错 (参数, JSON, 没有定义的类型等), 同 clap
const USAGE_EXIT_CODE: u8 = 2;

/// 子命令失败: 预期内的错误 (话题不存在, 超时, 连接失败) 统一成 JSON 错误与非零退出码.
pub struct Failure {
    kind: &'static str,
    message: String,
    candidates: Vec<String>,
    is_usage: bool,
}

impl Failure {
    pub fn new(kind: &'static str, message: impl Into<String>) -> Self {
        Failure { kind, message: message.into(), candidates: Vec::new(), is_usage: false }
    }

    pub fn usage(kind: &'static str, message: impl Into<String>) -> Self {
        Failure { is_usage: true, ..Failure::new(kind, message) }
    }

    pub fn with_candidates(self, candidates: Vec<String>) -> Self {
        Failure { candidates, ..self }
    }
}

impl From<Error> for Failure {
    fn from(error: Error) -> Self {
        let kind = match &error {
            Error::NoRouter => "no_router",
            Error::Connect { .. } => "connect",
            Error::UnknownTopic { .. } => "unknown_topic",
            Error::Zenoh(_) => "zenoh",
            Error::InvalidArgument(_) => "invalid_argument",
            Error::Spawn(_) => "spawn",
            Error::UnknownType(_) => "unknown_type",
            Error::Encode(_) => "encode",
            Error::Decode(_) => "decode",
            Error::Call(CallError::ServiceUnavailable(_)) => "service_unavailable",
            Error::Call(CallError::Timeout { .. } | CallError::GoalTimeout { .. }) => "timeout",
            Error::Call(CallError::ServerLost(_)) => "server_lost",
            Error::Call(CallError::GoalRejected(_)) => "goal_rejected",
            Error::Transform(_) => "transform",
        };
        let candidates = match &error {
            Error::UnknownTopic { candidates, .. } => candidates.clone(),
            _ => Vec::new(),
        };
        let is_usage =
            matches!(error, Error::NoRouter | Error::InvalidArgument(_) | Error::UnknownType(_) | Error::Encode(_));
        Failure { kind, message: error.to_string(), candidates, is_usage }
    }
}

pub fn seconds(s: f64) -> Duration {
    Duration::from_secs_f64(s.max(0.0))
}

#[tokio::main(flavor = "multi_thread", worker_threads = 2)]
async fn main() -> ExitCode {
    rosz_access::set_warning_hook(|text| eprintln!("警告: {text}"));
    let cli = Cli::parse();
    let output = Output { json: cli.json || !std::io::stdout().is_terminal() };
    match run(cli, output).await {
        Ok(code) => code,
        Err(failure) => {
            if output.json {
                let error = json!({"kind": failure.kind, "message": failure.message, "candidates": failure.candidates});
                output.print_json(&json!({ "error": error }));
            } else {
                eprintln!("错误: {}", failure.message);
            }
            if failure.is_usage { ExitCode::from(USAGE_EXIT_CODE) } else { ExitCode::FAILURE }
        }
    }
}

async fn run(mut cli: Cli, output: Output) -> Result<ExitCode, Failure> {
    // 请求有错时不必连 router
    let request = match &mut cli.command {
        Command::Call { target, .. } | Command::SendGoal { target, .. } => request::read(target.request.take())?,
        _ => serde_json::Value::Null,
    };
    let mut registry = Registry::builtin();
    for dir in &cli.msg_dirs {
        registry.add_dir(dir).map_err(|e| Failure::usage("msg_dir", e.to_string()))?;
    }
    let session = Session::open_with(
        rosz_access::DEFAULT_NODE_NAME,
        cli.router.as_deref(),
        cli.domain,
        registry,
        None,
        cli.namespace.as_deref(),
    )
    .await?;
    match cli.command {
        Command::Topics { no_rate } => topics::run(&session, output, !no_rate).await,
        Command::Echo { topic, count, timeout } => echo(&session, output, &topic, count, seconds(timeout)).await,
        Command::Snapshot { topics, out, timeout } => {
            snapshot::run(&session, output, topics, out, seconds(timeout)).await
        }
        Command::Stats { topics, seconds: s } => stats::run(&session, output, &topics, seconds(s)).await,
        Command::Collect { topics, out, seconds: s, compression, chunk_size, stats_interval } => {
            let args = collect::Args {
                topics,
                out,
                seconds: s.map(seconds),
                compression,
                chunk_size,
                stats_interval: stats_interval.map(seconds),
            };
            collect::run(&session, output, args).await
        }
        Command::Call { target, timeout } => call::run(&session, &target, &request, timeout).await,
        Command::SendGoal { target, timeout } => send_goal::run(&session, &target, &request, timeout).await,
        Command::View { listen, port, no_open, layout } => {
            rosz_view::run(session, rosz_view::Options { listen, port, open: !no_open, layout })
                .await
                .map(|()| ExitCode::SUCCESS)
                .map_err(|e| Failure::new("view", e.to_string()))
        }
    }
}

async fn echo(
    session: &Session,
    output: Output,
    topic: &str,
    count: Option<usize>,
    timeout: Duration,
) -> Result<ExitCode, Failure> {
    let mut subscription = session.subscribe(&[topic]).await?;
    let mut received = 0;
    while count.is_none_or(|n| received < n) {
        let message = if received == 0 {
            tokio::time::timeout(timeout, subscription.recv())
                .await
                .map_err(|_| Failure::new("timeout", format!("{} 秒内没收到 {topic} 的消息", timeout.as_secs_f64())))?
        } else {
            subscription.recv().await
        };
        let Some(message) = message else { break };
        received += 1;
        if output.json {
            output.print_json(&format::message_json(&message));
        } else {
            if received > 1 {
                println!("---");
            }
            print!("{}", format::message_text(&message));
        }
    }
    Ok(ExitCode::SUCCESS)
}
