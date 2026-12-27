//! Local IPC between the ally-ally daemon and its clients: the Xbox Game
//! Bar quick-settings widget (sandboxed UWP) and the fullscreen GPUI UI.
//!
//! They meet at a named pipe, `\\.\pipe\ally-ally`, speaking
//! newline-delimited JSON, one request per connection. Off Windows (dev /
//! mock) the same protocol runs over a Unix domain socket.
//!
//! Widget ops (byte-compatible with the pre-split protocol — the widget
//! needs no changes):
//! ```json
//! {"op":"get_state"}
//! {"op":"set_perf_mode","mode":"Turbo"}
//! {"op":"set_tdp","spl":25}
//! {"op":"set_refresh","hz":120}
//! {"op":"set_controller_mode","mode":"Gamepad"}
//! {"op":"set_battery_limit","percent":80}
//! {"op":"open_app"}
//! ```
//! UI-client ops:
//! ```json
//! {"op":"get_full_state"}
//! {"op":"update_settings","settings":{...},"apply":"profile"}
//! {"op":"hw_action","action":{"kind":"brightness","up":true}}
//! {"op":"get_drivers"}
//! {"op":"quit_daemon"}
//! ```
//!
//! Every response is `{"ok":true,"state":{...}}` (widget snapshot, always
//! present on success) plus, for UI ops, `full_state` / `drivers` /
//! `warnings` as applicable; or `{"ok":false,"error":"..."}`.

use crate::app_state::{DaemonShared, apply_kind, effective_controller_mode, save_settings};
use crate::hw::{Hardware, ServiceState};
use crate::model::{
    ControllerMode, DisplayInfo, PerfMode, PowerLimits, RefreshMode, Sensors, Settings, SystemInfo,
};
use crate::updates::InstalledDriver;
use serde::{Deserialize, Serialize};
use std::sync::{Arc, Mutex};

/// Unqualified pipe name: from a packaged app, `\\.\pipe\LOCAL\name`
/// is rewritten into the package's private namespace, so a widget
/// client can never see an unpackaged server's LOCAL pipe. The DACL
/// (Everyone + ALL APPLICATION PACKAGES + widget package SID) is what
/// grants the AppContainer access to the unqualified pipe.
pub const PIPE_NAME: &str = r"\\.\pipe\ally-ally";

/// Unix-socket path used off Windows (dev/mock only).
#[cfg(not(windows))]
pub fn socket_path() -> std::path::PathBuf {
    if let Ok(runtime) = std::env::var("XDG_RUNTIME_DIR") {
        if !runtime.is_empty() {
            return std::path::PathBuf::from(runtime).join("ally-ally.sock");
        }
    }
    std::env::temp_dir().join(format!(
        "ally-ally-{}.sock",
        std::env::var("USER").unwrap_or_else(|_| "user".into())
    ))
}

/// Which hardware call follows a settings mutation from the UI. Mirrors
/// the per-row apply the UI used to do in-process.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ApplyKind {
    None,
    Profile,
    Controller,
    Rgb,
    BatteryLimit,
    Refresh,
    Resolution,
}

/// Direct hardware actions the UI triggers that aren't settings edits.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum HwAction {
    Brightness {
        up: bool,
    },
    /// Write 100% to the EC once without changing the saved limit.
    ChargeFullOnce,
    SetAsusServicesStopped {
        stopped: bool,
    },
    /// Register/remove daemon autostart (Run key -> daemon exe).
    SetAutostart {
        on: bool,
    },
    SetApuVram {
        gb: Option<u8>,
    },
    SetBootSound {
        on: bool,
    },
    SetStatusLed {
        on: bool,
    },
}

#[derive(Debug, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum Request {
    // Widget ops (unchanged wire format).
    GetState,
    SetPerfMode {
        mode: PerfMode,
    },
    SetTdp {
        spl: u8,
    },
    SetRefresh {
        hz: u32,
    },
    SetControllerMode {
        mode: ControllerMode,
    },
    SetBatteryLimit {
        percent: u8,
    },
    OpenApp,
    // UI-client ops.
    GetFullState,
    UpdateSettings {
        settings: Box<Settings>,
        apply: ApplyKind,
    },
    HwAction {
        action: HwAction,
    },
    GetDrivers,
    QuitDaemon,
}

