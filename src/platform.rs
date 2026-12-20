//! 跨平台系统抽象层。
//! 统一封装 Windows / Linux / macOS 的底层差异，上层能力一次开发全平台运行。
//! 内核零依赖，仅用 std；驱动级键鼠/内核调用通过插件按需加载（见 plugin.rs）。

use std::path::PathBuf;
use std::process::{Command, Output};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Os {
    Windows,
    Linux,
    MacOS,
    Other,
}

pub fn current_os() -> Os {
    #[cfg(target_os = "windows")] { Os::Windows }
    #[cfg(target_os = "linux")]   { Os::Linux }
    #[cfg(target_os = "macos")]   { Os::MacOS }
    #[cfg(not(any(target_os = "windows", target_os = "linux", target_os = "macos")))] { Os::Other }
}

impl Os {
    pub fn name(&self) -> &'static str {
        match self {
            Os::Windows => "windows",
            Os::Linux => "linux",
            Os::MacOS => "macos",
            Os::Other => "other",
        }
    }
    pub fn sep(&self) -> char {
        if *self == Os::Windows { '\\' } else { '/' }
    }
}

///  home 目录（跨平台）
pub fn home_dir() -> PathBuf {
    #[cfg(target_os = "windows")]
    { PathBuf::from(std::env::var("USERPROFILE").unwrap_or_else(|_| "C:\\Users\\Default".into())) }
    #[cfg(not(target_os = "windows"))]
    { PathBuf::from(std::env::var("HOME").unwrap_or_else(|_| "/root".into())) }
}

/// 内核数据目录：~/.aos（跨平台一致）
pub fn kernel_data_dir() -> PathBuf {
    home_dir().join(".aos")
}

/// 统一进程执行（跨平台），带超时外壳由调度器负责。
pub fn exec(program: &str, args: &[&str]) -> std::io::Result<Output> {
    Command::new(program).args(args).output()
}

/// 用系统 shell 执行命令（Windows 用 cmd /C，Unix 用 sh -c）
pub fn shell(command: &str) -> std::io::Result<Output> {
    match current_os() {
        Os::Windows => Command::new("cmd").args(["/C", command]).output(),
        _ => Command::new("sh").args(["-c", command]).output(),
    }
}

/// 平台能力清单（用于 capabilities 上报：核心 vs 需插件）
pub fn capability_manifest() -> Vec<(&'static str, bool)> {
    let native = true;
    match current_os() {
        Os::Windows => vec![
            ("fs", native), ("process", native), ("registry", false),
            ("win32_window", false), ("driver_keyboard", false),
            ("ui_automation", false), ("service", false),
        ],
        Os::Linux => vec![
            ("fs", native), ("process", native), ("procfs", native),
            ("x11_wayland", false), ("driver_keyboard", false),
            ("atspi", false), ("systemd", false),
        ],
        _ => vec![("fs", native), ("process", native)],
    }
}

/// 进程快照：读取系统进程列表（Linux 走 /proc，Windows 走 tasklist 插件钩子）
pub fn list_processes() -> Vec<String> {
    match current_os() {
        Os::Linux => {
            let mut out = Vec::new();
            if let Ok(rd) = std::fs::read_dir("/proc") {
                for e in rd.flatten() {
                    let name = e.file_name().to_string_lossy().to_string();
                    if name.chars().all(|c| c.is_ascii_digit()) {
                        if let Ok(cmd) = std::fs::read_to_string(e.path().join("comm")) {
                            out.push(format!("{}:{}", name, cmd.trim()));
                        }
                    }
                }
            }
            out.sort();
            out
        }
        _ => {
            // 非 Linux：通过插件桥接补齐；内核不内置平台特定实现
            Vec::new()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn os_and_paths() {
        let os = current_os();
        assert!(!os.name().is_empty());
        assert!(kernel_data_dir().components().count() >= 1);
        assert!(capability_manifest().len() >= 2);
    }
    #[test]
    fn shell_works() {
        #[cfg(not(target_os = "windows"))]
        {
            let o = shell("printf platform_ok").unwrap();
            assert_eq!(String::from_utf8_lossy(&o.stdout), "platform_ok");
        }
    }
}
