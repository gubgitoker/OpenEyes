//! 视觉理解（"眼睛"的另一半）——零依赖 std，组 OpenAI 兼容 vision 请求。
//!
//! 职责：把截图(base64) + 文本提示，打包成 OpenAI 兼容 /chat/completions 的
//! image_url 多模态请求，经 http.rs 送到本地或云端视觉端点，
//! 再把模型返回的文字（描述/坐标判断/下一步）解析出来。
//!
//! 边界（如实说明）：
//!   - Rust 只做"抓图 + 组请求 + 解析"，不做图像推理——推理在多模态模型里。
//!   - 协议层 OpenAI 兼容：本地端点走 std http（llama.cpp/Ollama 127.0.0.1），
//!     云端厂商（OpenAI/通义/智谱/DeepSeek 等）走系统 curl 的 https 通道（v1.1.0+）。
//!   - 密钥从 AOS_VISION_KEY 环境变量读取，经 curl stdin 传入，不落盘、不进命令行。
//!   - 这符合"模型只出 JSON、工具结构化"的路线：vision.ask 是原子工具，输入图片+问题，输出文字。

use crate::json::{self, Json};
use crate::{http, screen};
use std::collections::BTreeMap;

/// 默认本地视觉端点（llama.cpp / Ollama 兼容）
fn default_url() -> String {
    std::env::var("AOS_VISION_URL").unwrap_or_else(|_| "http://127.0.0.1:8080/v1/chat/completions".into())
}
fn default_model() -> String {
    std::env::var("AOS_VISION_MODEL").unwrap_or_else(|_| "gemma".into())
}

/// 转义为 JSON 字符串（不含引号），用于手工拼请求体
fn json_escape(s: &str) -> String {
    let mut o = String::with_capacity(s.len() + 8);
    for c in s.chars() {
        match c {
            '"' => o.push_str("\\\""),
            '\\' => o.push_str("\\\\"),
            '\n' => o.push_str("\\n"),
            '\r' => o.push_str("\\r"),
            '\t' => o.push_str("\\t"),
            c if c < ' ' => o.push_str(&format!("\\u{:04x}", c as u32)),
            c => o.push(c),
        }
    }
    o
}

/// 构造 OpenAI 兼容 vision 请求体。
/// content = [ {"type":"text","text":prompt}, {"type":"image_url","image_url":{"url":"data:image/png;base64,..."}} ]
pub fn build_request_body(model: &str, prompt: &str, image_b64: &str, max_tokens: i64) -> String {
    let data_url = if image_b64.starts_with("data:") {
        image_b64.to_string()
    } else {
        format!("data:image/png;base64,{}", image_b64)
    };
    format!(
        "{{\"model\":\"{}\",\"max_tokens\":{},\"messages\":[{{\"role\":\"user\",\"content\":[{{\"type\":\"text\",\"text\":\"{}\"}},{{\"type\":\"image_url\",\"image_url\":{{\"url\":\"{}\"}}}}]}}]}}",
        json_escape(model), max_tokens, json_escape(prompt), json_escape(&data_url)
    )
}

/// 从响应 JSON 里抽取 choices[0].message.content（或 reasoning_content）
pub fn extract_text(body: &Json) -> Option<String> {
    let choices = body.get("choices")?.as_arr()?;
    let first = choices.first()?;
    let msg = first.get("message")?;
    for k in ["content", "reasoning_content", "text"] {
        if let Some(s) = msg.get(k).and_then(|x| x.as_str()) {
            if !s.is_empty() { return Some(s.to_string()); }
        }
    }
    None
}

