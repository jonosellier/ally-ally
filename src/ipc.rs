//! Local IPC for the Xbox Game Bar quick-settings widget.
//!
//! The widget is a sandboxed UWP app; the daemon is unpackaged Win32.
//! They meet at a named pipe, `\\.\pipe\LOCAL\ally-ally` (the `LOCAL\`
//! prefix is required for pipes a packaged app may open), speaking
//! newline-delimited JSON, one request per connection:
//!
//! ```json
//! {"op":"get_state"}
//! {"op":"set_perf_mode","mode":"Turbo"}
//! {"op":"set_tdp","spl":25}
//! {"op":"set_refresh","hz":120}
//! {"op":"set_controller_mode","mode":"Gamepad"}
//! {"op":"set_battery_limit","percent":80}
//! {"op":"open_app"}
//! ```
//!
//! Every response is `{"ok":true,"state":{...}}` or
//! `{"ok":false,"error":"..."}`. The protocol types and handler are
//! platform-independent and unit-tested; only the pipe transport is
//! Windows-specific.

use crate::app_state::{effective_controller_mode, save_settings};
use crate::hw::Hardware;
use crate::model::{ControllerMode, PerfMode, PowerLimits, RefreshMode, Settings};
use serde::{Deserialize, Serialize};
use std::sync::{Arc, Mutex};

pub const PIPE_NAME: &str = r"\\.\pipe\LOCAL\ally-ally";

#[derive(Debug, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum Request {
    GetState,
    SetPerfMode { mode: PerfMode },
    SetTdp { spl: u8 },
    SetRefresh { hz: u32 },
    SetControllerMode { mode: ControllerMode },
    SetBatteryLimit { percent: u8 },
    OpenApp,
}

#[derive(Debug, Serialize)]
pub struct StateSnapshot {
    pub model: String,
    pub mode: PerfMode,
    pub spl: u8,
    pub sppt: u8,
    pub fppt: u8,
    pub custom_limits: bool,
    pub refresh_hz: u32,
    pub controller_mode: ControllerMode,
    pub battery_limit: u8,
    pub battery_percent: Option<u8>,
    pub on_ac: bool,
    pub cpu_temp_c: Option<f32>,
    pub gpu_temp_c: Option<f32>,
}

#[derive(Debug, Serialize)]
struct Response {
    ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    state: Option<StateSnapshot>,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<String>,
}

fn snapshot(settings: &Settings, hw: &Arc<Mutex<dyn Hardware>>) -> StateSnapshot {
    let profile = settings.profile(settings.active_mode);
    let (sensors, display, model) = {
        let mut h = hw.lock().unwrap();
        (
            h.sensors().unwrap_or_default(),
            h.display_info().unwrap_or_default(),
            h.system_info().model.label(),
        )
    };
    StateSnapshot {
        model,
        mode: settings.active_mode,
        spl: profile.limits.spl,
        sppt: profile.limits.sppt,
        fppt: profile.limits.fppt,
        custom_limits: profile.apply_power_limits,
        refresh_hz: display.refresh_hz,
        controller_mode: settings.controller_mode,
        battery_limit: settings.battery_limit,
        battery_percent: sensors.battery_percent,
        on_ac: sensors.on_ac,
        cpu_temp_c: sensors.cpu_temp_c,
        gpu_temp_c: sensors.gpu_temp_c,
    }
}

