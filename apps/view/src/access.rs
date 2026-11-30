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

#[cfg(test)]
mod tests {
    use super::is_allowed;

    #[test]
    fn browser_pages_from_other_sites_are_rejected() {
        let cases = [
            // 同局域网与本机打开
            ("192.168.1.10:7450", Some("http://192.168.1.10:7450"), true),
            ("localhost:7450", Some("http://localhost:7450"), true),
            ("[::1]:7450", Some("http://[::1]:7450"), true),
            ("192.168.1.10", Some("http://192.168.1.10"), true),
            // 打开页面本身, 非浏览器客户端: 不带 Origin
            ("192.168.1.10:7450", None, true),
            // 别的网站, 同一台机器别的端口上的网页, 沙箱页面
            ("192.168.1.10:7450", Some("http://evil.example"), false),
            ("127.0.0.1:7450", Some("http://127.0.0.1:8000"), false),
            ("127.0.0.1:7450", Some("http://127.0.0.1:7450.evil.example"), false),
            ("127.0.0.1:7450", Some("null"), false),
            // 域名解析到本服务的地址, 同源, 打开页面也不行
            ("evil.example:7450", Some("http://evil.example:7450"), false),
            ("evil.example:7450", None, false),
            ("192.168.1.10.evil.example", None, false),
            ("", None, false),
        ];
        for (host, origin, expected) in cases {
            assert_eq!(is_allowed(host, origin), expected, "Host {host:?}, Origin {origin:?}");
        }
    }
}
