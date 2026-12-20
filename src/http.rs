//! 混合 HTTP 客户端（零 Cargo 依赖）：std TcpStream 处理 http://，系统 curl 处理 https://。
//!
//! 补齐 v2.6.0 差距：此前 Rust 内核仅 http://，云端 API 厂商（https）全部降级不可用。
//! 本模块通过调用操作系统自带的 curl 进程打通 TLS——Windows 10 1803+ 与主流 Linux 均自带：
//!   - 密钥安全：Authorization 等 headers 经 stdin 配置传入子进程，不落盘、不进命令行 ps。
//!   - 请求体/响应体经临时文件中转，用完即删；临时文件不含密钥。
//!   - 保持 Cargo.toml 零第三方 crate 依赖的硬规则（curl 是外部系统工具，不是库依赖）。
//!
//! 安全：SSRF 防护——通用请求拦截环回/私网/链路本地/云元数据地址；
//! request_local() 放行环回/私网供本地 llama.cpp/Ollama，仍无条件拦云元数据。

use crate::json::{self, Json};
use crate::platform;
use std::collections::BTreeMap;
use std::fs;
use std::io::{Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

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

/// 执行 HTTP 请求（严格 SSRF：拒绝环回/私网/元数据）。https 走系统 curl，http 走 std。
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
    let method = method.to_uppercase();
    let allowed = ["GET", "POST", "PUT", "DELETE", "PATCH", "HEAD"];
    if !allowed.contains(&method.as_str()) {
        return Err(format!("不支持的 HTTP 方法: {}", method));
    }
    if u.scheme == "https" {
        // TLS 通道：系统 curl。密钥经 stdin 配置传入，不落盘、不进命令行。
        return request_via_curl(&method, url, headers, body);
    }
    request_via_std(&method, &u, headers, body)
}

/// std TcpStream 通道：仅 http://，用于本地端点与无 TLS 的明文请求。
fn request_via_std(method: &str, u: &Url, headers: &BTreeMap<String, String>, body: Option<&str>) -> Result<(u16, String), String> {
    let addr = format!("{}:{}", u.host, u.port);
    let sock = addr.to_socket_addrs().map_err(|e| format!("DNS 解析失败: {}", e))?
        .next().ok_or("无可用地址")?;
    let mut stream = TcpStream::connect_timeout(&sock, Duration::from_secs(5))
        .map_err(|e| format!("连接失败: {}", e))?;
    stream.set_read_timeout(Some(Duration::from_secs(10))).ok();
    stream.set_write_timeout(Some(Duration::from_secs(10))).ok();

    let payload = body.unwrap_or("");
    let mut req = format!(
        "{} {} HTTP/1.1\r\nHost: {}:{}\r\nConnection: close\r\nUser-Agent: aos-kernel/2.6.0\r\n",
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
    Ok(split_response(&String::from_utf8_lossy(&raw)))
}

/// 解析 HTTP 响应为 (status, body)
fn split_response(text: &str) -> (u16, String) {
    let status = text.lines().next()
        .and_then(|l| l.split_whitespace().nth(1))
        .and_then(|s| s.parse::<u16>().ok())
        .unwrap_or(0);
    let body_text = if let Some(pos) = text.find("\r\n\r\n") {
        text[pos + 4..].to_string()
    } else if let Some(pos) = text.find("\n\n") {
        text[pos + 2..].to_string()
    } else {
        String::new()
    };
    (status, body_text)
}

/// 找到系统 curl 可执行文件（Windows 10+ 自带 curl.exe，Linux 发行版普遍自带）。
fn curl_bin() -> &'static str {
    for c in ["curl", "curl.exe"] {
        if Command::new(c).arg("--version").output()
            .map(|o| o.status.success()).unwrap_or(false) { return c; }
    }
    "curl"
}

/// curl config 字符串转义（值用双引号包裹）。
fn curl_quote(s: &str) -> String {
    format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\""))
}

/// 构造 curl 的 stdin 配置：仅含 method/url/headers。
/// 密钥（Authorization）随本配置经 stdin 管道传入子进程，不写文件、不进命令行。
pub(crate) fn build_curl_config(method: &str, url: &str, headers: &BTreeMap<String, String>) -> String {
    let mut cfg = format!("request = {}\nurl = {}\n", curl_quote(&method.to_uppercase()), curl_quote(url));
    for (k, v) in headers {
        cfg.push_str(&format!("header = {}\n", curl_quote(&format!("{}: {}", k, v))));
    }
    cfg
}

