//! Minimal file logging, same style as the main app:
//! `%LOCALAPPDATA%\ally-ally\logs\installer-YYYY-MM-DD.log` on Windows,
//! `~/.local/state/ally-ally/logs/` elsewhere. Append-per-line under a
//! mutex; everything also goes to stderr.

use std::io::Write;
use std::path::PathBuf;
use std::sync::Mutex;

static LOG_FILE: Mutex<Option<PathBuf>> = Mutex::new(None);

pub fn log_dir() -> PathBuf {
    if let Ok(local) = std::env::var("LOCALAPPDATA") {
        return PathBuf::from(local).join("ally-ally").join("logs");
    }
    if let Ok(home) = std::env::var("HOME") {
        return PathBuf::from(home)
            .join(".local")
            .join("state")
            .join("ally-ally")
            .join("logs");
    }
    PathBuf::from("ally-ally-logs")
}

pub fn init() -> PathBuf {
    let dir = log_dir();
    let _ = std::fs::create_dir_all(&dir);
    let today = chrono::Local::now().format("%Y-%m-%d");
    let path = dir.join(format!("installer-{today}.log"));
    if let Ok(mut slot) = LOG_FILE.lock() {
        *slot = Some(path.clone());
    }

    let default_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        log_line(&format!("PANIC: {info}"));
        default_hook(info);
    }));

    log_line(&format!(
        "ally-ally-installer {} starting (pid {}, args: {:?})",
        env!("CARGO_PKG_VERSION"),
        std::process::id(),
        std::env::args().skip(1).collect::<Vec<_>>()
    ));
    eprintln!("[ally-ally-installer] logging to {}", path.display());
    path
}

pub fn log_line(message: &str) {
    let stamp = chrono::Local::now().format("%Y-%m-%d %H:%M:%S%.3f");
    let line = format!("[{stamp}] {message}");
    eprintln!("{line}");
    if let Ok(slot) = LOG_FILE.lock() {
        if let Some(path) = slot.as_ref() {
            if let Ok(mut file) = std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(path)
            {
                let _ = writeln!(file, "{line}");
            }
        }
    }
}

#[macro_export]
macro_rules! log {
    ($($arg:tt)*) => {
        $crate::log::log_line(&format!($($arg)*))
    };
}
