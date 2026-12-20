//! 屏幕捕获（"眼睛"的一半）——零依赖 std::process 抓屏。
//!
//! 职责：把当前屏幕（或指定区域）抓成 PNG 文件，可选返回 base64 供 vision.rs 送模型。
//! Rust 只负责"看见并取图"，不做图像理解——理解交给多模态模型（vision.rs）。
//!
//! 实现策略（保持内核零依赖，不引 image/scrot crate）：
//!   - Windows：PowerShell + System.Drawing.CopyFromScreen（系统自带 .NET，无第三方）
//!   - Linux ：按优先级 scrot / import(ImageMagick) / gnome-screenshot / xwd
//!   - macOS ：screencapture（系统自带）
//!   - 命令缺失时优雅降级，返回结构化提示，不 panic、不中断主流程。
//!
//! 这些是"被 Rust 调度的系统截图命令"，不是调度者——符合全 Rust 主程序路线。

use crate::json::Json;
use crate::platform;
use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;
use std::process::Command;

/// 数据目录（复用平台约定）
fn data_dir() -> PathBuf { platform::kernel_data_dir() }

fn run(program: &str, args: &[&str]) -> Result<String, String> {
    match Command::new(program).args(args).output() {
        Ok(o) if o.status.success() => Ok(String::from_utf8_lossy(&o.stdout).trim().to_string()),
        Ok(o) => Err(format!("截图命令失败: {} {}", String::from_utf8_lossy(&o.stderr).trim(), o.status)),
        Err(e) => Err(format!("截图命令不可用: {}", e)),
    }
}

fn which_available(cmds: &[&str]) -> Option<String> {
    for c in cmds {
        let ok = match platform::current_os() {
            platform::Os::Windows => Command::new("cmd").args(["/C", &format!("where {}", c)]).output().map(|o| o.status.success()).unwrap_or(false),
            _ => Command::new("sh").args(["-c", &format!("command -v {}", c)]).output().map(|o| o.status.success()).unwrap_or(false),
        };
        if ok { return Some(c.to_string()); }
    }
    None
}

/// 默认截图输出路径
fn default_path() -> PathBuf {
    let d = data_dir();
    let _ = fs::create_dir_all(&d);
    d.join("screen.png")
}

/// 抓取整屏到 PNG 文件，返回文件路径。
fn capture_to(path: &PathBuf, region: Option<(i64, i64, i64, i64)>) -> Result<PathBuf, String> {
    if let Some(parent) = path.parent() { let _ = fs::create_dir_all(parent); }
    let p = path.to_string_lossy().to_string();
    match platform::current_os() {
        platform::Os::Windows => {
            // PowerShell + System.Drawing：支持全屏与区域
            let ps = match region {
                Some((x, y, w, h)) => format!(
                    "Add-Type -AssemblyName System.Drawing;$b=New-Object System.Drawing.Bitmap {w},{h};$g=[System.Drawing.Graphics]::FromImage($b);$g.CopyFromScreen({x},{y},0,0,$b.Size);$b.Save('{p}',[System.Drawing.Imaging.ImageFormat]::Png);$g.Dispose();$b.Dispose()",
                    w=w,h=h,x=x,y=y,p=p.replace('\'',"''")
                ),
                None => format!(
                    "Add-Type -AssemblyName System.Drawing;$b=[System.Windows.Forms.Screen]::PrimaryScreen.Bounds;Add-Type -AssemblyName System.Windows.Forms;$bmp=New-Object System.Drawing.Bitmap $b.Width,$b.Height;$g=[System.Drawing.Graphics]::FromImage($bmp);$g.CopyFromScreen($b.Location,[System.Drawing.Point]::Empty,$b.Size);$bmp.Save('{p}',[System.Drawing.Imaging.ImageFormat]::Png);$g.Dispose();$bmp.Dispose()",
                    p=p.replace('\'',"''")
                ),
            };
            run("powershell", &["-NoProfile", "-Command", &ps])?;
        }
        platform::Os::MacOS => {
            if let Some((x, y, w, h)) = region {
                run("screencapture", &["-x", "-R", &format!("{},{},{},{}", x, y, w, h), &p])?;
            } else {
                run("screencapture", &["-x", &p])?;
            }
        }
        _ => {
            // Linux：优先 scrot，其次 import，其次 gnome-screenshot，最后 xwd
            if let Some(scrot) = which_available(&["scrot"]) {
                if let Some((x, y, w, h)) = region {
                    run(&scrot, &["-a", &format!("{},{},{},{}", x, y, w, h), &p])?;
                } else {
                    run(&scrot, &[&p])?;
                }
            } else if let Some(im) = which_available(&["import"]) {
                if let Some((x, y, w, h)) = region {
                    run(&im, &["-window", "root", "-crop", &format!("{}x{}+{}+{}", w, h, x, y), &p])?;
                } else {
                    run(&im, &["-window", "root", &p])?;
                }
            } else if let Some(gs) = which_available(&["gnome-screenshot"]) {
                run(&gs, &["-f", &p])?;
            } else if let Some(xwd) = which_available(&["xwd"]) {
                // xwd 产出 XWD 格式，需 convert 转 PNG；无 convert 时保存原样并标注
                let raw = p.clone() + ".xwd";
                run(&xwd, &["-root", "-out", &raw])?;
                if which_available(&["convert"]).is_some() {
                    run("convert", &[&raw, &p])?;
                } else {
                    return Ok(PathBuf::from(raw));
                }
            } else {
                return Err("无可用截图工具（需 scrot / ImageMagick import / gnome-screenshot / xwd）".into());
            }
        }
    }
    if !PathBuf::from(&p).exists() {
        return Err(format!("截图命令已执行但未生成文件: {}", p));
    }
    Ok(PathBuf::from(&p))
}