/// Handle one JSON request line, returning the JSON response line.
/// Mutations apply to hardware immediately and persist to config, exactly
/// like edits in the fullscreen UI.
pub fn handle_request(
    line: &str,
    settings: &Arc<Mutex<Settings>>,
    hw: &Arc<Mutex<dyn Hardware>>,
    open_tx: &flume::Sender<()>,
) -> String {
    let response = match serde_json::from_str::<Request>(line.trim()) {
        Ok(request) => match apply_request(request, settings, hw, open_tx) {
            Ok(()) => Response {
                ok: true,
                state: Some(snapshot(&settings.lock().unwrap(), hw)),
                error: None,
            },
            Err(e) => Response {
                ok: false,
                state: None,
                error: Some(format!("{e:#}")),
            },
        },
        Err(e) => Response {
            ok: false,
            state: None,
            error: Some(format!("bad request: {e}")),
        },
    };
    serde_json::to_string(&response)
        .unwrap_or_else(|_| r#"{"ok":false,"error":"response serialisation failed"}"#.to_string())
}

fn apply_request(
    request: Request,
    settings: &Arc<Mutex<Settings>>,
    hw: &Arc<Mutex<dyn Hardware>>,
    open_tx: &flume::Sender<()>,
) -> anyhow::Result<()> {
    match request {
        Request::GetState => Ok(()),
        Request::OpenApp => {
            let _ = open_tx.send(());
            Ok(())
        }
        Request::SetPerfMode { mode } => {
            let mut s = settings.lock().unwrap();
            s.active_mode = mode;
            let profile = s.profile(mode);
            hw.lock().unwrap().apply_profile(mode, &profile)?;
            save(&s)
        }
        Request::SetTdp { spl } => {
            let mut s = settings.lock().unwrap();
            let mode = s.active_mode;
            let profile = s.profile_mut(mode);
            // Keep the boost offsets the profile already had.
            let sppt_offset = profile.limits.sppt.saturating_sub(profile.limits.spl);
            let fppt_offset = profile.limits.fppt.saturating_sub(profile.limits.spl);
            profile.limits = PowerLimits::new(
                spl,
                spl.saturating_add(sppt_offset),
                spl.saturating_add(fppt_offset),
            );
            profile.apply_power_limits = true;
            let profile = profile.clone();
            hw.lock().unwrap().apply_profile(mode, &profile)?;
            save(&s)
        }
        Request::SetRefresh { hz } => {
            let mut s = settings.lock().unwrap();
            s.refresh = if hz <= 60 {
                RefreshMode::Hz60
            } else {
                RefreshMode::Hz120
            };
            hw.lock().unwrap().set_refresh_hz(hz)?;
            save(&s)
        }
        Request::SetControllerMode { mode } => {
            let mut s = settings.lock().unwrap();
            s.controller_mode = mode;
            let effective = effective_controller_mode(hw, &s);
            hw.lock().unwrap().apply_controller(&s, effective)?;
            save(&s)
        }
        Request::SetBatteryLimit { percent } => {
            let mut s = settings.lock().unwrap();
            s.battery_limit = percent.clamp(40, 100);
            let percent = s.battery_limit;
            hw.lock().unwrap().set_battery_limit(percent)?;
            save(&s)
        }
    }
}

fn save(settings: &Settings) -> anyhow::Result<()> {
    match save_settings(settings) {
        Some(warning) => anyhow::bail!(warning),
        None => Ok(()),
    }
}

/// Start the IPC server thread. Windows: named pipe. Elsewhere: no-op
/// (the widget only exists on Windows; the handler is still unit-tested).
pub fn spawn_ipc_server(
    settings: Arc<Mutex<Settings>>,
    hw: Arc<Mutex<dyn Hardware>>,
    open_tx: flume::Sender<()>,
) {
    #[cfg(windows)]
    windows_pipe::spawn(settings, hw, open_tx);
    #[cfg(not(windows))]
    {
        let _ = (settings, hw, open_tx);
        eprintln!("[mock] IPC pipe server not available off Windows");
    }
}

#[cfg(windows)]
mod windows_pipe {
    use super::*;
    use std::os::windows::ffi::OsStrExt;
    use windows::Win32::Foundation::{CloseHandle, HANDLE, INVALID_HANDLE_VALUE};
    use windows::Win32::Security::Authorization::ConvertStringSecurityDescriptorToSecurityDescriptorW;
    use windows::Win32::Security::{PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES};
    use windows::Win32::Storage::FileSystem::{
        FlushFileBuffers, PIPE_ACCESS_DUPLEX, ReadFile, WriteFile,
    };
    use windows::Win32::System::Pipes::{
        ConnectNamedPipe, CreateNamedPipeW, DisconnectNamedPipe, PIPE_READMODE_BYTE,
        PIPE_TYPE_BYTE, PIPE_WAIT,
    };
    use windows::core::PCWSTR;

    /// HANDLE isn't Send in the windows crate; pipe handles are safe to
    /// move between threads as long as ownership is exclusive.
    struct SendHandle(HANDLE);
    // SAFETY: see above; the wrapper is only constructed when ownership of
    // the pipe instance transfers to the connection thread.
    unsafe impl Send for SendHandle {}

    fn wide(s: &str) -> Vec<u16> {
        std::ffi::OsStr::new(s)
            .encode_wide()
            .chain(Some(0))
            .collect()
    }

    pub fn spawn(
        settings: Arc<Mutex<Settings>>,
        hw: Arc<Mutex<dyn Hardware>>,
        open_tx: flume::Sender<()>,
    ) {
        std::thread::Builder::new()
            .name("ally-ally-ipc".into())
            .spawn(move || {
                loop {
                    match create_pipe_instance() {
                        Ok(pipe) => {
                            // SAFETY: pipe is a valid named-pipe handle from
                            // CreateNamedPipeW; ConnectNamedPipe blocks until a
                            // client connects (or errors if one already has).
                            let connected = unsafe { ConnectNamedPipe(pipe, None) };
                            // SAFETY: GetLastError has no preconditions.
                            let already = unsafe { windows::Win32::Foundation::GetLastError() }
                                == windows::Win32::Foundation::ERROR_PIPE_CONNECTED;
                            if connected.is_ok() || already {
                                let (settings, hw, open_tx) =
                                    (settings.clone(), hw.clone(), open_tx.clone());
                                // SAFETY: pipe handles are kernel objects usable
                                // from any thread; ownership moves to the
                                // connection thread, which closes it.
                                let pipe = SendHandle(pipe);
                                std::thread::spawn(move || {
                                    // Bind whole wrapper first so the closure
                                    // captures SendHandle, not the raw HANDLE.
                                    let pipe = pipe;
                                    serve_connection(pipe.0, &settings, &hw, &open_tx);
                                });
                            } else {
                                // SAFETY: closing our own handle.
                                unsafe {
                                    let _ = CloseHandle(pipe);
                                }
                                std::thread::sleep(std::time::Duration::from_millis(250));
                            }
                        }
                        Err(e) => {
                            crate::log!("IPC pipe create failed: {e:#}; retrying");
                            std::thread::sleep(std::time::Duration::from_secs(2));
                        }
                    }
                }
            })
            .expect("spawning IPC thread");
    }

    fn create_pipe_instance() -> anyhow::Result<HANDLE> {
        // DACL: Everyone + ALL APPLICATION PACKAGES (the sandboxed widget)
        // may read/write. This is a local-only pipe; the protocol only
        // exposes ally-ally's own settings, which any local user could
        // change via the config file anyway.
        let sddl = wide("D:(A;;GRGW;;;WD)(A;;GRGW;;;AC)");
        let mut descriptor = PSECURITY_DESCRIPTOR::default();
        // SAFETY: sddl is a valid NUL-terminated wide string; descriptor
        // receives a LocalAlloc'd security descriptor we free below.
        unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                PCWSTR(sddl.as_ptr()),
                1, // SDDL_REVISION_1
                &mut descriptor,
                None,
            )
            .map_err(|e| anyhow::anyhow!("building pipe security descriptor: {e}"))?;
        }
        let attributes = SECURITY_ATTRIBUTES {
            nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: descriptor.0,
            bInheritHandle: false.into(),
        };
        let name = wide(PIPE_NAME);
        // SAFETY: name/attributes valid for the call; the descriptor is
        // copied by CreateNamedPipeW, so freeing ours afterwards is fine.
        let pipe = unsafe {
            CreateNamedPipeW(
                PCWSTR(name.as_ptr()),
                PIPE_ACCESS_DUPLEX,
                PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT,
                4,     // max instances
                65536, // out buffer
                65536, // in buffer
                0,     // default timeout
                Some(&attributes),
            )
        };
        // SAFETY: descriptor was allocated by the Convert call above.
        unsafe {
            let _ = windows::Win32::Foundation::LocalFree(Some(
                windows::Win32::Foundation::HLOCAL(descriptor.0),
            ));
        }
        if pipe == INVALID_HANDLE_VALUE {
            anyhow::bail!(
                "CreateNamedPipeW({PIPE_NAME}) failed: {}",
                std::io::Error::last_os_error()
            );
        }
        Ok(pipe)
    }

    fn serve_connection(
        pipe: HANDLE,
        settings: &Arc<Mutex<Settings>>,
        hw: &Arc<Mutex<dyn Hardware>>,
        open_tx: &flume::Sender<()>,
    ) {
        let mut buf = Vec::with_capacity(4096);
        let mut chunk = [0u8; 4096];
        loop {
            let mut read = 0u32;
            // SAFETY: pipe is our connected instance; chunk/read valid.
            let ok = unsafe { ReadFile(pipe, Some(&mut chunk), Some(&mut read), None) };
            if ok.is_err() || read == 0 {
                break;
            }
            buf.extend_from_slice(&chunk[..read as usize]);
            if buf.contains(&b'\n') || buf.len() > 65536 {
                break;
            }
        }
        if !buf.is_empty() {
            let line = String::from_utf8_lossy(&buf);
            crate::log!("IPC request: {}", line.trim());
            let mut response = handle_request(&line, settings, hw, open_tx);
            response.push('\n');
            let mut written = 0u32;
            // SAFETY: pipe valid; response buffer valid for the call.
            unsafe {
                let _ = WriteFile(pipe, Some(response.as_bytes()), Some(&mut written), None);
                // DisconnectNamedPipe discards unread data; flush so the
                // client actually receives the response first.
                let _ = FlushFileBuffers(pipe);
            }
        }
        // SAFETY: closing our own pipe instance after disconnecting.
        unsafe {
            let _ = DisconnectNamedPipe(pipe);
            let _ = CloseHandle(pipe);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hw::mock::MockHardware;

    fn setup() -> (
        Arc<Mutex<Settings>>,
        Arc<Mutex<dyn Hardware>>,
        flume::Sender<()>,
        flume::Receiver<()>,
    ) {
        let (open_tx, open_rx) = flume::unbounded();
        (
            Arc::new(Mutex::new(Settings::default())),
            Arc::new(Mutex::new(MockHardware::new())),
            open_tx,
            open_rx,
        )
    }

    #[test]
    fn get_state_and_set_tdp() {
        let (settings, hw, open_tx, _open_rx) = setup();
        let resp = handle_request(r#"{"op":"get_state"}"#, &settings, &hw, &open_tx);
        let v: serde_json::Value = serde_json::from_str(&resp).unwrap();
        assert_eq!(v["ok"], true);
        assert_eq!(v["state"]["mode"], "Performance");

        let resp = handle_request(r#"{"op":"set_tdp","spl":25}"#, &settings, &hw, &open_tx);
        let v: serde_json::Value = serde_json::from_str(&resp).unwrap();
        assert_eq!(v["state"]["spl"], 25);
        assert_eq!(v["state"]["custom_limits"], true);
        // Boost offsets preserved (stock Performance 15/20/25 -> +5/+10).
        assert_eq!(v["state"]["sppt"], 30);
        assert_eq!(v["state"]["fppt"], 35);
    }

    #[test]
    fn open_app_and_bad_request() {
        let (settings, hw, open_tx, open_rx) = setup();
        let resp = handle_request(r#"{"op":"open_app"}"#, &settings, &hw, &open_tx);
        assert!(resp.contains("\"ok\":true"));
        assert!(open_rx.try_recv().is_ok());
        let resp = handle_request("not json", &settings, &hw, &open_tx);
        assert!(resp.contains("\"ok\":false"));
    }
}
