//! 纯 std HTTP/1.1 客户端（零依赖，无 reqwest）。
//!
//! 补齐 v2.0.0 差距：此前 Rust 内核无 HTTP，API 转发全靠 Python 桥接。
//! 本模块用 TcpStream 手写最小 HTTP/1.1，覆盖 http:// 请求；
//! https:// 因 std 无 TLS，返回结构化降级提示（由上层选择桥接或外部 TLS 工具）。
//!
//! 安全：内置 SSRF 防护——拦截环回/私网/链路本地/云元数据地址，默认拒绝。

use crate::json::{self, Json};
use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::time::Duration;

/// 云元数据端点：无论何种策略都必须拦截（凭证窃取高危）
fn is_metadata_host(host: &str) -> bool {
    let h = host.to_lowercase();
    let blocked_names = [
        "169.254.169.254", "metadata.google.internal", "metadata.goog",
        "metadata.azure.com", "100.100.100.200",
    ];
    blocked_names.iter().any(|b| h == *b)
}

/// SSRF 防护：目标主机是否为禁止访问的敏感地址
fn is_blocked_host(host: &str) -> bool {
    let h = host.to_lowercase();
    if is_metadata_host(&h) { return true; }
    // 裸 IP 的私网/环回/链路本地段
    let parts: Vec<u8> = h.split('.').filter_map(|p| p.parse().ok()).collect();
    if parts.len() == 4 {
        let (a, b) = (parts[0], parts[1]);
        if a == 127 || a == 0 || a >= 224 { return true; }         // 环回/保留/组播
        if a == 10 { return true; }                                 // 私网 10/8
        if a == 172 && (16..=31).contains(&b) { return true; }      // 私网 172.16/12
        if a == 192 && b == 168 { return true; }                    // 私网 192.168/16
        if a == 169 && b == 254 { return true; }                    // 链路本地
        if a == 100 && (64..=127).contains(&b) { return true; }     // CGNAT
    }
    false
}

#[derive(Debug)]
struct Url {
    scheme: String,
    host: String,
    port: u16,
    path: String,
}

fn parse_url(url: &str) -> Result<Url, String> { parse_url_ex(url, false) }

/// allow_local=true 时放行环回/私网（供 vision 调本地 llama.cpp/Ollama），
/// 但仍无条件拦截云元数据端点。
fn parse_url_ex(url: &str, allow_local: bool) -> Result<Url, String> {
    let (scheme, rest) = url.split_once("://").ok_or("URL 缺少 scheme")?;
    let scheme = scheme.to_lowercase();
    if scheme != "http" && scheme != "https" {
        return Err(format!("不支持的 scheme: {}", scheme));
    }
    let (authority, path) = match rest.find('/') {
        Some(i) => (&rest[..i], &rest[i..]),
        None => (rest, "/"),
    };
    let (host, port) = if authority.starts_with('[') {
        // IPv6 字面量
        let end = authority.find(']').ok_or("IPv6 地址未闭合")?;
        let h = authority[1..end].to_string();
        let p = authority.get(end + 2..).and_then(|s| s.parse().ok()).unwrap_or(if scheme == "https" { 443 } else { 80 });
        (h, p)
    } else if let Some((h, p)) = authority.rsplit_once(':') {
        if p.chars().all(|c| c.is_ascii_digit()) {
            (h.to_string(), p.parse::<u16>().map_err(|e| e.to_string())?)
        } else {
            (authority.to_string(), if scheme == "https" { 443 } else { 80 })
        }
    } else {
        (authority.to_string(), if scheme == "https" { 443 } else { 80 })
    };
    if host.is_empty() { return Err("URL 缺少 host".into()); }
    if is_metadata_host(&host) {
        return Err(format!("SSRF 拦截：目标地址 {} 是云元数据端点", host));
    }
    if !allow_local && is_blocked_host(&host) {
        return Err(format!("SSRF 拦截：目标地址 {} 属于敏感网段", host));
    }
    Ok(Url { scheme, host, port, path: path.to_string() })
}

/// 执行 HTTP 请求（严格 SSRF：拒绝环回/私网/元数据）。返回 (status, body)
pub fn request(method: &str, url: &str, headers: &BTreeMap<String, String>, body: Option<&str>) -> Result<(u16, String), String> {
    request_ex(method, url, headers, body, false)
}

/// 本地服务专用请求（放行环回/私网，仍拒绝云元数据）。
/// 供 vision.rs 调本地 llama.cpp / Ollama（127.0.0.1:8080）等受信端点。
pub fn request_local(method: &str, url: &str, headers: &BTreeMap<String, String>, body: Option<&str>) -> Result<(u16, String), String> {
    request_ex(method, url, headers, body, true)
}