/// Widget quick-settings snapshot. Field set is frozen: the shipped
/// widget parses exactly these names.
#[derive(Debug, Serialize, Deserialize)]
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

/// Everything the UI client renders from. `warnings` are drained from the
/// daemon queue (startup/OEM/resume messages) on each fetch.
#[derive(Debug, Serialize, Deserialize)]
pub struct FullState {
    pub settings: Settings,
    pub system: SystemInfo,
    pub sensors: Sensors,
    pub display: Option<DisplayInfo>,
    pub services: Vec<ServiceState>,
    pub services_error: Option<String>,
    pub warnings: Vec<String>,
    pub mock: bool,
    pub config_path: String,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct Response {
    pub ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub state: Option<StateSnapshot>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub full_state: Option<FullState>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub drivers: Option<Vec<InstalledDriver>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mcu_version: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

impl Response {
    fn error(message: String) -> Self {
        Response {
            ok: false,
            state: None,
            full_state: None,
            drivers: None,
            mcu_version: None,
            warnings: Vec::new(),
            error: Some(message),
        }
    }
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

fn full_state(shared: &DaemonShared, drain_warnings: bool) -> FullState {
    let settings = shared.settings.lock().unwrap().clone();
    let (system, sensors, display, services, services_error) = match shared.hw.lock() {
        Ok(mut h) => {
            let system = h.system_info();
            let sensors = h.sensors().unwrap_or_default();
            let display = h.display_info().ok();
            let (services, services_error) = match h.asus_services() {
                Ok(list) => (list, None),
                Err(e) => (Vec::new(), Some(format!("{e:#}"))),
            };
            (system, sensors, display, services, services_error)
        }
        Err(_) => (
            SystemInfo::default(),
            Sensors::default(),
            None,
            Vec::new(),
            Some("hardware lock poisoned".into()),
        ),
    };
    FullState {
        settings,
        system,
        sensors,
        display,
        services,
        services_error,
        warnings: if drain_warnings {
            shared.drain_warnings()
        } else {
            Vec::new()
        },
        mock: shared.mock,
        config_path: crate::config::config_path().display().to_string(),
    }
}

/// Handle one JSON request line, returning the JSON response line.
/// Mutations apply to hardware immediately and persist to config, exactly
/// like edits in the fullscreen UI did in-process.
pub fn handle_request(line: &str, shared: &DaemonShared) -> String {
    let response = match serde_json::from_str::<Request>(line.trim()) {
        Ok(request) => {
            crate::log!("IPC op: {}", op_name(&request));
            apply_request(request, shared)
        }
        Err(e) => Response::error(format!("bad request: {e}")),
    };
    serde_json::to_string(&response)
        .unwrap_or_else(|_| r#"{"ok":false,"error":"response serialisation failed"}"#.to_string())
}

fn op_name(request: &Request) -> &'static str {
    match request {
        Request::GetState => "get_state",
        Request::SetPerfMode { .. } => "set_perf_mode",
        Request::SetTdp { .. } => "set_tdp",
        Request::SetRefresh { .. } => "set_refresh",
        Request::SetControllerMode { .. } => "set_controller_mode",
        Request::SetBatteryLimit { .. } => "set_battery_limit",
        Request::OpenApp => "open_app",
        Request::GetFullState => "get_full_state",
        Request::UpdateSettings { .. } => "update_settings",
        Request::HwAction { .. } => "hw_action",
        Request::GetDrivers => "get_drivers",
        Request::QuitDaemon => "quit_daemon",
    }
}

fn ok_response(shared: &DaemonShared) -> Response {
    Response {
        ok: true,
        state: Some(snapshot(&shared.settings.lock().unwrap(), &shared.hw)),
        full_state: None,
        drivers: None,
        mcu_version: None,
        warnings: Vec::new(),
        error: None,
    }
}

fn apply_request(request: Request, shared: &DaemonShared) -> Response {
    let settings = &shared.settings;
    let hw = &shared.hw;
    // Widget mutations keep their original semantics: apply, persist, and
    // a persistence failure is an error response.
    let widget_result: Option<anyhow::Result<()>> = match &request {
        Request::GetState => Some(Ok(())),
        Request::OpenApp => Some(crate::daemon::spawn_ui(shared.mock)),
        Request::SetPerfMode { mode } => {
            let mode = *mode;
            let mut s = settings.lock().unwrap();
            s.active_mode = mode;
            let profile = s.profile(mode);
            Some(
                hw.lock()
                    .unwrap()
                    .apply_profile(mode, &profile)
                    .and_then(|()| save(&s)),
            )
        }
        Request::SetTdp { spl } => {
            let spl = *spl;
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
            Some(
                hw.lock()
                    .unwrap()
                    .apply_profile(mode, &profile)
                    .and_then(|()| save(&s)),
            )
        }
        Request::SetRefresh { hz } => {
            let hz = *hz;
            let mut s = settings.lock().unwrap();
            s.refresh = if hz <= 60 {
                RefreshMode::Hz60
            } else {
                RefreshMode::Hz120
            };
            Some(
                hw.lock()
                    .unwrap()
                    .set_refresh_hz(hz)
                    .and_then(|()| save(&s)),
            )
        }
        Request::SetControllerMode { mode } => {
            let mode = *mode;
            let mut s = settings.lock().unwrap();
            s.controller_mode = mode;
            let effective = effective_controller_mode(hw, &s);
            Some(
                hw.lock()
                    .unwrap()
                    .apply_controller(&s, effective)
                    .and_then(|()| save(&s)),
            )
        }
        Request::SetBatteryLimit { percent } => {
            let mut s = settings.lock().unwrap();
            s.battery_limit = (*percent).clamp(40, 100);
            let percent = s.battery_limit;
            Some(
                hw.lock()
                    .unwrap()
                    .set_battery_limit(percent)
                    .and_then(|()| save(&s)),
            )
        }
        _ => None,
    };
    if let Some(result) = widget_result {
        return match result {
            Ok(()) => ok_response(shared),
            Err(e) => Response::error(format!("{e:#}")),
        };
    }

    match request {
        Request::GetFullState => {
            let mut response = ok_response(shared);
            response.full_state = Some(full_state(shared, true));
            response
        }
        Request::UpdateSettings {
            settings: new_settings,
            apply,
        } => {
            let snapshot_settings = {
                let mut guard = settings.lock().unwrap();
                *guard = *new_settings;
                guard.clone()
            };
            let mut warnings = Vec::new();
            if let Some(w) = save_settings(&snapshot_settings) {
                warnings.push(w);
            }
            warnings.extend(apply_kind(hw, &snapshot_settings, apply));
            let mut response = ok_response(shared);
            response.warnings = warnings;
            response.full_state = Some(full_state(shared, false));
            response
        }
        Request::HwAction { action } => {
            let result = {
                let mut h = match hw.lock() {
                    Ok(h) => h,
                    Err(_) => return Response::error("hardware lock poisoned".into()),
                };
                match action {
                    HwAction::Brightness { up } => h.brightness_step(up),
                    HwAction::ChargeFullOnce => h.set_battery_limit(100),
                    HwAction::SetAsusServicesStopped { stopped } => {
                        h.set_asus_services_stopped(stopped)
                    }
                    // Daemon registers itself: current_exe here is the
                    // daemon, --background is accepted as a no-op.
                    HwAction::SetAutostart { on } => h.set_autostart(on, true),
                    HwAction::SetApuVram { gb } => h.set_apu_vram(gb),
                    HwAction::SetBootSound { on } => h.set_boot_sound(on),
                    HwAction::SetStatusLed { on } => h.set_status_led(on),
                }
            };
            match result {
                Ok(()) => {
                    let mut response = ok_response(shared);
                    response.full_state = Some(full_state(shared, false));
                    response
                }
                Err(e) => Response::error(format!("{e:#}")),
            }
        }
        Request::GetDrivers => {
            let (drivers, mcu_version) = match hw.lock() {
                Ok(mut h) => (h.installed_drivers().unwrap_or_default(), h.mcu_version()),
                Err(_) => (Vec::new(), None),
            };
            let mut response = ok_response(shared);
            response.drivers = Some(drivers);
            response.mcu_version = mcu_version;
            response
        }
        Request::QuitDaemon => {
            crate::log!("quit_daemon requested over IPC");
            let _ = shared.quit_tx.send(());
            ok_response(shared)
        }
        _ => unreachable!("widget ops handled above"),
    }
}

fn save(settings: &Settings) -> anyhow::Result<()> {
    match save_settings(settings) {
        Some(warning) => anyhow::bail!(warning),
        None => Ok(()),
    }
}

/// Start the IPC server thread. Windows: named pipe. Elsewhere: Unix
/// domain socket (dev/mock; the widget only exists on Windows).
pub fn spawn_ipc_server(shared: DaemonShared) {
    #[cfg(windows)]
    windows_pipe::spawn(shared);
    #[cfg(not(windows))]
    unix_socket::spawn(shared);
}

#[cfg(not(windows))]
mod unix_socket {
    use super::*;
    use std::io::{BufRead, BufReader, Write};
    use std::os::unix::net::UnixListener;

    pub fn spawn(shared: DaemonShared) {
        std::thread::Builder::new()
            .name("ally-ally-ipc".into())
            .spawn(move || {
                let path = socket_path();
                let _ = std::fs::remove_file(&path);
                let listener = match UnixListener::bind(&path) {
                    Ok(listener) => listener,
                    Err(e) => {
                        crate::log!("IPC socket bind {} failed: {e}", path.display());
                        return;
                    }
                };
                crate::log!("IPC socket listening at {}", path.display());
                for stream in listener.incoming() {
                    match stream {
                        Ok(stream) => {
                            let shared = shared.clone();
                            std::thread::spawn(move || {
                                let mut reader = BufReader::new(stream);
                                let mut line = String::new();
                                if reader.read_line(&mut line).is_ok() && !line.trim().is_empty() {
                                    let mut response = handle_request(&line, &shared);
                                    response.push('\n');
                                    let mut stream = reader.into_inner();
                                    let _ = stream.write_all(response.as_bytes());
                                }
                            });
                        }
                        Err(e) => crate::log!("IPC socket accept failed: {e}"),
                    }
                }
            })
            .expect("spawning IPC thread");
    }
}

#[cfg(windows)]
mod windows_pipe {
    use super::*;
    use std::os::windows::ffi::OsStrExt;
    use windows::Win32::Foundation::{CloseHandle, HANDLE, INVALID_HANDLE_VALUE};
    use windows::Win32::Security::Authorization::{
        ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW,
    };
    use windows::Win32::Security::Isolation::DeriveAppContainerSidFromAppContainerName;
    use windows::Win32::Security::{FreeSid, PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES};
    use windows::Win32::Storage::FileSystem::{
        FlushFileBuffers, PIPE_ACCESS_DUPLEX, ReadFile, WriteFile,
    };
    use windows::Win32::System::Pipes::{
        ConnectNamedPipe, CreateNamedPipeW, PIPE_READMODE_BYTE,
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

    pub fn spawn(shared: DaemonShared) {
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
                                let shared = shared.clone();
                                // SAFETY: pipe handles are kernel objects usable
                                // from any thread; ownership moves to the
                                // connection thread, which closes it.
                                let pipe = SendHandle(pipe);
                                std::thread::spawn(move || {
                                    // Bind whole wrapper first so the closure
                                    // captures SendHandle, not the raw HANDLE.
                                    let pipe = pipe;
                                    serve_connection(pipe.0, &shared);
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

    /// Package family name of the Game Bar widget (publisher CN=ally-ally).
    /// Microsoft's Game Bar IPC guide: grant Everyone AND the widget's
    /// package SID specifically — ALL APPLICATION PACKAGES alone leaves
    /// the pipe invisible to the AppContainer (connect timeout).
    const WIDGET_PACKAGE_FAMILY: &str = "AllyAlly.GameBarWidget_q9cs2fr7hb2rp";

    fn widget_package_sid_string() -> Option<String> {
        let name = wide(WIDGET_PACKAGE_FAMILY);
        // SAFETY: name is NUL-terminated; the returned SID is freed with
        // FreeSid below.
        let sid = unsafe {
            DeriveAppContainerSidFromAppContainerName(PCWSTR(name.as_ptr())).ok()?
        };
        let mut text = windows::core::PWSTR::null();
        // SAFETY: sid is valid; text receives a LocalAlloc'd string.
        let converted = unsafe { ConvertSidToStringSidW(sid, &mut text) };
        let result = if converted.is_ok() && !text.is_null() {
            // SAFETY: text is a valid NUL-terminated wide string.
            Some(unsafe { text.to_string() }.unwrap_or_default())
        } else {
            None
        };
        // SAFETY: freeing allocations from the two calls above.
        unsafe {
            if !text.is_null() {
                let _ = windows::Win32::Foundation::LocalFree(Some(
                    windows::Win32::Foundation::HLOCAL(text.0 as *mut core::ffi::c_void),
                ));
            }
            let _ = FreeSid(sid);
        }
        result.filter(|s| !s.is_empty())
    }

    fn create_pipe_instance() -> anyhow::Result<HANDLE> {
        // DACL: Everyone + ALL APPLICATION PACKAGES + the widget's
        // package SID may read/write. Local-only pipe; the protocol only
        // exposes ally-ally's own settings, which any local user could
        // change via the config file anyway.
        // GA (not GRGW): generic rights don't map cleanly for pipe
        // clients. The SACL mandatory label lowers the pipe to Low
        // integrity so the AppContainer (Low IL) widget can write to a
        // pipe created by a Medium IL daemon — without it the connect
        // times out instead of failing with access denied.
        let mut sddl_text =
            String::from("D:P(A;;GA;;;SY)(A;;GA;;;BA)(A;;GA;;;WD)(A;;GA;;;AC)");
        if let Some(sid) = widget_package_sid_string() {
            crate::log!("pipe DACL includes widget package SID {sid}");
            sddl_text.push_str(&format!("(A;;GA;;;{sid})"));
        } else {
            crate::log!("could not derive widget package SID; widget may not reach pipe");
        }
        sddl_text.push_str("S:(ML;;NW;;;LW)");
        let sddl = wide(&sddl_text);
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
                8,     // max instances (widget + UI polls + actions)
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

    fn serve_connection(pipe: HANDLE, shared: &DaemonShared) {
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
            // Full-settings requests are a few KB; 1 MiB is generous.
            if buf.contains(&b'\n') || buf.len() > 1024 * 1024 {
                break;
            }
        }
        if !buf.is_empty() {
            let line = String::from_utf8_lossy(&buf);
            let mut response = handle_request(&line, shared);
            response.push('\n');
            // Write in a loop: full-state responses can exceed one pipe
            // buffer, and WriteFile may accept only part of the slice.
            let bytes = response.as_bytes();
            let mut offset = 0usize;
            while offset < bytes.len() {
                let mut written = 0u32;
                // SAFETY: pipe valid; response buffer valid for the call.
                let ok =
                    unsafe { WriteFile(pipe, Some(&bytes[offset..]), Some(&mut written), None) };
                if ok.is_err() || written == 0 {
                    break;
                }
                offset += written as usize;
            }
            // SAFETY: pipe valid.
            unsafe {
                // DisconnectNamedPipe discards unread data; flush so the
                // client actually receives the response first.
                let _ = FlushFileBuffers(pipe);
            }
        }
        // SAFETY: closing our own pipe instance. No DisconnectNamedPipe:
        // it discards response data the client hasn't read yet, which
        // surfaced in the widget as "Cannot access a closed pipe".
        // CloseHandle after FlushFileBuffers delivers what's buffered.
        unsafe {
            let _ = CloseHandle(pipe);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hw::mock::MockHardware;
    use std::collections::VecDeque;

    fn setup() -> (DaemonShared, flume::Receiver<()>) {
        let (quit_tx, quit_rx) = flume::unbounded();
        (
            DaemonShared {
                settings: Arc::new(Mutex::new(Settings::default())),
                hw: Arc::new(Mutex::new(MockHardware::new())),
                warnings: Arc::new(Mutex::new(VecDeque::new())),
                quit_tx,
                mock: true,
            },
            quit_rx,
        )
    }

    #[test]
    fn get_state_and_set_tdp() {
        let (shared, _quit_rx) = setup();
        let resp = handle_request(r#"{"op":"get_state"}"#, &shared);
        let v: serde_json::Value = serde_json::from_str(&resp).unwrap();
        assert_eq!(v["ok"], true);
        assert_eq!(v["state"]["mode"], "Performance");

        let resp = handle_request(r#"{"op":"set_tdp","spl":25}"#, &shared);
        let v: serde_json::Value = serde_json::from_str(&resp).unwrap();
        assert_eq!(v["state"]["spl"], 25);
        assert_eq!(v["state"]["custom_limits"], true);
        // Boost offsets preserved (stock Performance 15/20/25 -> +5/+10).
        assert_eq!(v["state"]["sppt"], 30);
        assert_eq!(v["state"]["fppt"], 35);
    }

    #[test]
    fn bad_request() {
        let (shared, _quit_rx) = setup();
        let resp = handle_request("not json", &shared);
        assert!(resp.contains("\"ok\":false"));
    }

    #[test]
    fn get_full_state_drains_warnings() {
        let (shared, _quit_rx) = setup();
        shared.queue_warning("startup thing");
        let resp = handle_request(r#"{"op":"get_full_state"}"#, &shared);
        let v: serde_json::Value = serde_json::from_str(&resp).unwrap();
        assert_eq!(v["ok"], true);
        assert_eq!(v["full_state"]["warnings"][0], "startup thing");
        assert_eq!(v["full_state"]["mock"], true);
        assert!(v["full_state"]["settings"]["active_mode"].is_string());
        // Second fetch: queue drained.
        let resp = handle_request(r#"{"op":"get_full_state"}"#, &shared);
        let v: serde_json::Value = serde_json::from_str(&resp).unwrap();
        assert_eq!(v["full_state"]["warnings"].as_array().unwrap().len(), 0);
    }

    #[test]
    fn update_settings_applies_and_returns_full_state() {
        let (shared, _quit_rx) = setup();
        let mut settings = Settings::default();
        settings.battery_limit = 80;
        let request = serde_json::json!({
            "op": "update_settings",
            "settings": settings,
            "apply": "battery_limit",
        });
        let resp = handle_request(&request.to_string(), &shared);
        let v: serde_json::Value = serde_json::from_str(&resp).unwrap();
        assert_eq!(v["ok"], true);
        assert_eq!(v["full_state"]["settings"]["battery_limit"], 80);
        assert_eq!(shared.settings.lock().unwrap().battery_limit, 80);
    }

    #[test]
    fn hw_action_and_drivers_and_quit() {
        let (shared, quit_rx) = setup();
        let resp = handle_request(
            r#"{"op":"hw_action","action":{"kind":"charge_full_once"}}"#,
            &shared,
        );
        let v: serde_json::Value = serde_json::from_str(&resp).unwrap();
        assert_eq!(v["ok"], true);

        let resp = handle_request(r#"{"op":"get_drivers"}"#, &shared);
        let v: serde_json::Value = serde_json::from_str(&resp).unwrap();
        assert_eq!(v["ok"], true);
        assert!(v["drivers"].is_array());

        let resp = handle_request(r#"{"op":"quit_daemon"}"#, &shared);
        let v: serde_json::Value = serde_json::from_str(&resp).unwrap();
        assert_eq!(v["ok"], true);
        assert!(quit_rx.try_recv().is_ok());
    }
}
