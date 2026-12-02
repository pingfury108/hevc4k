//! 诊断日志：`HEVC4K_LOG=1` 时追加到 `%TEMP%\hevc4k.log`。
//!
//! 不解码路径的 MFT 跑在播放器进程里，没有控制台；写文件是唯一能看到
//! 内部状态的途径。默认关闭，避免影响正常用户。

use std::sync::OnceLock;
use std::time::{SystemTime, UNIX_EPOCH};

fn log_path() -> Option<&'static std::path::PathBuf> {
    static PATH: OnceLock<Option<std::path::PathBuf>> = OnceLock::new();
    PATH.get_or_init(|| {
        if std::env::var_os("HEVC4K_LOG").is_none() {
            return None;
        }
        let tmp = std::env::var_os("TEMP")
            .or_else(|| std::env::var_os("TMP"))
            .unwrap_or_else(|| "C:\\Windows\\Temp".into());
        let mut p = std::path::PathBuf::from(tmp);
        p.push("hevc4k.log");
        Some(p)
    })
    .as_ref()
}

pub fn enabled() -> bool {
    log_path().is_some()
}

pub fn write_line(msg: &str) {
    use std::io::Write;
    let Some(path) = log_path() else { return };
    let ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);
    if let Ok(mut f) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
    {
        let _ = writeln!(f, "[{ms}] {msg}");
    }
}

#[macro_export]
macro_rules! hlog {
    ($($arg:tt)*) => {
        $crate::log::write_line(&format!($($arg)*))
    };
}
