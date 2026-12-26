//! Minimal file logging: `%LOCALAPPDATA%\ally-ally\logs\ally-ally-YYYY-MM-DD.log`
//! on Windows, `~/.local/state/ally-ally/logs/` elsewhere. One file per day,
//! kept for a week. Everything also goes to stderr so terminal launches
//! still show it live.
//!
//! Deliberately dependency-free: a global mutex + append-per-line. Log
//! volume is tiny (startup, errors, state changes), so no buffering games.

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

/// Create today's log file, prune files older than a week, install a panic
/// hook that records panics, and write the startup banner. Returns the log
/// file path (also printed to stderr).
pub fn init() -> PathBuf {
    init_named("ally-ally")
}

/// Like [`init`] but with a distinct file prefix, so the daemon and UI
/// (separate processes) don't interleave in one file:
/// `ally-ally-daemon-YYYY-MM-DD.log` vs `ally-ally-YYYY-MM-DD.log`.
pub fn init_named(prefix: &str) -> PathBuf {
    let dir = log_dir();
    let _ = std::fs::create_dir_all(&dir);
    prune_old_logs(&dir);
    let today = chrono::Local::now().format("%Y-%m-%d");
    let path = dir.join(format!("{prefix}-{today}.log"));
    if let Ok(mut slot) = LOG_FILE.lock() {
        *slot = Some(path.clone());
    }

    let default_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        log_line(&format!("PANIC: {info}"));
        default_hook(info);
    }));

    log_line(&format!(
        "{prefix} {} starting (pid {}, args: {:?})",
        env!("CARGO_PKG_VERSION"),
        std::process::id(),
        std::env::args().skip(1).collect::<Vec<_>>()
    ));
    eprintln!("[ally-ally] logging to {}", path.display());
    path
}

fn prune_old_logs(dir: &std::path::Path) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let cutoff = std::time::SystemTime::now() - std::time::Duration::from_secs(7 * 24 * 3600);
    for entry in entries.flatten() {
        let path = entry.path();
        let is_log = path
            .file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|n| n.starts_with("ally-ally-") && n.ends_with(".log"));
        if !is_log {
            continue;
        }
        if let Ok(modified) = entry.metadata().and_then(|m| m.modified()) {
            if modified < cutoff {
                let _ = std::fs::remove_file(&path);
            }
        }
    }
}

pub fn log_line(message: &str) {
    let timestamp = chrono::Local::now().format("%Y-%m-%d %H:%M:%S%.3f");
    let line = format!("[{timestamp}] {message}");
    eprintln!("{line}");
    let path = match LOG_FILE.lock() {
        Ok(slot) => slot.clone(),
        Err(poisoned) => poisoned.into_inner().clone(),
    };
    if let Some(path) = path {
        if let Ok(mut file) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&path)
        {
            let _ = writeln!(file, "{line}");
        }
    }
}

#[macro_export]
macro_rules! log {
    ($($arg:tt)*) => {
        $crate::log::log_line(&format!($($arg)*))
    };
}