/// 纯 std base64 编码（供 vision 复用）
pub fn base64_encode(data: &[u8]) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity((data.len() + 2) / 3 * 4);
    let mut i = 0;
    while i + 3 <= data.len() {
        let n = ((data[i] as u32) << 16) | ((data[i + 1] as u32) << 8) | (data[i + 2] as u32);
        out.push(T[((n >> 18) & 63) as usize] as char);
        out.push(T[((n >> 12) & 63) as usize] as char);
        out.push(T[((n >> 6) & 63) as usize] as char);
        out.push(T[(n & 63) as usize] as char);
        i += 3;
    }
    let rem = data.len() - i;
    if rem == 1 {
        let n = (data[i] as u32) << 16;
        out.push(T[((n >> 18) & 63) as usize] as char);
        out.push(T[((n >> 12) & 63) as usize] as char);
        out.push_str("==");
    } else if rem == 2 {
        let n = ((data[i] as u32) << 16) | ((data[i + 1] as u32) << 8);
        out.push(T[((n >> 18) & 63) as usize] as char);
        out.push(T[((n >> 12) & 63) as usize] as char);
        out.push(T[((n >> 6) & 63) as usize] as char);
        out.push('=');
    }
    out
}

/// 截图主入口。args: path?, region:[x,y,w,h], base64:bool
pub fn capture(args: &Json) -> Json {
    let path = args.get("path").and_then(|x| x.as_str())
        .map(PathBuf::from).unwrap_or_else(default_path);
    let region = args.get("region").and_then(|x| x.as_arr()).and_then(|a| {
        if a.len() == 4 {
            let v: Vec<i64> = a.iter().filter_map(|x| x.as_f64().map(|n| n as i64)).collect();
            if v.len() == 4 { Some((v[0], v[1], v[2], v[3])) } else { None }
        } else { None }
    });
    let want_b64 = args.get("base64").and_then(|x| x.as_bool()).unwrap_or(false);

    match capture_to(&path, region) {
        Ok(p) => {
            let mut m = BTreeMap::new();
            m.insert("ok".into(), Json::Bool(true));
            m.insert("path".into(), Json::Str(p.to_string_lossy().to_string()));
            m.insert("backend".into(), Json::Str("rust-std-capture".into()));
            if let Ok(meta) = fs::metadata(&p) {
                m.insert("bytes".into(), Json::Num(meta.len() as f64));
            }
            if want_b64 {
                match fs::read(&p) {
                    Ok(bytes) => { m.insert("base64".into(), Json::Str(base64_encode(&bytes))); }
                    Err(e) => { m.insert("base64_error".into(), Json::Str(e.to_string())); }
                }
            }
            Json::Obj(m)
        }
        Err(e) => {
            let mut m = BTreeMap::new();
            m.insert("ok".into(), Json::Bool(false));
            m.insert("error".into(), Json::Str(e));
            m.insert("backend".into(), Json::Str("rust-std-capture".into()));
            Json::Obj(m)
        }
    }
}

