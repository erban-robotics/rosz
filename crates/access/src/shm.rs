//! SHM 握手不兼容 ([zenoh#2883](https://github.com/eclipse-zenoh/zenoh/pull/2883)) 的诊断.
//!
//! zenoh 1.10.0 / 1.10.1 的 router (如 rmw_zenoh_cpp 0.2.13 的 rmw_zenohd) 开着 SHM 且与 rosz 共享 /dev/shm 时,
//! 单方面认定链路用 SHM, 大载荷只发描述符; rosz (zenoh 1.9.0) 认定没协商成, 把描述符原样当载荷.
//! 这里只诊断不规避: 建会话时查 router ([`check_router`]), 收到坏载荷时认出描述符 ([`check_payload`], [`explain`]).

use std::collections::HashSet;
use std::path::Path;
use std::sync::{LazyLock, Mutex, OnceLock};
use std::time::Duration;

use rosz_decode::DecodeError;
use zenoh::Wait as _;

/// 握手不兼容的 zenoh 版本
const MISMATCHED_VERSIONS: [&str; 2] = ["1.10.0", "1.10.1"];
/// 查 router admin space 的超时: 在后台查, 不拖慢建会话; 没开 admin space 时立即无应答
const ADMIN_TIMEOUT: Duration = Duration::from_secs(5);
const WORKAROUND: &str =
    "换用其他版本的 router (如 zenohd 1.7.2), 或在 router 配置里关 SHM (transport/shared_memory/enabled: false)";

static WARNING_HOOK: OnceLock<fn(&str)> = OnceLock::new();
/// 已告警过的 router, 段与没收下的 TF 变换, 每个只告警一次 (坏数据会一直来)
static WARNED: LazyLock<Mutex<HashSet<String>>> = LazyLock::new(Mutex::default);

/// 设置本进程诊断告警的去处, 只有首次设置生效; 没设为 `tracing` 记 warn.
/// 每次在单独的线程里调用, 可以阻塞 (如等 Python GIL).
pub fn set_warning_hook(hook: fn(&str)) {
    let _ = WARNING_HOOK.set(hook);
}

/// 告警一次: `key` 已告警过则不再告警.
pub(crate) fn warn_once(key: String, text: String) {
    if !WARNED.lock().unwrap_or_else(|e| e.into_inner()).insert(key) {
        return;
    }
    match WARNING_HOOK.get() {
        // 在 zenoh 接收线程里, 不能等 hook
        Some(hook) => {
            let hook = *hook;
            let _ = std::thread::Builder::new().name("rosz-warning".into()).spawn(move || hook(&text));
        }
        None => tracing::warn!("{text}"),
    }
}

/// 后台查所连 router 的 admin space: 版本不兼容, 且它认为与本会话的链路用了 SHM 时告警.
/// 只看版本会误报: rmw_zenohd 默认配置同是 1.10.1, 但关着 SHM. router 没开 admin space 则查不到, 留给 [`check_payload`].
pub(crate) fn check_router(session: &zenoh::Session) {
    let own_zid = session.zid().to_string();
    for router in session.info().routers_zid().wait() {
        let own_zid = own_zid.clone();
        let on_reply = move |reply: zenoh::query::Reply| {
            let Ok(sample) = reply.result() else { return };
            let Ok(info) = serde_json::from_slice::<serde_json::Value>(&sample.payload().to_bytes()) else { return };
            // 形如 "v1.10.1-598098b69ca0... built with rustc ..."
            let version = info["version"].as_str().unwrap_or_default().trim_start_matches('v');
            let version = version.split(['-', ' ']).next().unwrap_or_default();
            let uses_shm = info["sessions"].as_array().is_some_and(|sessions| {
                sessions.iter().any(|s| s["peer"].as_str() == Some(own_zid.as_str()) && s["shm"] == true)
            });
            if MISMATCHED_VERSIONS.contains(&version) && uses_shm {
                let text = format!(
                    "router (zenoh {version}) 与本端的 SHM 握手不兼容 (zenoh#2883), 大消息会收成坏载荷: {WORKAROUND}"
                );
                warn_once(format!("router {router}"), text);
            }
        };
        // 查不了就不查: 只是提前告警
        let _ = session.get(format!("@/{router}/router")).timeout(ADMIN_TIMEOUT).callback(on_reply).wait();
    }
}

/// 载荷是 SHM 描述符而本端没映射该段时告警 (每段一次). `source` 为话题或服务名.
pub(crate) fn check_payload(payload: &[u8], source: &str) -> bool {
    let Some(segment) = descriptor_segment(payload).filter(|id| is_unmapped_segment(*id)) else { return false };
    warn_once(format!("segment {segment}"), format!("{source}: {}", DecodeError::ShmDescriptor));
    true
}

/// 解码失败的原因: 载荷其实是 SHM 描述符时换成 [`DecodeError::ShmDescriptor`] 并告警, 否则原样返回.
pub(crate) fn explain(error: DecodeError, payload: &[u8], source: &str) -> DecodeError {
    if check_payload(payload, source) { DecodeError::ShmDescriptor } else { error }
}

/// 载荷开头形如 zenoh 的 `ShmBufInfo` 时, 其元数据段 id. 布局为四个变长整数 (LEB128):
/// data_len (非 0), 段 id (u16), 槽位 (u16), generation (u32).
///
/// 只看开头: 大消息分成几片, 载荷是几个描述符相接, 末片小于 SHM 阈值时还接着原始数据.
/// data_len 非 0 即首字节非 0, 而 CDR 封装头首字节总是 0, 所以正常消息在第一步就排除.
fn descriptor_segment(payload: &[u8]) -> Option<u16> {
    let mut rest = payload;
    if *rest.first()? == 0 {
        return None;
    }
    read_varint(&mut rest)?;
    let segment = read_varint(&mut rest)?.try_into().ok()?;
    u16::try_from(read_varint(&mut rest)?).ok()?;
    u32::try_from(read_varint(&mut rest)?).ok()?;
    Some(segment)
}

fn read_varint(rest: &mut &[u8]) -> Option<u64> {
    let mut value = 0;
    for shift in (0..64).step_by(7) {
        let (&byte, tail) = rest.split_first()?;
        *rest = tail;
        value |= u64::from(byte & 0x7f) << shift;
        if byte & 0x80 == 0 {
            return Some(value);
        }
    }
    None
}

/// 段文件在 /dev/shm 里 (描述符形状的普通坏载荷碰不上现存的段), 而本进程没映射它 (映射了说明 SHM 正常, 是别的问题).
/// 只在 Linux 上有 /dev/shm 与 /proc, 其他系统认不出, 一律为 false.
fn is_unmapped_segment(id: u16) -> bool {
    let path = format!("/dev/shm/{id}.zenoh");
    Path::new(&path).exists() && std::fs::read_to_string("/proc/self/maps").is_ok_and(|maps| !maps.contains(&path))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 坏的是载荷本身而不是 SHM: 仍报原来的错误.
    #[test]
    fn ordinary_bad_payload_keeps_its_error() {
        // 真实描述符的字节, 但段 43295 的文件已不在; 以及普通文本
        let lookalike = [0xcd, 0xff, 0x02, 0x9f, 0xd2, 0x02, 0x00, 0x00];
        for payload in [&lookalike[..], b"plain text"] {
            let error = DecodeError::Encapsulation(payload[0], payload[1]);
            assert_eq!(explain(error, payload, "/topic"), DecodeError::Encapsulation(payload[0], payload[1]));
        }
    }
}