/// 视觉提问主入口。
/// args: image(路径 或 base64 字符串), prompt, url?, model?, max_tokens?, capture:bool(先截图再问)
pub fn ask(args: &Json) -> Json {
    let prompt = args.str_or("prompt", "描述这张图，指出界面上所有可交互控件及其位置");
    let model_default = default_model();
    let url_default = default_url();
    let model = args.str_or("model", &model_default);
    let url = args.str_or("url", &url_default);
    let max_tokens = args.get("max_tokens").and_then(|x| x.as_f64()).unwrap_or(1024.0) as i64;
    let capture_first = args.get("capture").and_then(|x| x.as_bool()).unwrap_or(false);

    // 取得图片 base64：优先显式传入，其次 capture=true 时先截图
    let image_b64 = if let Some(s) = args.get("image").and_then(|x| x.as_str()) {
        if s.starts_with("data:") {
            s.trim_start_matches("data:image/png;base64,").trim_start_matches("data:image/jpeg;base64,").to_string()
        } else if s.len() > 512 && !s.contains('\\') && !s.contains('\n') && !s.starts_with('/') {
            // 看起来是 base64 串（base64 可含 '/' '+', 但不能以 '/' 开头, 也不含路径分隔符 '\'）
            // 用严格 base64 字符集合校验, 避免把含空格的普通文本误判为图片
            if s.chars().all(|c| c.is_ascii_alphanumeric() || c == '+' || c == '/' || c == '=') {
                s.to_string()
            } else {
                return err("image 既不是有效 base64 也不是可读路径");
            }
        } else {
            // 当作文件路径读取
            match std::fs::read(s) {
                Ok(bytes) => screen::base64_encode(&bytes),
                Err(e) => return err(&format!("读取图片失败: {}", e)),
            }
        }
    } else if capture_first {
        let mut cap_args = BTreeMap::new();
        cap_args.insert("base64".into(), Json::Bool(true));
        if let Some(r) = args.get("region") { cap_args.insert("region".into(), r.clone()); }
        let cap = screen::capture(&Json::Obj(cap_args));
        if cap.get("ok").and_then(|x| x.as_bool()) != Some(true) {
            return err(cap.get("error").and_then(|x| x.as_str()).unwrap_or("截图失败"));
        }
        cap.get("base64").and_then(|x| x.as_str()).unwrap_or("").to_string()
    } else {
        return err("需提供 image(路径/base64) 或设置 capture=true 先截图");
    };

    if image_b64.is_empty() { return err("图片 base64 为空"); }

    let body = build_request_body(&model, prompt, &image_b64, max_tokens);
    let mut headers = BTreeMap::new();
    headers.insert("Content-Type".into(), "application/json".into());
    // 密钥：优先参数 api_key，其次环境变量；经 curl stdin 传入，不落盘、不进命令行
    let key = args.str_or("api_key", "").to_string();
    let key = if key.is_empty() { std::env::var("AOS_VISION_KEY").unwrap_or_default() } else { key };
    if !key.is_empty() {
        headers.insert("Authorization".into(), format!("Bearer {}", key));
    }

    // 按 scheme 自动选通道：本地 http 放行环回(std)；云端 https 走系统 curl(TLS)。
    let is_cloud = url.to_lowercase().starts_with("https://");
    let resp = if is_cloud {
        http::request("POST", &url, &headers, Some(&body))
    } else {
        http::request_local("POST", &url, &headers, Some(&body))
    };
    match resp {
        Ok((status, text)) => {
            let parsed = json::parse(text.trim()).unwrap_or(Json::Str(text.clone()));
            let answer = extract_text(&parsed);
            let mut m = BTreeMap::new();
            m.insert("ok".into(), Json::Bool((200..400).contains(&status)));
            m.insert("status".into(), Json::Num(status as f64));
            m.insert("model".into(), Json::Str(model.to_string()));
            m.insert("endpoint".into(), Json::Str(url.to_string()));
            if let Some(a) = answer {
                m.insert("text".into(), Json::Str(a));
            } else {
                m.insert("text".into(), Json::Str(String::new()));
                m.insert("raw".into(), parsed);
            }
            Json::Obj(m)
        }
        Err(e) => err(&e),
    }
}

fn err(msg: &str) -> Json {
    let mut m = BTreeMap::new();
    m.insert("ok".into(), Json::Bool(false));
    m.insert("error".into(), Json::Str(msg.into()));
    m.insert("backend".into(), Json::Str("rust-std-vision".into()));
    Json::Obj(m)
}

/// 状态探测（不发真实请求）
pub fn status() -> Json {
    let mut m = BTreeMap::new();
    m.insert("ok".into(), Json::Bool(true));
    m.insert("backend".into(), Json::Str("rust-std-vision".into()));
    m.insert("default_url".into(), Json::Str(default_url()));
    m.insert("default_model".into(), Json::Str(default_model()));
    m.insert("https".into(), Json::Str("支持(系统curl TLS)".into()));
    m.insert("channels".into(), Json::Str("local=std-http, cloud=curl-https".into()));
    Json::Obj(m)
}

pub fn call(args: &Json) -> Json {
    match args.str_or("op", "ask") {
        "ask" => ask(args),
        "status" => status(),
        other => err(&format!("unknown-op: {}", other)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::json;

    #[test]
    fn build_request_body_shape() {
        let body = build_request_body("gemma", "描述画面", "QUJD", 512);
        let d = json::parse(&body).unwrap();
        assert_eq!(d.get("model").unwrap().as_str(), Some("gemma"));
        let content = d.get("messages").unwrap().as_arr().unwrap()[0]
            .get("content").unwrap().as_arr().unwrap();
        assert_eq!(content.len(), 2);
        assert_eq!(content[0].get("type").unwrap().as_str(), Some("text"));
        assert_eq!(content[1].get("type").unwrap().as_str(), Some("image_url"));
        let url = content[1].get("image_url").unwrap().get("url").unwrap().as_str().unwrap();
        assert!(url.starts_with("data:image/png;base64,QUJD"));
    }

    #[test]
    fn escape_quotes_and_newlines() {
        assert_eq!(json_escape("a\"b\nc"), "a\\\"b\\nc");
    }

    #[test]
    fn extract_text_from_response() {
        let r = json::parse(r#"{"choices":[{"message":{"content":"一个按钮"}}]}"#).unwrap();
        assert_eq!(extract_text(&r).as_deref(), Some("一个按钮"));
    }

    #[test]
    fn ask_without_image_errors_cleanly() {
        let r = ask(&json::parse(r#"{"prompt":"看屏幕"}"#).unwrap());
        assert_eq!(r.get("ok").unwrap().as_bool(), Some(false));
    }

    #[test]
    fn https_no_longer_degrades() {
        // v1.1.0：云端 https 走 curl，不再返回 degraded=true
        let r = ask(&json::parse(r#"{"image":"data:image/png;base64,QUJD","url":"https://api.openai.com/v1/chat/completions"}"#).unwrap());
        assert_ne!(r.get("degraded").and_then(|x| x.as_bool()), Some(true));
    }
}
