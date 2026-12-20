//! OpenEyes CLI — 开源实时看屏幕引擎命令行入口
use openeyes::{json, screen, vision, engine, NAME, VERSION};

fn usage() {
    eprintln!("{} v{} — 开源实时看屏幕引擎", NAME, VERSION);
    eprintln!("用法:");
    eprintln!("  openeyes status                          查看能力状态");
    eprintln!("  openeyes capture '<json>'                截图 (op=capture/watch/status)");
    eprintln!("  openeyes ask '<json>'                    视觉问答 (capture=true,prompt=...)");
    eprintln!("  openeyes engine '<json>'                 决策引擎 (op=shortcut/parse/plan/decide/observe/gate/...)");
    eprintln!("  openeyes serve                           stdio JSON 服务 (每行 {{mod,args}})");
    eprintln!("环境变量:");
    eprintln!("  AOS_VISION_URL / AOS_VISION_MODEL / AOS_VISION_KEY(可选)");
}

fn arg_json(args: &[String], idx: usize, default: &str) -> json::Json {
    let raw = args.get(idx).map(|s| s.as_str()).unwrap_or(default);
    match json::parse(raw) {
        Ok(v) => v,
        Err(e) => { eprintln!("参数 JSON 解析失败: {}\n原始: {}", e, raw); std::process::exit(1); }
    }
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let cmd = args.get(1).map(|s| s.as_str()).unwrap_or("status");
    match cmd {
        "status" => println!("{}", openeyes::status().dump()),
        "capture" => {
            let a = arg_json(&args, 2, r#"{"op":"capture"}"#);
            println!("{}", screen::call(&a).dump());
        },
        "ask" => {
            let a = arg_json(&args, 2, r#"{"op":"status"}"#);
            println!("{}", vision::call(&a).dump());
        },
        "engine" => {
            let a = arg_json(&args, 2, r#"{"op":"status"}"#);
            println!("{}", engine::call(&a).dump());
        },
        "serve" => serve(),
        "-h" | "--help" | "help" => usage(),
        "--version" | "-V" => println!("{} {}", NAME, VERSION),
        other => { eprintln!("未知命令: {}", other); usage(); std::process::exit(1); }
    }
}

/// stdio JSON 服务：每行一个 {"mod":"screen|vision|engine|status","args":{...}}
fn serve() {
    use std::io::{BufRead, Write};
    eprintln!("[openeyes serve] ready"); // banner 走 stderr，不污染 stdout JSONL
    let stdin = std::io::stdin();
    let stdout = std::io::stdout();
    let mut out = stdout.lock();
    for line in stdin.lock().lines() {
        let line = match line { Ok(l) => l, Err(_) => break };
        if line.trim().is_empty() { continue; }
        let resp = match json::parse(&line) {
            Ok(v) => {
                let m = v.str_or("mod", "status");
                let a = v.get("args").cloned().unwrap_or(json::Json::Obj(Default::default()));
                openeyes::call(m, &a)
            },
            Err(e) => json::Json::Obj({
                let mut x = std::collections::BTreeMap::new();
                x.insert("ok".into(), json::Json::Bool(false));
                x.insert("error".into(), json::Json::Str(e));
                x
            }),
        };
        let _ = writeln!(out, "{}", resp.dump());
        let _ = out.flush();
    }
}
