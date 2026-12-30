//! 绑定内网网卡的 peer 模式: 同网段对端直连本会话 (同机大消息走共享内存 SHM), 配合会话级 `namespace` 隔离多车.
//!
//! 监听与连 router 都绑指定网卡, 且 `gossip.multihop: false`, 所以经 router gossip 广播出来的地址
//! 只包含本机与目标内网地址; 启用 `autoconnect: { peer: ["peer"] }` 与 `autoconnect_strategy: { peer: { peer: "always" } }`,
//! 让两个同样启用 `peer_interface` 的 rosz 会话以及 rmw_zenoh / hiroz 都能稳定建立直连. 条件不满足一律报错, 不退回别的模式.

use std::env;
use std::time::Duration;

use zenoh::Wait as _;
use zenoh::config::{EndPoint, WhatAmI};
use zenoh::sample::SampleKind;

use crate::PEER_INTERFACE_ENV;
use crate::shm::warn_once;
use crate::transport::WeakTransport;

/// 建会话时最多等这么久连上 router, 毫秒. 同机或同网段正常只要几毫秒, 留给 router 刚启动的情况
const ROUTER_TIMEOUT_MS: u32 = 5000;
/// 连上 router 后再等这么久: peer 的话题要等它经 gossip 得知本会话, 连进来才看得到, 而这没有完成信号.
/// 本机实测晚几毫秒, 取 zenoh 等待发现的默认值
pub(crate) const DISCOVERY_WAIT: Duration = Duration::from_millis(500);
/// 查询默认时限, 毫秒. 同 rmw_zenoh 的默认会话配置; rosz 自己的查询都另给时限
const QUERY_TIMEOUT_MS: u32 = 600_000;

/// 网卡名: 参数优先, 其次环境变量 `ROSZ_PEER_INTERFACE`. 没有或为空即用 client, 所以参数给空串可以不理会环境变量.
pub(crate) fn resolve_interface(interface: Option<&str>) -> Option<String> {
    let from_env = env::var(PEER_INTERFACE_ENV).ok();
    interface.or(from_env.as_deref()).filter(|name| !name.is_empty()).map(Into::into)
}

/// 会话配置. `router` 为 `tcp/host:port`.
pub(crate) fn config(router: &str, interface: &str, shared_memory: bool) -> Result<zenoh::Config, zenoh::Error> {
    let mut listen: EndPoint = "tcp/0.0.0.0:0".parse()?;
    let mut router: EndPoint = router.parse()?;
    for endpoint in [&mut listen, &mut router] {
        endpoint.config_mut().insert("iface", interface)?;
    }
    let mut config = zenoh::Config::default();
    for (key, value) in [
        ("mode", "\"peer\"".into()),
        ("queries_default_timeout", QUERY_TIMEOUT_MS.to_string()),
        ("listen/endpoints", serde_json::to_string(&[listen.to_string()])?),
        ("connect/endpoints", serde_json::to_string(&[router.to_string()])?),
        // peer 在后台连 router, 到时没连上也不报错, 由 check_opened 查
        ("scouting/delay", ROUTER_TIMEOUT_MS.to_string()),
        ("scouting/multicast/enabled", "false".into()),
        ("scouting/gossip/enabled", "true".into()),
        ("scouting/gossip/multihop", "false".into()),
        ("scouting/gossip/autoconnect", "{ peer: [\"peer\"] }".into()),
        ("scouting/gossip/autoconnect_strategy", "{ peer: { peer: \"always\" } }".into()),
        ("transport/shared_memory/enabled", shared_memory.to_string()),
    ] {
        config.insert_json5(key, &value)?;
    }
    Ok(config)
}

/// 能不能用 SHM: 进程的 memlock 须不限. 不然告警 (每进程一次), 改走 TCP.
///
/// 收端锁不住共享内存段时, zenoh 1.9 会直接丢掉消息, 不报错也没有日志, 而链路仍显示已协商 SHM.
pub(crate) fn can_use_shared_memory() -> bool {
    let limits = std::fs::read_to_string("/proc/self/limits").unwrap_or_default();
    // 软上限, 硬上限, 单位
    let limit = limits.lines().find_map(|line| line.strip_prefix("Max locked memory")?.split_whitespace().next());
    if limit == Some("unlimited") {
        return true;
    }
    let text = format!(
        "memlock 上限为 {} (字节), 不是 unlimited: 已关共享内存, 改走 TCP. 要用共享内存就放开上限 (如 docker --ulimit memlock=-1)",
        limit.unwrap_or("未知")
    );
    warn_once("memlock".into(), text);
    false
}

/// 会话建好后的检查: 监听地址为空说明网卡没启用或没有 IPv4, 再看连上 router 没有.
pub(crate) fn check_opened(session: &zenoh::Session, interface: &str) -> Result<(), zenoh::Error> {
    if session.info().locators().wait().is_empty() {
        // zenoh 在进程里只查一次网卡地址
        return Err(format!("网卡 {interface} 没启用或没有 IPv4; 配好后要重启进程").into());
    }
    if session.info().routers_zid().wait().next().is_none() {
        return Err(format!("{ROUTER_TIMEOUT_MS} ms 内没有经网卡 {interface} 连上 router").into());
    }
    Ok(())
}

/// 同机的 peer 连入而没协商成 SHM 时告警 (每个 peer 一次). 协商成了也不证明收得到消息, 见 [`can_use_shared_memory`].
pub(crate) fn warn_without_shared_memory(
    session: &zenoh::Session,
    transport: WeakTransport,
) -> Result<(), zenoh::Error> {
    let on_link = move |event: zenoh::session::LinkEvent| {
        let (kind, link) = (event.kind(), event.link().clone());
        let host = |address: &str| address.rsplit_once(':').map(|(host, _)| host.to_owned());
        let remote = host(link.dst().address().as_str());
        // 同机时两端是同一个地址
        if kind != SampleKind::Put || remote.is_none() || remote != host(link.src().address().as_str()) {
            return;
        }
        // 回调在 zenoh 建立连接的线程里, 不在里面查会话
        let transport = transport.clone();
        let check = move || {
            let Some(transport) = transport.upgrade() else { return };
            let mut transports = transport.node().session().info().transports().wait();
            let without_shm =
                |t: &zenoh::session::Transport| t.zid() == link.zid() && t.whatami() == WhatAmI::Peer && !t.is_shm();
            if transports.any(|t| without_shm(&t)) {
                let text = format!(
                    "同机的 peer {} ({}) 没协商成共享内存, 与它之间走 TCP: 检查两端是否开了共享内存, \
                     是否同一用户, 是否共用 /dev/shm",
                    link.zid(),
                    link.dst()
                );
                warn_once(format!("peer {}", link.zid()), text);
            }
        };
        let _ = std::thread::Builder::new().name("rosz-peer-check".into()).spawn(check);
    };
    session.info().link_events_listener().history(true).callback(on_link).background().wait()
}
