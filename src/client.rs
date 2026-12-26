//! UI-side IPC client: one request per connection to the daemon pipe
//! (Unix socket off Windows), with an overall timeout, plus
//! `ensure_daemon` which spawns the sibling daemon exe if the pipe
//! doesn't answer.

use crate::ipc::{ApplyKind, FullState, HwAction, Response};
use crate::model::Settings;
use crate::updates::InstalledDriver;
use anyhow::{Context, Result, bail};
use std::io::{BufRead, BufReader, Write};
use std::time::{Duration, Instant};

pub const REQUEST_TIMEOUT: Duration = Duration::from_secs(3);

/// Serialise a request value to the wire line (without newline).
/// Factored out so serialisation is unit-testable without a daemon.
pub fn request_line(value: &serde_json::Value) -> String {
    value.to_string()
}

pub fn get_full_state_request() -> serde_json::Value {
    serde_json::json!({"op": "get_full_state"})
}

pub fn update_settings_request(settings: &Settings, apply: ApplyKind) -> serde_json::Value {
    serde_json::json!({"op": "update_settings", "settings": settings, "apply": apply})
}

pub fn hw_action_request(action: &HwAction) -> serde_json::Value {
    serde_json::json!({"op": "hw_action", "action": action})
}

/// Send one request, return the parsed response. The exchange runs on a
/// helper thread so a wedged daemon/pipe can't hang the UI past
/// `REQUEST_TIMEOUT`.
pub fn send(request: &serde_json::Value) -> Result<Response> {
    let line = request_line(request);
    let (tx, rx) = flume::bounded::<Result<String>>(1);
    std::thread::Builder::new()
        .name("ally-ally-ipc-client".into())
        .spawn(move || {
            let _ = tx.send(exchange(&line));
        })
        .context("spawning IPC client thread")?;
    let text = rx
        .recv_timeout(REQUEST_TIMEOUT)
        .map_err(|_| anyhow::anyhow!("daemon did not answer within {REQUEST_TIMEOUT:?}"))??;
    let response: Response =
        serde_json::from_str(text.trim()).context("parsing daemon response")?;
    if !response.ok {
        bail!(
            "{}",
            response
                .error
                .clone()
                .unwrap_or_else(|| "daemon reported an error".into())
        );
    }
    Ok(response)
}

fn exchange(line: &str) -> Result<String> {
    #[cfg(windows)]
    {
        let mut pipe = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(crate::ipc::PIPE_NAME)
            .context("opening daemon pipe (is ally-ally-daemon running?)")?;
        writeln!(pipe, "{line}").context("writing IPC request")?;
        let mut reader = BufReader::new(pipe);
        let mut response = String::new();
        reader
            .read_line(&mut response)
            .context("reading IPC response")?;
        if response.trim().is_empty() {
            bail!("daemon closed the pipe without answering");
        }
        Ok(response)
    }
    #[cfg(not(windows))]
    {
        use std::os::unix::net::UnixStream;
        let path = crate::ipc::socket_path();
        let stream = UnixStream::connect(&path)
            .with_context(|| format!("connecting to daemon socket {}", path.display()))?;
        let mut writer = stream.try_clone().context("cloning daemon socket")?;
        writeln!(writer, "{line}").context("writing IPC request")?;
        let mut reader = BufReader::new(stream);
        let mut response = String::new();
        reader
            .read_line(&mut response)
            .context("reading IPC response")?;
        if response.trim().is_empty() {
            bail!("daemon closed the socket without answering");
        }
        Ok(response)
    }
}

pub fn get_full_state() -> Result<FullState> {
    let response = send(&get_full_state_request())?;
    response
        .full_state
        .context("daemon response had no full_state")
}

pub fn update_settings(settings: &Settings, apply: ApplyKind) -> Result<Response> {
    send(&update_settings_request(settings, apply))
}

pub fn hw_action(action: &HwAction) -> Result<Response> {
    send(&hw_action_request(action))
}

pub fn get_drivers() -> Result<(Vec<InstalledDriver>, Option<String>)> {
    let response = send(&serde_json::json!({"op": "get_drivers"}))?;
    Ok((response.drivers.unwrap_or_default(), response.mcu_version))
}

pub fn quit_daemon() -> Result<()> {
    send(&serde_json::json!({"op": "quit_daemon"}))?;
    Ok(())
}

pub fn ping() -> Result<()> {
    send(&serde_json::json!({"op": "get_state"}))?;
    Ok(())
}

/// Sibling exe path: same directory as the current exe. In dev builds
/// both bins land in target/debug (or release) side by side; installed,
/// they sit together in %LOCALAPPDATA%\Programs\ally-ally.
pub fn sibling_exe(name: &str) -> Result<std::path::PathBuf> {
    let current = std::env::current_exe().context("finding current exe path")?;
    let dir = current
        .parent()
        .context("current exe has no parent directory")?;
    let file = if cfg!(windows) {
        format!("{name}.exe")
    } else {
        name.to_string()
    };
    Ok(dir.join(file))
}

/// Make sure a daemon answers the pipe; spawn the sibling daemon exe if
/// not, then wait/retry for up to ~5 s. Logs each step.
pub fn ensure_daemon(mock: bool) -> Result<()> {
    match ping() {
        Ok(()) => {
            crate::log!("daemon already running");
            return Ok(());
        }
        Err(e) => crate::log!("daemon not answering ({e:#}); spawning it"),
    }
    let daemon = sibling_exe("ally-ally-daemon")?;
    let mut command = std::process::Command::new(&daemon);
    if mock {
        command.arg("--mock");
    }
    command
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    let child = command
        .spawn()
        .with_context(|| format!("spawning daemon {}", daemon.display()))?;
    crate::log!(
        "spawned daemon pid {} from {}",
        child.id(),
        daemon.display()
    );

    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        match ping() {
            Ok(()) => {
                crate::log!("daemon is answering");
                return Ok(());
            }
            Err(e) => {
                if Instant::now() >= deadline {
                    bail!("daemon did not start answering within 5s (last error: {e:#})");
                }
                std::thread::sleep(Duration::from_millis(100));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn request_serialisation() {
        assert_eq!(
            request_line(&get_full_state_request()),
            r#"{"op":"get_full_state"}"#
        );
        let settings = Settings::default();
        let line = request_line(&update_settings_request(&settings, ApplyKind::Profile));
        let v: serde_json::Value = serde_json::from_str(&line).unwrap();
        assert_eq!(v["op"], "update_settings");
        assert_eq!(v["apply"], "profile");
        assert_eq!(v["settings"]["active_mode"], "Performance");

        let line = request_line(&hw_action_request(&HwAction::Brightness { up: true }));
        assert_eq!(
            line,
            r#"{"op":"hw_action","action":{"kind":"brightness","up":true}}"#
        );
        let line = request_line(&hw_action_request(&HwAction::SetApuVram { gb: None }));
        let v: serde_json::Value = serde_json::from_str(&line).unwrap();
        assert_eq!(v["action"]["kind"], "set_apu_vram");
        assert!(v["action"]["gb"].is_null());
    }

    #[test]
    fn sibling_exe_shape() {
        let path = sibling_exe("ally-ally-daemon").unwrap();
        let name = path.file_name().unwrap().to_string_lossy();
        assert!(name.starts_with("ally-ally-daemon"));
    }
}