/// 实时轮询截图：抓 N 帧，间隔 ms，返回帧路径数组。
/// 供 Rhai "边操作边看" 循环使用（不阻塞主进程，同步抓取 N 帧）。
pub fn watch(args: &Json) -> Json {
    let frames = args.get("frames").and_then(|x| x.as_f64()).unwrap_or(1.0) as usize;
    let interval_ms = args.get("interval_ms").and_then(|x| x.as_f64()).unwrap_or(500.0) as u64;
    let frames = frames.clamp(1, 60);
    let dir = data_dir().join("watch");
    let _ = fs::create_dir_all(&dir);
    let mut paths = Vec::new();
    let mut last_err = None;
    for i in 0..frames {
        if i > 0 { std::thread::sleep(std::time::Duration::from_millis(interval_ms)); }
        let p = dir.join(format!("frame_{}.png", i));
        match capture_to(&p, None) {
            Ok(x) => paths.push(Json::Str(x.to_string_lossy().to_string())),
            Err(e) => { last_err = Some(e); break; }
        }
    }
    let mut m = BTreeMap::new();
    m.insert("ok".into(), Json::Bool(paths.len() == frames));
    m.insert("captured".into(), Json::Num(paths.len() as f64));
    m.insert("frames".into(), Json::Arr(paths));
    if let Some(e) = last_err { m.insert("error".into(), Json::Str(e)); }
    Json::Obj(m)
}

///  capabilities / 健康状态（不真正抓图，供 status 探测）
pub fn status() -> Json {
    let mut m = BTreeMap::new();
    m.insert("ok".into(), Json::Bool(true));
    m.insert("backend".into(), Json::Str("rust-std-capture".into()));
    let tool = match platform::current_os() {
        platform::Os::Windows => "powershell(System.Drawing)",
        platform::Os::MacOS => "screencapture",
        _ => which_available(&["scrot", "import", "gnome-screenshot", "xwd"])
            .map(|s| Box::leak(s.into_boxed_str()) as &'static str)
            .unwrap_or("(无：需安装截图工具)"),
    };
    m.insert("capture_tool".into(), Json::Str(tool.into()));
    Json::Obj(m)
}

pub fn call(args: &Json) -> Json {
    match args.str_or("op", "capture") {
        "capture" => capture(args),
        "watch" => watch(args),
        "status" => status(),
        other => {
            let mut m = BTreeMap::new();
            m.insert("ok".into(), Json::Bool(false));
            m.insert("error".into(), Json::Str(format!("unknown-op: {}", other)));
            Json::Obj(m)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::json;

    #[test]
    fn base64_known_vectors() {
        assert_eq!(base64_encode(b""), "");
        assert_eq!(base64_encode(b"f"), "Zg==");
        assert_eq!(base64_encode(b"fo"), "Zm8=");
        assert_eq!(base64_encode(b"foo"), "Zm9v");
        assert_eq!(base64_encode(b"foob"), "Zm9vYg==");
        assert_eq!(base64_encode(b"fooba"), "Zm9vYmE=");
        assert_eq!(base64_encode(b"foobar"), "Zm9vYmFy");
    }

    #[test]
    fn status_reports_backend() {
        let s = status();
        assert_eq!(s.get("ok").unwrap().as_bool(), Some(true));
        assert_eq!(s.get("backend").unwrap().as_str(), Some("rust-std-capture"));
    }

    #[test]
    fn capture_degrades_cleanly_without_tool() {
        // 无截图工具/无显示环境时也应返回结构化结果，不 panic
        let r = capture(&json::parse(r#"{"base64":false}"#).unwrap());
        assert!(r.get("ok").is_some());
    }
}