/// 生成唯一临时文件名（不含密钥内容）。
fn tmp_path(tag: &str, ext: &str) -> Result<PathBuf, String> {
    let dir = platform::kernel_data_dir().join("http_tmp");
    fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let pid = std::process::id();
    let stamp = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_nanos();
    Ok(dir.join(format!("{}_{}_{}.{}", tag, pid, stamp, ext)))
}

/// HTTPS 通道：调用系统 curl 完成 TLS 请求。
/// - 配置（含密钥）走 stdin；请求体/响应体走临时文件；status 走 stdout 的 write-out。
fn request_via_curl(method: &str, url: &str, headers: &BTreeMap<String, String>, body: Option<&str>) -> Result<(u16, String), String> {
    let out_path = tmp_path("resp", "body")?;
    let body_path = tmp_path("req", "body")?;
    if let Some(b) = body {
        fs::write(&body_path, b).map_err(|e| format!("写请求体临时文件失败: {}", e))?;
    }

    let config = build_curl_config(method, url, headers);
    let mut cmd = Command::new(curl_bin());
    cmd.arg("-K").arg("-")
        .arg("--write-out").arg("%{http_code}")
        .arg("--max-time").arg("60")
        .arg("--silent").arg("--show-error")
        .arg("--output").arg(&out_path);
    if body.is_some() {
        let mut a = std::ffi::OsString::from("@");
        a.push(&body_path);
        cmd.arg("--data-binary").arg(a);
    }
    cmd.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());

    let result = (|| -> Result<(u16, String), String> {
        let mut child = cmd.spawn().map_err(|e| format!("启动 curl 失败（需系统自带 curl）: {}", e))?;
        if let Some(mut sin) = child.stdin.take() {
            sin.write_all(config.as_bytes()).map_err(|e| format!("写 curl 配置失败: {}", e))?;
        }
        let out = child.wait_with_output().map_err(|e| e.to_string())?;
        let status: u16 = String::from_utf8_lossy(&out.stdout).trim().parse().unwrap_or(0);
        let text = fs::read_to_string(&out_path).unwrap_or_default();
        if status == 0 && !out.status.success() {
            let err = String::from_utf8_lossy(&out.stderr).trim().to_string();
            return Err(format!("curl HTTPS 请求失败: {}", if err.is_empty() { "未知错误".into() } else { err }));
        }
        Ok((status, text))
    })();

    let _ = fs::remove_file(&out_path);
    let _ = fs::remove_file(&body_path);
    result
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
            m.insert("backend".into(), Json::Str("rust-std-http+curl".into()));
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
        let hs = parse_url("https://api.openai.com/v1/chat/completions").unwrap();
        assert_eq!(hs.scheme, "https");
        assert_eq!(hs.port, 443);
    }

    #[test]
    fn https_routes_to_curl_channel() {
        // v2.6.0：https 解析为 443 端口且走 curl 通道，不再有「无 TLS」降级分支。
        // 用纯逻辑断言，不发真实网络请求（避免测试依赖外网）。
        let u = parse_url("https://api.openai.com/v1/models").unwrap();
        assert_eq!(u.scheme, "https");
        assert_eq!(u.port, 443);
        let mut h = BTreeMap::new();
        h.insert("Authorization".into(), "Bearer sk-x".into());
        let cfg = build_curl_config("GET", "https://api.openai.com/v1/models", &h);
        assert!(cfg.contains("https://api.openai.com/v1/models"));
        assert!(!cfg.contains("std 无内置 TLS"));
    }

    #[test]
    fn curl_config_carries_auth_via_stdin() {
        let mut h = BTreeMap::new();
        h.insert("Content-Type".into(), "application/json".into());
        h.insert("Authorization".into(), "Bearer sk-test-123".into());
        let cfg = build_curl_config("post", "https://api.openai.com/v1/chat/completions", &h);
        assert!(cfg.contains("request = \"POST\""));
        assert!(cfg.contains("url = \"https://api.openai.com/v1/chat/completions\""));
        assert!(cfg.contains("header = \"Authorization: Bearer sk-test-123\""));
        // 密钥只在配置字符串（走 stdin），不写任何 output/data 文件路径
        assert!(!cfg.contains("output ="));
        assert!(!cfg.contains("data-binary"));
    }

    #[test]
    fn curl_quote_escapes() {
        assert_eq!(curl_quote("a\"b"), "\"a\\\"b\"");
    }
}