fn request_ex(method: &str, url: &str, headers: &BTreeMap<String, String>, body: Option<&str>, allow_local: bool) -> Result<(u16, String), String> {
    let u = parse_url_ex(url, allow_local)?;
    if u.scheme == "https" {
        return Err("HTTPS 需 TLS：std 无内置 TLS，请配置外部 TLS 工具或桥接后端".into());
    }
    let method = method.to_uppercase();
    let allowed = ["GET", "POST", "PUT", "DELETE", "PATCH", "HEAD"];
    if !allowed.contains(&method.as_str()) {
        return Err(format!("不支持的 HTTP 方法: {}", method));
    }
    let addr = format!("{}:{}", u.host, u.port);
    let sock = addr.to_socket_addrs().map_err(|e| format!("DNS 解析失败: {}", e))?
        .next().ok_or("无可用地址")?;
    let mut stream = TcpStream::connect_timeout(&sock, Duration::from_secs(5))
        .map_err(|e| format!("连接失败: {}", e))?;
    stream.set_read_timeout(Some(Duration::from_secs(10))).ok();
    stream.set_write_timeout(Some(Duration::from_secs(10))).ok();

    let payload = body.unwrap_or("");
    let mut req = format!(
        "{} {} HTTP/1.1\r\nHost: {}:{}\r\nConnection: close\r\nUser-Agent: aos-kernel/2.0.0\r\n",
        method, u.path, u.host, u.port
    );
    for (k, v) in headers {
        req.push_str(&format!("{}: {}\r\n", k, v));
    }
    if !payload.is_empty() {
        req.push_str(&format!("Content-Length: {}\r\n", payload.len()));
    }
    req.push_str("\r\n");
    req.push_str(payload);
    stream.write_all(req.as_bytes()).map_err(|e| e.to_string())?;
    stream.flush().ok();

    let mut raw = Vec::new();
    stream.read_to_end(&mut raw).map_err(|e| e.to_string())?;
    let text = String::from_utf8_lossy(&raw);
    // 解析状态行
    let status = text.lines().next()
        .and_then(|l| l.split_whitespace().nth(1))
        .and_then(|s| s.parse::<u16>().ok())
        .unwrap_or(0);
    // 分离 header / body（第一个空行）
    let body_text = if let Some(pos) = text.find("\r\n\r\n") {
        text[pos + 4..].to_string()
    } else if let Some(pos) = text.find("\n\n") {
        text[pos + 2..].to_string()
    } else {
        String::new()
    };
    Ok((status, body_text))
}

/// JSON 接口
pub fn call(args: &Json) -> Json {
    let method = args.str_or("method", "GET");
    let url = args.str_or("url", "");
    let body = args.get("body").map(|b| match b {
        Json::Str(s) => s.clone(),
        _ => b.dump(),
    });
    let mut headers = BTreeMap::new();
    if let Some(obj) = args.get("headers").and_then(|x| x.as_obj()) {
        for (k, v) in obj {
            if let Some(s) = v.as_str() { headers.insert(k.clone(), s.to_string()); }
        }
    }
    if body.is_some() && !headers.keys().any(|k| k.eq_ignore_ascii_case("content-type")) {
        headers.insert("Content-Type".into(), "application/json".into());
    }
    match request(method, url, &headers, body.as_deref()) {
        Ok((status, text)) => {
            let parsed = json::parse(text.trim()).unwrap_or(Json::Str(text.clone()));
            let mut m = BTreeMap::new();
            m.insert("ok".into(), Json::Bool((200..400).contains(&status)));
            m.insert("status".into(), Json::Num(status as f64));
            m.insert("body".into(), parsed);
            Json::Obj(m)
        }
        Err(e) => {
            let mut m = BTreeMap::new();
            m.insert("ok".into(), Json::Bool(false));
            m.insert("error".into(), Json::Str(e));
            m.insert("backend".into(), Json::Str("rust-std-http".into()));
            Json::Obj(m)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ssrf_blocked() {
        assert!(is_blocked_host("127.0.0.1"));
        assert!(is_blocked_host("169.254.169.254"));
        assert!(is_blocked_host("10.0.0.5"));
        assert!(is_blocked_host("192.168.1.1"));
        assert!(is_blocked_host("metadata.google.internal"));
        assert!(!is_blocked_host("github.com"));
        assert!(!is_blocked_host("example.com"));
    }

    #[test]
    fn parse_and_guard() {
        let u = parse_url("http://example.com:8080/path?q=1").unwrap();
        assert_eq!(u.host, "example.com");
        assert_eq!(u.port, 8080);
        assert_eq!(u.path, "/path?q=1");
        assert!(parse_url("http://169.254.169.254/latest/meta-data").is_err());
        assert!(parse_url("ftp://example.com").is_err());
    }

    #[test]
    fn https_degrades_cleanly() {
        let args = json::parse(r#"{"method":"GET","url":"https://example.com"}"#).unwrap();
        let r = call(&args);
        assert_eq!(r.get("ok").unwrap().as_bool(), Some(false));
        assert!(r.get("error").unwrap().as_str().unwrap().contains("TLS"));
    }
}
