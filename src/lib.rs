//! OpenEyes v1.1.0 — 开源实时看屏幕引擎
//!
//! 纯 Rust 零依赖。自动截图 + 多模态视觉问答 + 桌面智能体决策。
//! 可独立 CLI 运行，也可作为库嵌入 Agentic OS 内核（native 工具）。
//! 仅支持 Windows / Linux 两大桌面平台（不做 macOS）。
//!
//! 架构（全部 std，无第三方 crate）：
//!   json.rs     极简 JSON 值 + 解析器
//!   platform.rs 跨平台命令执行（Windows/Linux）
//!   http.rs     HTTP/1.1(std) + HTTPS(系统curl) + SSRF 防护 + 本地端点放行
//!   screen.rs   原生截屏（区域/全屏/轮询 watch）
//!   vision.rs   多模态视觉问答（OpenAI 兼容 / 本地端点）
//!   engine.rs   决策引擎（短路/双脑/门控/接管/版本/重观察）
//!
//! 环境变量：
//!   AOS_VISION_URL   OpenAI 兼容端点，如 http://127.0.0.1:8080/v1/chat/completions
//!   AOS_VISION_MODEL 模型名（gemma / qwen-vl 等）
//!   AOS_VISION_KEY   可选 API key（仅环境变量，绝不落库）

pub mod json;
pub mod platform;
pub mod http;
pub mod screen;
pub mod vision;
pub mod engine;

pub const VERSION: &str = "1.1.0";
pub const NAME: &str = "OpenEyes";

/// 统一调用入口（op 分发到各模块）
pub fn call(mod_name: &str, args: &json::Json) -> json::Json {
    match mod_name {
        "screen" => screen::call(args),
        "vision" => vision::call(args),
        "engine" => engine::call(args),
        "status" => status(),
        _ => json::Json::Obj({
            let mut m = std::collections::BTreeMap::new();
            m.insert("ok".into(), json::Json::Bool(false));
            m.insert("error".into(), json::Json::Str(format!("未知模块: {}", mod_name)));
            m
        }),
    }
}

pub fn status() -> json::Json {
    let mut m = std::collections::BTreeMap::new();
    m.insert("name".into(), json::Json::Str(NAME.into()));
    m.insert("version".into(), json::Json::Str(VERSION.into()));
    m.insert("license".into(), json::Json::Str("Apache-2.0".into()));
    m.insert("deps".into(), json::Json::Str("std-only".into()));
    m.insert("engine".into(), engine::status());
    m.insert("screen".into(), screen::status());
    m.insert("vision".into(), vision::status());
    json::Json::Obj(m)
}
