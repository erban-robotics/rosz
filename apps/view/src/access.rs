//! 请求来源检查: 没有登录, 所以不能让别的网站借用户的浏览器连上来.
//!
//! - `Host` 须是 IP 或 `localhost`, 一切请求都查. 别的网站可以把自己的域名解析到本服务的地址 (DNS rebinding),
//!   这时页面与 WebSocket 同源, 只有 `Host` 看得出来
//! - 带 `Origin` 的 (浏览器的 WebSocket 都带) 须与 `Host` 同源. 浏览器不拦跨源 WebSocket, 只能由服务端查.
//!   不带的是命令行等非浏览器客户端, 放行

use std::net::IpAddr;

use axum::http::uri::Authority;

/// 请求可否放行; `origin` 为没带该头时的 None.
pub fn is_allowed(host: &str, origin: Option<&str>) -> bool {
    let Ok(authority) = host.parse::<Authority>() else { return false };
    let name = authority.host();
    let is_ip = name.trim_start_matches('[').trim_end_matches(']').parse::<IpAddr>().is_ok();
    if !is_ip && !name.eq_ignore_ascii_case("localhost") {
        return false;
    }
    // 去掉协议后即 "地址[:端口]", 与 Host 写法一致 (默认端口两边都省略). 前面有 HTTPS 反向代理时协议不同, 不比
    origin.is_none_or(|origin| origin.split_once("://").is_some_and(|(_, source)| source.eq_ignore_ascii_case(host)))
}
