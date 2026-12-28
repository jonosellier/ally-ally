//! Windows hardware backend: ATKACPI (TDP/fans/battery via the ASUS System
//! Control Interface driver), controller-MCU HID config + OEM button events,
//! display mode switching, ASUS service control, driver inventory, and the
//! registry bits (autostart, MCU version, system identity).
//!
//! Protocol constants and report builders live in `crate::asus`; this module
//! is only transport. Everything here needs the real device to verify — see
//! the TODOs for the assumptions that still want an on-device check.

pub mod os;
mod poller;

pub use poller::spawn_xinput_poller;

use super::{Hardware, ServiceState};
use crate::asus::{self, OemEvent};
use crate::model::{
    AllyModel, ControllerMode, DisplayInfo, DisplayMode, ModeProfile, PerfMode, RgbSettings,
    Sensors, Settings, SystemInfo, WindowsPowerMode,
};
use crate::updates::InstalledDriver;
use anyhow::{Context, Result, anyhow, bail};
use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};
use windows::Win32::Devices::DeviceAndDriverInstallation::{
    DIGCF_ALLCLASSES, DIGCF_PRESENT, HDEVINFO, SETUP_DI_REGISTRY_PROPERTY, SP_DEVINFO_DATA,
    SPDRP_DEVICEDESC, SPDRP_HARDWAREID, SetupDiDestroyDeviceInfoList, SetupDiEnumDeviceInfo,
    SetupDiGetClassDevsW, SetupDiGetDevicePropertyW, SetupDiGetDeviceRegistryPropertyW,
};
use windows::Win32::Devices::Properties::DEVPKEY_Device_DriverVersion;
use windows::Win32::Foundation::{
    CloseHandle, ERROR_ACCESS_DENIED, ERROR_SERVICE_ALREADY_RUNNING, ERROR_SERVICE_DOES_NOT_EXIST,
    ERROR_SERVICE_NOT_ACTIVE, FreeLibrary, GENERIC_READ, GENERIC_WRITE, HANDLE, RECT, WIN32_ERROR,
};
use windows::Win32::Graphics::Gdi::{
    CDS_UPDATEREGISTRY, DEVMODEW, DISPLAY_DEVICE_ACTIVE, DISPLAY_DEVICE_PRIMARY_DEVICE,
    DISPLAY_DEVICEW, ENUM_CURRENT_SETTINGS, ENUM_DISPLAY_SETTINGS_FLAGS,
    ENUM_DISPLAY_SETTINGS_MODE, EnumDisplayDevicesW, EnumDisplaySettingsExW, GetMonitorInfoW,
    MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromWindow,
};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, FILE_FLAGS_AND_ATTRIBUTES, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
};
use windows::Win32::System::IO::DeviceIoControl;
use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
use windows::Win32::System::Power::{
    GetSystemPowerStatus, PowerGetActiveScheme, PowerSetActiveScheme, PowerWriteACValueIndex,
    PowerWriteDCValueIndex, SYSTEM_POWER_STATUS,
};
use windows::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, KEY_READ, KEY_SET_VALUE, KEY_WOW64_64KEY,
    REG_DWORD, REG_OPTION_NON_VOLATILE, REG_SAM_FLAGS, REG_SZ, RegCloseKey, RegCreateKeyExW,
    RegDeleteValueW, RegOpenKeyExW, RegQueryValueExW, RegSetValueExW,
};
use windows::Win32::System::Services::{
    ChangeServiceConfigW, CloseServiceHandle, ControlService, ENUM_SERVICE_TYPE, OpenSCManagerW,
    OpenServiceW, QueryServiceConfigW, QueryServiceStatusEx, SC_HANDLE, SC_MANAGER_CONNECT,
    SC_STATUS_PROCESS_INFO, SERVICE_AUTO_START, SERVICE_BOOT_START, SERVICE_CHANGE_CONFIG,
    SERVICE_CONTROL_STOP, SERVICE_DEMAND_START, SERVICE_DISABLED, SERVICE_ERROR, SERVICE_NO_CHANGE,
    SERVICE_QUERY_CONFIG, SERVICE_QUERY_STATUS, SERVICE_RUNNING, SERVICE_START,
    SERVICE_START_PENDING, SERVICE_START_TYPE, SERVICE_STATUS, SERVICE_STATUS_PROCESS,
    SERVICE_STOP, SERVICE_SYSTEM_START, StartServiceW,
};
use windows::Win32::System::Threading::{
    GetCurrentProcessId, OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
    QueryFullProcessImageNameW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GetClassNameW, GetForegroundWindow, GetWindowRect, GetWindowThreadProcessId, IsIconic,
    IsWindowVisible,
};
use windows::core::{GUID, PCWSTR};

/// NUL-terminated UTF-16 for Win32 `PCWSTR` parameters.
pub(crate) fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// String from a fixed UTF-16 buffer, stopping at the first NUL.
/// File name (not full path) of a process's image, if queryable.
fn process_image_name(pid: u32) -> Option<String> {
    // SAFETY: OpenProcess with query-limited access; handle closed below.
    let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) }.ok()?;
    let mut buf = [0u16; 512];
    let mut len = buf.len() as u32;
    // SAFETY: buf/len valid for the call; handle is live.
    let result = unsafe {
        QueryFullProcessImageNameW(
            handle,
            PROCESS_NAME_WIN32,
            windows::core::PWSTR(buf.as_mut_ptr()),
            &mut len,
        )
    };
    // SAFETY: closing our own handle.
    unsafe {
        let _ = CloseHandle(handle);
    }
    result.ok()?;
    let path = String::from_utf16_lossy(&buf[..len as usize]);
    path.rsplit(['\\', '/']).next().map(|n| n.to_string())
}

fn wide_buf_to_string(buf: &[u16]) -> String {
    let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    String::from_utf16_lossy(&buf[..end]).trim().to_string()
}

/// Extract the Win32 error code from a `windows::core::Error`, if it wraps one
/// (HRESULT facility 7 = Win32).
fn win32_code(e: &windows::core::Error) -> Option<u32> {
    let hr = e.code().0 as u32;
    if hr >> 16 & 0x7ff == 7 {
        Some(hr & 0xffff)
    } else {
        None
    }
}

fn is_admin_error(e: &windows::core::Error) -> bool {
    win32_code(e) == Some(ERROR_ACCESS_DENIED.0)
}

const ADMIN_HINT: &str = "access denied — run ally-ally as administrator to change ASUS services";

// ---------------------------------------------------------------------------
// Registry helpers
// ---------------------------------------------------------------------------

/// RAII registry key; predefined roots are never wrapped in this.
struct RegKey(HKEY);

impl Drop for RegKey {
    fn drop(&mut self) {
        // SAFETY: the key came from a successful RegOpen/CreateKeyExW and is
        // closed exactly once, here.
        unsafe {
            let _ = RegCloseKey(self.0);
        }
    }
}

fn reg_open(root: HKEY, path: &str, access: REG_SAM_FLAGS) -> Result<RegKey> {
    let path_w = wide(path);
    let mut key = HKEY::default();
    // SAFETY: path_w is NUL-terminated and outlives the call; `key` is a
    // valid out-param. KEY_WOW64_64KEY pins us to the 64-bit view ASUS uses.
    let rc = unsafe {
        RegOpenKeyExW(
            root,
            PCWSTR(path_w.as_ptr()),
            None,
            access | KEY_WOW64_64KEY,
            &mut key,
        )
    };
    if rc != WIN32_ERROR(0) {
        bail!(
            "opening registry key {path}: {}",
            std::io::Error::from_raw_os_error(rc.0 as i32)
        );
    }
    Ok(RegKey(key))
}

fn reg_create(root: HKEY, path: &str, access: REG_SAM_FLAGS) -> Result<RegKey> {
    let path_w = wide(path);
    let mut key = HKEY::default();
    // SAFETY: as reg_open; class/disposition/security are all optional NULLs.
    let rc = unsafe {
        RegCreateKeyExW(
            root,
            PCWSTR(path_w.as_ptr()),
            None,
            PCWSTR::null(),
            REG_OPTION_NON_VOLATILE,
            access | KEY_WOW64_64KEY,
            None,
            &mut key,
            None,
        )
    };
    if rc != WIN32_ERROR(0) {
        bail!(
            "creating registry key {path}: {}",
            std::io::Error::from_raw_os_error(rc.0 as i32)
        );
    }
    Ok(RegKey(key))
}

/// Read a string value; `None` if the key/value is missing or not a string.
fn reg_read_string(root: HKEY, path: &str, value: &str) -> Option<String> {
    let key = reg_open(root, path, KEY_READ).ok()?;
    let value_w = wide(value);
    let mut buf = vec![0u8; 1024];
    let mut len = buf.len() as u32;
    let mut ty = Default::default();
    // SAFETY: value_w is NUL-terminated; buf/len describe a writable buffer
    // of exactly `len` bytes; ty/len are valid out-params.
    let rc = unsafe {
        RegQueryValueExW(
            key.0,
            PCWSTR(value_w.as_ptr()),
            None,
            Some(&mut ty),
            Some(buf.as_mut_ptr()),
            Some(&mut len),
        )
    };
    if rc != WIN32_ERROR(0) || (ty != REG_SZ && ty.0 != 2/* REG_EXPAND_SZ */) {
        return None;
    }
    buf.truncate(len as usize);
    let units: Vec<u16> = buf
        .chunks_exact(2)
        .map(|c| u16::from_le_bytes([c[0], c[1]]))
        .collect();
    let s = wide_buf_to_string(&units);
    if s.is_empty() { None } else { Some(s) }
}

fn reg_write_string(root: HKEY, path: &str, value: &str, data: &str) -> Result<()> {
    let key = reg_create(root, path, KEY_SET_VALUE)?;
    let value_w = wide(value);
    let data_w = wide(data);
    let bytes: Vec<u8> = data_w.iter().flat_map(|u| u.to_le_bytes()).collect();
    // SAFETY: value_w is NUL-terminated; `bytes` is the UTF-16LE encoding of
    // the string including its NUL terminator, as REG_SZ requires.
    let rc = unsafe { RegSetValueExW(key.0, PCWSTR(value_w.as_ptr()), None, REG_SZ, Some(&bytes)) };
    if rc != WIN32_ERROR(0) {
        bail!(
            "writing registry value {path}\\{value}: {}",
            std::io::Error::from_raw_os_error(rc.0 as i32)
        );
    }
    Ok(())
}

fn reg_write_dword(root: HKEY, path: &str, value: &str, data: u32) -> Result<()> {
    let key = reg_create(root, path, KEY_SET_VALUE)?;
    let value_w = wide(value);
    // SAFETY: value_w is NUL-terminated; the data slice is the 4 LE bytes of
    // the DWORD.
    let rc = unsafe {
        RegSetValueExW(
            key.0,
            PCWSTR(value_w.as_ptr()),
            None,
            REG_DWORD,
            Some(&data.to_le_bytes()),
        )
    };
    if rc != WIN32_ERROR(0) {
        bail!(
            "writing registry value {path}\\{value}: {}",
            std::io::Error::from_raw_os_error(rc.0 as i32)
        );
    }
    Ok(())
}

fn reg_delete_value(root: HKEY, path: &str, value: &str) -> Result<()> {
    let key = reg_open(root, path, KEY_SET_VALUE)?;
    let value_w = wide(value);
    // SAFETY: value_w is NUL-terminated and outlives the call.
    let rc = unsafe { RegDeleteValueW(key.0, PCWSTR(value_w.as_ptr())) };
    // ERROR_FILE_NOT_FOUND (2): value already absent — that's the goal state.
    if rc != WIN32_ERROR(0) && rc.0 != 2 {
        bail!(
            "deleting registry value {path}\\{value}: {}",
            std::io::Error::from_raw_os_error(rc.0 as i32)
        );
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// ATKACPI transport
// ---------------------------------------------------------------------------

/// Owned ATKACPI device handle.
///
/// SAFETY (Send): Win32 handles may be used and closed from any thread; the
/// owning `WindowsHardware` is only ever accessed under the app's mutex, so
/// there is no concurrent use.
struct AtkHandle(HANDLE);
unsafe impl Send for AtkHandle {}

impl Drop for AtkHandle {
    fn drop(&mut self) {
        // SAFETY: handle came from a successful CreateFileW and is closed
        // exactly once, here.
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}

struct Atk {
    handle: Option<AtkHandle>,
    /// DSTS probe results: device ID -> endpoint present. Only successful
    /// transports are cached, so a missing driver doesn't poison the cache.
    probe_cache: HashMap<u32, bool>,
}

impl Atk {
    fn new() -> Self {
        Atk {
            handle: None,
            probe_cache: HashMap::new(),
        }
    }

    fn open(&mut self) -> Result<HANDLE> {
        if let Some(h) = &self.handle {
            return Ok(h.0);
        }
        let path = wide(asus::atk::DEVICE_PATH);
        // SAFETY: path is NUL-terminated and outlives the call; no security
        // attributes or template file. GENERIC_READ|WRITE + share read/write
        // matches G-Helper.
        let handle = unsafe {
            CreateFileW(
                PCWSTR(path.as_ptr()),
                GENERIC_READ.0 | GENERIC_WRITE.0,
                FILE_SHARE_READ | FILE_SHARE_WRITE,
                None,
                OPEN_EXISTING,
                FILE_FLAGS_AND_ATTRIBUTES(0),
                None,
            )
        }
        .map_err(|e| {
            anyhow!(
                "ASUS System Control Interface driver not found (could not open {}: {e}). \
                 Install or repair the ASUS System Control Interface driver, then retry",
                asus::atk::DEVICE_PATH
            )
        })?;
        self.handle = Some(AtkHandle(handle));
        Ok(handle)
    }

    /// One DeviceIoControl round-trip; output is the fixed 16-byte buffer the
    /// driver returns. On failure the handle is dropped and the call retried
    /// once with a fresh handle (the device can vanish across sleep/driver
    /// restarts).
    fn transact(&mut self, input: &[u8]) -> Result<[u8; 16]> {
        match self.transact_once(input) {
            Ok(out) => Ok(out),
            Err(first) => {
                self.handle = None;
                self.transact_once(input).map_err(|_| first)
            }
        }
    }

    fn transact_once(&mut self, input: &[u8]) -> Result<[u8; 16]> {
        let handle = self.open()?;
        let mut out = [0u8; 16];
        let mut returned: u32 = 0;
        // SAFETY: handle is a live device handle; input/out are valid buffers
        // of the stated lengths; `returned` is a valid out-param; synchronous
        // I/O (no OVERLAPPED).
        unsafe {
            DeviceIoControl(
                handle,
                asus::atk::IOCTL,
                Some(input.as_ptr() as *const core::ffi::c_void),
                input.len() as u32,
                Some(out.as_mut_ptr() as *mut core::ffi::c_void),
                out.len() as u32,
                Some(&mut returned),
                None,
            )
        }
        .with_context(|| format!("ATKACPI DeviceIoControl on {}", asus::atk::DEVICE_PATH))?;
        Ok(out)
    }

    /// DEVS scalar write. The driver reports success as first i32 == 1.
    fn set_scalar(&mut self, device_id: u32, value: u32) -> Result<()> {
        let out = self.transact(&asus::atk_set_scalar(device_id, value))?;
        check_set_result(&out, device_id)
    }

    /// DEVS byte-payload write (fan curves). Same success convention.
    fn set_bytes(&mut self, device_id: u32, payload: &[u8]) -> Result<()> {
        let out = self.transact(&asus::atk_set_bytes(device_id, payload))?;
        check_set_result(&out, device_id)
    }

    /// DSTS read. `None` = endpoint unsupported (or transport unavailable);
    /// probe results from successful transports are cached.
    fn get_scalar(&mut self, device_id: u32) -> Option<i32> {
        if self.probe_cache.get(&device_id) == Some(&false) {
            return None;
        }
        let out = self.transact(&asus::atk_get_scalar(device_id)).ok()?;
        let value = asus::atk_parse_get(&out);
        self.probe_cache.insert(device_id, value.is_some());
        value
    }

    /// Gate a write on the endpoint answering DSTS, with an error the user
    /// can act on when the firmware doesn't expose it.
    fn require_supported(&mut self, device_id: u32, what: &str) -> Result<()> {
        if self.get_scalar(device_id).is_none() {
            bail!(
                "{what} is not supported on this firmware (ACPI endpoint {device_id:#010x} did not respond)"
            );
        }
        Ok(())
    }
}

fn check_set_result(out: &[u8; 16], device_id: u32) -> Result<()> {
    let result = i32::from_le_bytes(out[..4].try_into().unwrap_or([0; 4]));
    if result == 1 {
        Ok(())
    } else {
        bail!("ASUS firmware rejected ACPI write to endpoint {device_id:#010x} (result {result})")
    }
}

// ---------------------------------------------------------------------------
// Windows power overlay + CPU boost (best effort)
// ---------------------------------------------------------------------------

// Overlay scheme GUIDs, as used by Windows' power-mode slider and G-Helper.
const OVERLAY_BEST_EFFICIENCY: GUID = GUID::from_u128(0x961c_c777_2547_4f9d_8174_7d86_181b_8a7a);
const OVERLAY_BALANCED: GUID = GUID::from_u128(0);
const OVERLAY_BEST_PERFORMANCE: GUID = GUID::from_u128(0xded5_74b5_45a0_4f42_8737_4634_5c09_c238);

/// `PowerSetActiveOverlayScheme` is exported by powrprof.dll but is not in
/// powrprof.lib (linking it directly fails with LNK1120) and is not declared
/// in the windows crate, so resolve it at runtime. Returns the Win32 error
/// code from the call, or an error if the export is unavailable.
fn set_active_overlay_scheme(overlay: &GUID) -> Result<u32> {
    type PowerSetActiveOverlayScheme = unsafe extern "system" fn(*const GUID) -> u32;
    // SAFETY: loading a system DLL by name; handle freed before returning.
    let module = unsafe { LoadLibraryW(windows::core::w!("powrprof.dll")) }
        .context("loading powrprof.dll")?;
    // SAFETY: `module` is a valid loaded-module handle; the name is a
    // NUL-terminated ASCII string. The returned address, if any, is the
    // documented-by-usage signature above.
    let proc = unsafe {
        GetProcAddress(
            module,
            windows::core::PCSTR(b"PowerSetActiveOverlayScheme\0".as_ptr()),
        )
    };
    let result = match proc {
        Some(addr) => {
            // SAFETY: addr is the PowerSetActiveOverlayScheme export;
            // `overlay` is valid for the call.
            let func: PowerSetActiveOverlayScheme = unsafe { std::mem::transmute(addr) };
            Ok(unsafe { func(overlay) })
        }
        None => Err(anyhow!(
            "PowerSetActiveOverlayScheme not exported by powrprof.dll on this Windows build"
        )),
    };
    // SAFETY: balancing the LoadLibraryW above; the function pointer is not
    // used after this point.
    unsafe {
        let _ = FreeLibrary(module);
    }
    result
}

/// Processor power-management subgroup / "processor performance boost mode"
/// setting. Values: 0 = disabled, 2 = aggressive.
const GUID_PROCESSOR_SUBGROUP: GUID = GUID::from_u128(0x5453_3251_82be_4824_96c1_47b6_0b74_0d00);
const GUID_BOOST_MODE: GUID = GUID::from_u128(0xbe33_7238_0d82_4146_a960_4f37_49d4_70c7);

fn apply_windows_power(mode: WindowsPowerMode, cpu_boost: bool) -> Result<()> {
    let overlay = match mode {
        WindowsPowerMode::BestEfficiency => OVERLAY_BEST_EFFICIENCY,
        WindowsPowerMode::Balanced => OVERLAY_BALANCED,
        WindowsPowerMode::BestPerformance => OVERLAY_BEST_PERFORMANCE,
    };
    let rc = set_active_overlay_scheme(&overlay)?;
    if rc != 0 {
        bail!(
            "setting Windows power mode {}: {}",
            mode.label(),
            std::io::Error::from_raw_os_error(rc as i32)
        );
    }

    // CPU boost lives in the active scheme; write AC + DC, then re-activate
    // the scheme so the values take effect.
    let mut scheme: *mut GUID = std::ptr::null_mut();
    // SAFETY: `scheme` is a valid out-param; the returned allocation is freed
    // with LocalFree below, as PowerGetActiveScheme requires.
    let rc = unsafe { PowerGetActiveScheme(None, &mut scheme) };
    if rc != WIN32_ERROR(0) || scheme.is_null() {
        bail!(
            "reading the active Windows power scheme: {}",
            std::io::Error::from_raw_os_error(rc.0 as i32)
        );
    }
    let value: u32 = if cpu_boost { 2 } else { 0 };
    // SAFETY: `scheme` points to the GUID PowerGetActiveScheme allocated;
    // subgroup/setting GUIDs are valid statics for the calls.
    let (ac, dc) = unsafe {
        (
            PowerWriteACValueIndex(
                None,
                scheme,
                Some(&GUID_PROCESSOR_SUBGROUP),
                Some(&GUID_BOOST_MODE),
                value,
            ),
            PowerWriteDCValueIndex(
                None,
                scheme,
                Some(&GUID_PROCESSOR_SUBGROUP),
                Some(&GUID_BOOST_MODE),
                value,
            ),
        )
    };
    // SAFETY: re-activating the same scheme pointer read above.
    let set_rc = unsafe { PowerSetActiveScheme(None, Some(scheme)) };
    // SAFETY: frees the allocation from PowerGetActiveScheme, exactly once.
    unsafe {
        windows::Win32::Foundation::LocalFree(Some(windows::Win32::Foundation::HLOCAL(
            scheme as *mut core::ffi::c_void,
        )));
    }
    if ac != WIN32_ERROR(0) || dc != 0 || set_rc != WIN32_ERROR(0) {
        bail!(
            "setting CPU boost in the Windows power scheme failed (AC {ac:?}, DC {dc}, apply {set_rc:?})"
        );
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Display
// ---------------------------------------------------------------------------

/// Name (`\\.\DISPLAY1` style) of the primary display — the Ally's internal
/// panel unless an external monitor has been made primary. Falls back to the
/// first active display.
fn primary_display_name() -> Result<String> {
    let mut fallback: Option<String> = None;
    for i in 0..32u32 {
        let mut device = DISPLAY_DEVICEW {
            cb: std::mem::size_of::<DISPLAY_DEVICEW>() as u32,
            ..Default::default()
        };
        // SAFETY: `device` is a valid out-param with cb set to its size;
        // NULL device name enumerates adapters.
        let ok = unsafe { EnumDisplayDevicesW(PCWSTR::null(), i, &mut device, 0) };
        if !ok.as_bool() {
            break;
        }
        let name = wide_buf_to_string(&device.DeviceName);
        if name.is_empty() {
            continue;
        }
        if device.StateFlags.0 & DISPLAY_DEVICE_PRIMARY_DEVICE.0 != 0 {
            return Ok(name);
        }
        if fallback.is_none() && device.StateFlags.0 & DISPLAY_DEVICE_ACTIVE.0 != 0 {
            fallback = Some(name);
        }
    }
    fallback.ok_or_else(|| anyhow!("no active display found"))
}

fn current_mode(name: &str) -> Result<DEVMODEW> {
    let name_w = wide(name);
    let mut mode = DEVMODEW {
        dmSize: std::mem::size_of::<DEVMODEW>() as u16,
        ..Default::default()
    };
    // SAFETY: name_w is NUL-terminated; `mode` is a valid out-param with
    // dmSize set.
    let ok = unsafe {
        EnumDisplaySettingsExW(
            PCWSTR(name_w.as_ptr()),
            ENUM_CURRENT_SETTINGS,
            &mut mode,
            ENUM_DISPLAY_SETTINGS_FLAGS(0),
        )
    };
    if !ok.as_bool() {
        bail!("reading the current display mode of {name}");
    }
    Ok(mode)
}

/// All modes the driver enumerates for this display. Only these may be set.
fn enumerated_modes(name: &str) -> Vec<DEVMODEW> {
    let name_w = wide(name);
    let mut modes = Vec::new();
    for i in 0..1024u32 {
        let mut mode = DEVMODEW {
            dmSize: std::mem::size_of::<DEVMODEW>() as u16,
            ..Default::default()
        };
        // SAFETY: name_w is NUL-terminated and outlives the loop; `mode` is a
        // valid out-param with dmSize set.
        let ok = unsafe {
            EnumDisplaySettingsExW(
                PCWSTR(name_w.as_ptr()),
                ENUM_DISPLAY_SETTINGS_MODE(i),
                &mut mode,
                ENUM_DISPLAY_SETTINGS_FLAGS(0),
            )
        };
        if !ok.as_bool() {
            break;
        }
        // dmDisplayFrequency 0/1 means "driver default", not a real rate.
        if mode.dmDisplayFrequency > 1 && mode.dmPelsWidth > 0 && mode.dmPelsHeight > 0 {
            modes.push(mode);
        }
    }
    modes
}

fn set_mode(name: &str, mode: &DEVMODEW) -> Result<()> {
    let name_w = wide(name);
    // SAFETY: name_w is NUL-terminated; `mode` is an enumerated DEVMODEW that
    // outlives the call; CDS_UPDATEREGISTRY persists the choice.
    let rc = unsafe {
        windows::Win32::Graphics::Gdi::ChangeDisplaySettingsExW(
            PCWSTR(name_w.as_ptr()),
            Some(mode),
            None,
            CDS_UPDATEREGISTRY,
            None,
        )
    };
    if rc.0 != 0 {
        bail!(
            "setting display mode {}x{} @ {} Hz failed (DISP_CHANGE {})",
            mode.dmPelsWidth,
            mode.dmPelsHeight,
            mode.dmDisplayFrequency,
            rc.0
        );
    }
    Ok(())
}

fn available_hz(modes: &[DEVMODEW], width: u32, height: u32) -> Vec<u32> {
    let mut hz: Vec<u32> = modes
        .iter()
        .filter(|m| m.dmPelsWidth == width && m.dmPelsHeight == height)
        .map(|m| m.dmDisplayFrequency)
        .collect();
    hz.sort_unstable();
    hz.dedup();
    hz
}

// ---------------------------------------------------------------------------
// Controller MCU over HID
// ---------------------------------------------------------------------------

/// How config reports reach the MCU. Determined by probing at open time:
/// firmware/interface combinations differ in whether they accept feature
/// reports or output reports, and at what length — guessing wrong gives
/// ERROR_INVALID_FUNCTION (0x00000001) from HidD_SetFeature/WriteFile.
#[derive(Debug, Clone, Copy)]
enum HidTransport {
    Feature(usize),
    Output(usize),
}

impl HidTransport {
    fn send(&self, device: &hidapi::HidDevice, report: &[u8]) -> Result<(), hidapi::HidError> {
        let len = match self {
            HidTransport::Feature(len) | HidTransport::Output(len) => (*len).max(report.len()),
        };
        let mut padded = vec![0u8; len];
        padded[..report.len()].copy_from_slice(report);
        match self {
            HidTransport::Feature(_) => device.send_feature_report(&padded),
            HidTransport::Output(_) => device.write(&padded).map(|_| ()),
        }
    }
}

/// Candidate transports in preference order. 64 is the documented report
/// size for the Ally MCU config interface; exact-length and output-report
/// variants cover firmware that disagrees.
fn transport_candidates(report_len: usize) -> Vec<HidTransport> {
    vec![
        HidTransport::Feature(64),
        HidTransport::Output(64),
        HidTransport::Feature(report_len),
        HidTransport::Output(report_len),
    ]
}

/// Open the controller's vendor/config HID interface. The Ally X exposes
/// several interfaces on one PID (gamepad, keyboard/mouse, vendor); the
/// vendor collection (usage page 0xFF31, usage 0x0080) is the one that takes
/// config reports and emits OEM button events, so prefer it — but probe
/// every candidate with the wake report and keep the first interface +
/// transport that accepts it, logging the enumeration either way.
fn open_controller_device() -> Result<(hidapi::HidDevice, HidTransport)> {
    open_device_for(&asus::wake_report())
}

/// Like open_controller_device, but probes candidates with `probe`
/// instead of the wake report. Different report IDs live on different
/// collections on the Ally X (config 0x5A accepted on usage 0x0076,
/// RGB 0x5D rejected there with Incorrect function), so the interface
/// that accepts one report may reject another.
fn open_device_for(probe: &[u8]) -> Result<(hidapi::HidDevice, HidTransport)> {
    let api = hidapi::HidApi::new().context("initialising HID enumeration")?;
    let mut candidates: Vec<(i32, &hidapi::DeviceInfo)> = Vec::new();
    for info in api.device_list() {
        if info.vendor_id() != asus::hid::ASUS_VID
            || ![asus::hid::ALLY_PID, asus::hid::ALLY_X_PID].contains(&info.product_id())
        {
            continue;
        }
        crate::log!(
            "HID candidate: pid={:#06x} usage_page={:#06x} usage={:#06x} interface={} path={}",
            info.product_id(),
            info.usage_page(),
            info.usage(),
            info.interface_number(),
            info.path().to_string_lossy()
        );
        let mut score = 0;
        if info.usage_page() == asus::hid::USAGE_PAGE {
            score += 2;
        }
        if info.usage() == asus::hid::USAGE {
            score += 1;
        }
        candidates.push((score, info));
    }
    if candidates.is_empty() {
        bail!(
            "ROG Ally controller HID device not found (VID {:#06x}, PID {:#06x}/{:#06x}); \
             is the built-in controller enabled?",
            asus::hid::ASUS_VID,
            asus::hid::ALLY_PID,
            asus::hid::ALLY_X_PID
        );
    }
    candidates.sort_by_key(|(score, _)| std::cmp::Reverse(*score));

    let wake = probe;
    let mut last_error = String::new();
    for (score, info) in candidates {
        let device = match info.open_device(&api) {
            Ok(d) => d,
            Err(e) => {
                last_error = format!("open {}: {e}", info.path().to_string_lossy());
                continue;
            }
        };
        for transport in transport_candidates(wake.len()) {
            match transport.send(&device, &wake) {
                Ok(()) => {
                    crate::log!(
                        "HID config interface: usage_page={:#06x} usage={:#06x} \
                         interface={} score={score} transport={transport:?}",
                        info.usage_page(),
                        info.usage(),
                        info.interface_number()
                    );
                    return Ok((device, transport));
                }
                Err(e) => {
                    last_error = format!(
                        "usage_page={:#06x} usage={:#06x} interface={} {transport:?}: {e}",
                        info.usage_page(),
                        info.usage(),
                        info.interface_number()
                    );
                    crate::log!(
                        "HID probe report {:#04x} rejected: {last_error}",
                        probe.first().copied().unwrap_or(0)
                    );
                }
            }
        }
    }
    bail!(
        "no HID interface accepted report {:#04x}; last error: {last_error}",
        probe.first().copied().unwrap_or(0)
    )
}

fn send_report_once(
    device: &hidapi::HidDevice,
    transport: HidTransport,
    report: &[u8],
) -> Result<()> {
    transport.send(device, report).map_err(|e| {
        anyhow!(
            "sending HID report {:#04x} to the controller failed ({transport:?}: {e})",
            report.first().copied().unwrap_or(0)
        )
    })
}

/// OEM-button listener thread body: read vendor input reports forever,
/// decode, debounce, forward. Reopens the device on disconnect with backoff.
/// Exits only when the receiver is gone.
fn oem_listener_loop(tx: flume::Sender<OemEvent>) {
    let mut last_sent: HashMap<String, Instant> = HashMap::new();
    'reopen: loop {
        let device = match open_controller_device().map(|(device, _)| device) {
            Ok(d) => d,
            Err(e) => {
                crate::log!("OEM listener: {e:#}; retrying");
                std::thread::sleep(Duration::from_secs(2));
                continue;
            }
        };
        let mut buf = [0u8; 64];
        loop {
            match device.read_timeout(&mut buf, 500) {
                Ok(0) => continue, // timeout, no report
                Ok(n) => {
                    let Some(event) = asus::decode_oem_event(&buf[..n]) else {
                        continue; // gamepad/other report IDs share the interface
                    };
                    // CC/AC are momentary click codes; paddles repeat while
                    // held. Suppress repeats of the same press within 300 ms.
                    // Released is forwarded as-is; unbound Other codes are
                    // dropped here rather than spamming the UI.
                    let debounce_key = match event {
                        OemEvent::Pressed(_) | OemEvent::ArmouryHeld => Some(format!("{event:?}")),
                        OemEvent::Released => None,
                        OemEvent::Other(_) => continue,
                    };
                    if let Some(key) = debounce_key {
                        let now = Instant::now();
                        if last_sent
                            .get(&key)
                            .is_some_and(|t| now.duration_since(*t) < Duration::from_millis(300))
                        {
                            continue;
                        }
                        last_sent.insert(key, now);
                    }
                    if tx.send(event).is_err() {
                        return;
                    }
                }
                Err(e) => {
                    crate::log!("OEM listener read failed: {e}; reopening");
                    std::thread::sleep(Duration::from_secs(1));
                    continue 'reopen;
                }
            }
        }
    }
}

// ---------------------------------------------------------------------------
// ASUS services (SCM)
// ---------------------------------------------------------------------------

/// Owned service/SCM handle, closed on drop. Local to a call, never shared.
struct ServiceHandle(SC_HANDLE);

impl Drop for ServiceHandle {
    fn drop(&mut self) {
        // SAFETY: handle came from a successful OpenSCManager/OpenService and
        // is closed exactly once, here.
        unsafe {
            let _ = CloseServiceHandle(self.0);
        }
    }
}

fn open_scm() -> Result<ServiceHandle> {
    // SAFETY: NULL machine/database = local SCM, active database.
    unsafe { OpenSCManagerW(PCWSTR::null(), PCWSTR::null(), SC_MANAGER_CONNECT) }
        .map(ServiceHandle)
        .map_err(|e| {
            if is_admin_error(&e) {
                anyhow!("opening the service manager: {ADMIN_HINT}")
            } else {
                anyhow!("opening the service manager: {e}")
            }
        })
}

/// Open one service; `Ok(None)` = not installed.
fn open_service(scm: &ServiceHandle, name: &str, access: u32) -> Result<Option<ServiceHandle>> {
    let name_w = wide(name);
    // SAFETY: scm is a live SCM handle; name_w is NUL-terminated.
    match unsafe { OpenServiceW(scm.0, PCWSTR(name_w.as_ptr()), access) } {
        Ok(h) => Ok(Some(ServiceHandle(h))),
        Err(e) if win32_code(&e) == Some(ERROR_SERVICE_DOES_NOT_EXIST.0) => Ok(None),
        Err(e) if is_admin_error(&e) => {
            bail!("opening service {name}: {ADMIN_HINT}")
        }
        Err(e) => Err(anyhow!("opening service {name}: {e}")),
    }
}

fn start_type_label(t: SERVICE_START_TYPE) -> String {
    match t {
        SERVICE_BOOT_START => "Boot".into(),
        SERVICE_SYSTEM_START => "System".into(),
        SERVICE_AUTO_START => "Automatic".into(),
        SERVICE_DEMAND_START => "Manual".into(),
        SERVICE_DISABLED => "Disabled".into(),
        other => format!("Unknown ({})", other.0),
    }
}

fn service_state(scm: &ServiceHandle, name: &str) -> Result<ServiceState> {
    let Some(service) = open_service(scm, name, SERVICE_QUERY_STATUS | SERVICE_QUERY_CONFIG)?
    else {
        return Ok(ServiceState {
            name: name.to_string(),
            installed: false,
            running: false,
            start_type: "Not installed".into(),
        });
    };

    let mut status_buf = vec![0u8; std::mem::size_of::<SERVICE_STATUS_PROCESS>()];
    let mut needed: u32 = 0;
    // SAFETY: service is live; status_buf is exactly SERVICE_STATUS_PROCESS
    // sized and writable; `needed` is a valid out-param.
    unsafe {
        QueryServiceStatusEx(
            service.0,
            SC_STATUS_PROCESS_INFO,
            Some(&mut status_buf),
            &mut needed,
        )
    }
    .with_context(|| format!("querying status of service {name}"))?;
    // SAFETY: QueryServiceStatusEx filled status_buf with a
    // SERVICE_STATUS_PROCESS; the buffer is suitably sized and the struct is
    // plain-old-data, so reading it out unaligned is sound.
    let status: SERVICE_STATUS_PROCESS =
        unsafe { std::ptr::read_unaligned(status_buf.as_ptr() as *const _) };
    let running =
        status.dwCurrentState == SERVICE_RUNNING || status.dwCurrentState == SERVICE_START_PENDING;

    // QueryServiceConfigW: first call sizes the buffer.
    let mut needed: u32 = 0;
    // SAFETY: service is live; NULL buffer + 0 size is the documented sizing
    // call; `needed` receives the required size.
    let _ = unsafe { QueryServiceConfigW(service.0, None, 0, &mut needed) };
    let mut config_buf = vec![0u8; needed.max(1) as usize];
    // SAFETY: config_buf has `needed` writable bytes as the sizing call
    // reported; the config struct and its strings land inside it.
    unsafe {
        QueryServiceConfigW(
            service.0,
            Some(config_buf.as_mut_ptr() as *mut _),
            config_buf.len() as u32,
            &mut needed,
        )
    }
    .with_context(|| format!("querying config of service {name}"))?;
    // SAFETY: as above, the buffer now holds a QUERY_SERVICE_CONFIGW; we only
    // read dwStartType, a plain u32-wrapper field at a fixed offset.
    let start_type = unsafe {
        let config = &*(config_buf.as_ptr()
            as *const windows::Win32::System::Services::QUERY_SERVICE_CONFIGW);
        config.dwStartType
    };

    Ok(ServiceState {
        name: name.to_string(),
        installed: true,
        running,
        start_type: start_type_label(start_type),
    })
}

fn set_service_start_type(
    service: &ServiceHandle,
    name: &str,
    start: SERVICE_START_TYPE,
) -> Result<()> {
    // SAFETY: service is live; SERVICE_NO_CHANGE leaves type/error-control
    // alone; NULL strings leave path/group/dependencies/account/password/
    // display name unchanged, per ChangeServiceConfigW semantics.
    unsafe {
        ChangeServiceConfigW(
            service.0,
            ENUM_SERVICE_TYPE(SERVICE_NO_CHANGE),
            start,
            SERVICE_ERROR(SERVICE_NO_CHANGE),
            PCWSTR::null(),
            PCWSTR::null(),
            None,
            PCWSTR::null(),
            PCWSTR::null(),
            PCWSTR::null(),
            PCWSTR::null(),
        )
    }
    .map_err(|e| {
        if is_admin_error(&e) {
            anyhow!("changing start type of service {name}: {ADMIN_HINT}")
        } else {
            anyhow!("changing start type of service {name}: {e}")
        }
    })
}

fn stop_service(service: &ServiceHandle, name: &str) -> Result<()> {
    let mut status = SERVICE_STATUS::default();
    // SAFETY: service is live; `status` is a valid out-param.
    match unsafe { ControlService(service.0, SERVICE_CONTROL_STOP, &mut status) } {
        Ok(()) => Ok(()),
        // Already stopped is the goal state.
        Err(e) if win32_code(&e) == Some(ERROR_SERVICE_NOT_ACTIVE.0) => Ok(()),
        Err(e) if is_admin_error(&e) => bail!("stopping service {name}: {ADMIN_HINT}"),
        Err(e) => Err(anyhow!("stopping service {name}: {e}")),
    }
}

fn start_service(service: &ServiceHandle, name: &str) -> Result<()> {
    // SAFETY: service is live; no start arguments.
    match unsafe { StartServiceW(service.0, None) } {
        Ok(()) => Ok(()),
        Err(e) if win32_code(&e) == Some(ERROR_SERVICE_ALREADY_RUNNING.0) => Ok(()),
        Err(e) if is_admin_error(&e) => bail!("starting service {name}: {ADMIN_HINT}"),
        Err(e) => Err(anyhow!("starting service {name}: {e}")),
    }
}

// ---------------------------------------------------------------------------
// Installed-driver inventory (SetupAPI)
// ---------------------------------------------------------------------------

/// RAII device-info set.
struct DeviceInfoSet(HDEVINFO);

impl Drop for DeviceInfoSet {
    fn drop(&mut self) {
        // SAFETY: the set came from SetupDiGetClassDevsW and is destroyed
        // exactly once, here.
        unsafe {
            let _ = SetupDiDestroyDeviceInfoList(self.0);
        }
    }
}

fn utf16_bytes_to_units(bytes: &[u8]) -> Vec<u16> {
    bytes
        .chunks_exact(2)
        .map(|c| u16::from_le_bytes([c[0], c[1]]))
        .collect()
}

/// Registry property (hardware IDs = REG_MULTI_SZ, description = REG_SZ).
fn device_registry_property(
    set: HDEVINFO,
    data: &SP_DEVINFO_DATA,
    property: SETUP_DI_REGISTRY_PROPERTY,
) -> Option<Vec<u8>> {
    let mut buf = vec![0u8; 4096];
    let mut required: u32 = 0;
    // SAFETY: set/data identify a live device-info element; buf is writable
    // for its full length; `required` is a valid out-param.
    let first = unsafe {
        SetupDiGetDeviceRegistryPropertyW(
            set,
            data,
            property,
            None,
            Some(&mut buf),
            Some(&mut required),
        )
    };
    if first.is_err() {
        if required as usize <= buf.len() || required == 0 {
            return None;
        }
        buf = vec![0u8; required as usize];
        // SAFETY: as above, with the buffer resized to the reported size.
        unsafe {
            SetupDiGetDeviceRegistryPropertyW(
                set,
                data,
                property,
                None,
                Some(&mut buf),
                Some(&mut required),
            )
        }
        .ok()?;
    }
    buf.truncate(required as usize);
    Some(buf)
}

/// Driver version string via DEVPKEY_Device_DriverVersion.
fn device_driver_version(set: HDEVINFO, data: &SP_DEVINFO_DATA) -> Option<String> {
    let mut buf = vec![0u8; 512];
    let mut required: u32 = 0;
    let mut prop_type = Default::default();
    // SAFETY: set/data identify a live device-info element; the property key
    // is a static; buf is writable for its full length.
    let first = unsafe {
        SetupDiGetDevicePropertyW(
            set,
            data,
            &DEVPKEY_Device_DriverVersion,
            &mut prop_type,
            Some(&mut buf),
            Some(&mut required),
            0,
        )
    };
    if first.is_err() {
        if required as usize <= buf.len() || required == 0 {
            return None;
        }
        buf = vec![0u8; required as usize];
        // SAFETY: as above, with the buffer resized to the reported size.
        unsafe {
            SetupDiGetDevicePropertyW(
                set,
                data,
                &DEVPKEY_Device_DriverVersion,
                &mut prop_type,
                Some(&mut buf),
                Some(&mut required),
                0,
            )
        }
        .ok()?;
    }
    buf.truncate(required as usize);
    let version = wide_buf_to_string(&utf16_bytes_to_units(&buf));
    if version.is_empty() {
        None
    } else {
        Some(version)
    }
}

// ---------------------------------------------------------------------------
// WindowsHardware
// ---------------------------------------------------------------------------

pub struct WindowsHardware {
    atk: Atk,
    /// Cached controller HID handle + probed transport; reopened on error.
    hid: Option<(hidapi::HidDevice, HidTransport)>,
    /// Separate cached handle for RGB (0x5D) reports, which may live on
    /// a different HID collection than config reports.
    hid_rgb: Option<(hidapi::HidDevice, HidTransport)>,
    system_info: SystemInfo,
}

impl WindowsHardware {
    pub fn new() -> Self {
        let model_string = reg_read_string(
            HKEY_LOCAL_MACHINE,
            r"HARDWARE\DESCRIPTION\System\BIOS",
            "SystemProductName",
        )
        .unwrap_or_default();
        let bios_version = reg_read_string(
            HKEY_LOCAL_MACHINE,
            r"HARDWARE\DESCRIPTION\System\BIOS",
            "BIOSVersion",
        )
        .unwrap_or_default();
        let cpu_name = reg_read_string(
            HKEY_LOCAL_MACHINE,
            r"HARDWARE\DESCRIPTION\System\CentralProcessor\0",
            "ProcessorNameString",
        )
        .unwrap_or_default();
        WindowsHardware {
            atk: Atk::new(),
            hid: None,
            hid_rgb: None,
            system_info: SystemInfo {
                model: AllyModel::from_model_string(&model_string),
                model_string,
                bios_version,
                cpu_name,
            },
        }
    }

    /// Send one config report, reopening the HID device once on failure.
    fn send_report(&mut self, report: &[u8]) -> Result<()> {
        if self.hid.is_none() {
            self.hid = Some(open_controller_device()?);
        }
        let (device, transport) = self.hid.as_ref().expect("hid just opened");
        match send_report_once(device, *transport, report) {
            Ok(()) => Ok(()),
            Err(first) => {
                self.hid = None;
                let (device, transport) = open_controller_device().map_err(|_| first)?;
                let result = send_report_once(&device, transport, report);
                self.hid = Some((device, transport));
                result
            }
        }
    }

    /// Send a sequence of config reports with a small gap; the MCU drops
    /// back-to-back binding writes if they arrive too fast (G-Helper and
    /// Handheld Companion both pace them).
    fn send_reports(&mut self, reports: &[Vec<u8>]) -> Result<()> {
        for (i, report) in reports.iter().enumerate() {
            if i > 0 {
                std::thread::sleep(Duration::from_millis(5));
            }
            self.send_report(report)?;
        }
        Ok(())
    }
}

impl Default for WindowsHardware {
    fn default() -> Self {
        Self::new()
    }
}

/// ACPI endpoint for the brightness hotkey steps (G-Helper): 0x10 = up,
/// 0x20 = down. Not in `asus::dev` because it is a hotkey event, not a
/// setting.
const DEV_BRIGHTNESS_STEP: u32 = 0x0010_0021;

impl Hardware for WindowsHardware {
    fn system_info(&self) -> SystemInfo {
        self.system_info.clone()
    }

    fn sensors(&mut self) -> Result<Sensors> {
        let mut sensors = Sensors::default();

        let mut status = SYSTEM_POWER_STATUS::default();
        // SAFETY: `status` is a valid out-param.
        if unsafe { GetSystemPowerStatus(&mut status) }.is_ok() {
            sensors.on_ac = status.ACLineStatus == 1;
            // BatteryFlag bit 3 (8) = charging.
            sensors.charging = status.BatteryFlag & 8 != 0;
            sensors.battery_percent = if status.BatteryLifePercent <= 100 {
                Some(status.BatteryLifePercent)
            } else {
                None // 255 = unknown
            };
        }
        // battery_w: no reliable source without the battery IOCTLs / WMI;
        // left None rather than guessed.
        // TODO: IOCTL_BATTERY_QUERY_STATUS rate if the UI wants watts.

        // ACPI sensors are best-effort: a missing driver still yields battery
        // state above, and unsupported endpoints are probe-cached in Atk.
        let temp = |atk: &mut Atk, id: u32| -> Option<f32> {
            atk.get_scalar(id)
                .filter(|v| (1..=120).contains(v))
                .map(|v| v as f32)
        };
        sensors.cpu_temp_c = temp(&mut self.atk, asus::dev::CPU_TEMP);
        sensors.gpu_temp_c = temp(&mut self.atk, asus::dev::GPU_TEMP);
        let fan = |atk: &mut Atk, id: u32| -> Option<u32> {
            let masked = atk.get_scalar(id)? & 0xFFFF;
            if masked > 120 {
                None // implausible: endpoint returning something else
            } else {
                Some(masked as u32 * 100)
            }
        };
        sensors.cpu_fan_rpm = fan(&mut self.atk, asus::dev::CPU_FAN_RPM);
        sensors.gpu_fan_rpm = fan(&mut self.atk, asus::dev::GPU_FAN_RPM);

        Ok(sensors)
    }

    fn apply_profile(&mut self, mode: PerfMode, profile: &ModeProfile) -> Result<()> {
        // Attempt every step even if one fails (e.g. fan curves unsupported
        // shouldn't block TDP), then report the failures together.
        let mut errors: Vec<String> = Vec::new();
        let push = |errors: &mut Vec<String>, r: Result<()>, what: &str| {
            if let Err(e) = r {
                let msg = format!("{what}: {e:#}");
                if !errors.contains(&msg) {
                    errors.push(msg);
                }
            }
        };

        // 1. BIOS operating mode, then give the EC a moment to settle before
        //    overriding its limits/curves (G-Helper's order).
        let r = self.atk.set_scalar(asus::dev::PERF_MODE, mode.acpi_value());
        push(&mut errors, r, "performance mode");
        std::thread::sleep(Duration::from_millis(100));

        // 2. Fan curves.
        // TODO(verify-on-device): G-Helper also writes the fan-range
        // endpoints (CPU/GPU_FAN_RANGE) from the curve endpoints scaled
        // *255/100, but the packing of min/max into that scalar is not
        // verified here, so we deliberately don't write them yet — a wrong
        // range could pin the fans. Curves alone are the documented path.
        if let Some((mut cpu, mut gpu)) = profile.effective_fan_curves() {
            cpu.sanitise();
            gpu.sanitise();
            let r = self.atk.set_bytes(asus::dev::CPU_FAN_CURVE, &cpu.payload());
            push(&mut errors, r, "CPU fan curve");
            let r = self.atk.set_bytes(asus::dev::GPU_FAN_CURVE, &gpu.payload());
            push(&mut errors, r, "GPU fan curve");
        }

        // 3. Power limits.
        if profile.apply_power_limits {
            let limits = profile.limits;
            for (id, watts, what) in [
                (asus::dev::SPL, limits.spl, "SPL"),
                (asus::dev::SPPT, limits.sppt, "sPPT"),
                (asus::dev::FPPT, limits.fppt, "fPPT"),
            ] {
                let r = self.atk.set_scalar(id, watts as u32);
                push(&mut errors, r, what);
            }
        }

        // 4. Windows power overlay + CPU boost: best effort, never fails the
        //    profile (the ACPI settings above are the ones that matter).
        if let Err(e) = apply_windows_power(profile.windows_power, profile.cpu_boost) {
            crate::log!("Windows power settings: {e:#}");
        }

        if errors.is_empty() {
            Ok(())
        } else {
            bail!("{}", errors.join("; "))
        }
    }

    fn set_battery_limit(&mut self, percent: u8) -> Result<()> {
        if percent == 0 || percent > 100 {
            bail!("battery limit {percent}% is out of range (1-100)");
        }
        self.atk
            .set_scalar(asus::dev::BATTERY_LIMIT, percent as u32)
            .context("setting the battery charge limit")?;
        // Mirror into the ASUS registry value Armoury Crate reads, so the
        // limit survives AC/their UI re-asserting it. Needs admin under HKLM;
        // failure is fine, the ACPI write above is authoritative.
        // TODO(verify-on-device): confirm ChargingRate is the raw percent.
        let _ = reg_write_dword(
            HKEY_LOCAL_MACHINE,
            r"SOFTWARE\ASUS\ASUS System Control Interface\AsusOptimization\ASUS Keyboard Hotkeys",
            "ChargingRate",
            percent as u32,
        );
        Ok(())
    }

    fn display_info(&mut self) -> Result<DisplayInfo> {
        let name = primary_display_name()?;
        let current = current_mode(&name)?;
        let modes = enumerated_modes(&name);
        let mut available_modes: Vec<_> = modes
            .iter()
            .filter(|mode| mode.dmBitsPerPel == current.dmBitsPerPel)
            .map(|mode| DisplayMode {
                width: mode.dmPelsWidth,
                height: mode.dmPelsHeight,
                refresh_hz: mode.dmDisplayFrequency,
            })
            .collect();
        available_modes.push(DisplayMode {
            width: current.dmPelsWidth,
            height: current.dmPelsHeight,
            refresh_hz: current.dmDisplayFrequency,
        });
        available_modes.sort_unstable();
        available_modes.dedup();

        let max_refresh_hz = available_modes
            .iter()
            .filter(|mode| mode.width == current.dmPelsWidth && mode.height == current.dmPelsHeight)
            .map(|mode| mode.refresh_hz)
            .max()
            .unwrap_or(current.dmDisplayFrequency);
        Ok(DisplayInfo {
            width: current.dmPelsWidth,
            height: current.dmPelsHeight,
            refresh_hz: current.dmDisplayFrequency,
            max_refresh_hz,
            modes: available_modes,
        })
    }

    fn set_refresh_hz(&mut self, hz: u32) -> Result<()> {
        let name = primary_display_name()?;
        let current = current_mode(&name)?;
        if current.dmDisplayFrequency == hz {
            return Ok(());
        }
        let modes = enumerated_modes(&name);
        let mode = modes
            .iter()
            .find(|m| {
                m.dmPelsWidth == current.dmPelsWidth
                    && m.dmPelsHeight == current.dmPelsHeight
                    && m.dmBitsPerPel == current.dmBitsPerPel
                    && m.dmDisplayFrequency == hz
            })
            .ok_or_else(|| {
                anyhow!(
                    "{} Hz is not available at {}x{} (available: {} Hz)",
                    hz,
                    current.dmPelsWidth,
                    current.dmPelsHeight,
                    available_hz(&modes, current.dmPelsWidth, current.dmPelsHeight)
                        .iter()
                        .map(|h| h.to_string())
                        .collect::<Vec<_>>()
                        .join(", ")
                )
            })?;
        set_mode(&name, mode)
    }

    fn set_resolution(&mut self, width: u32, height: u32, hz: u32) -> Result<()> {
        let name = primary_display_name()?;
        let current = current_mode(&name)?;
        let modes = enumerated_modes(&name);
        let mode = modes
            .iter()
            .find(|m| {
                m.dmPelsWidth == width
                    && m.dmPelsHeight == height
                    && m.dmBitsPerPel == current.dmBitsPerPel
                    && m.dmDisplayFrequency == hz
            })
            .ok_or_else(|| {
                let rates = available_hz(&modes, width, height);
                if rates.is_empty() {
                    anyhow!("resolution {width}x{height} is not available on this display")
                } else {
                    anyhow!(
                        "{width}x{height} @ {hz} Hz is not available (available: {} Hz)",
                        rates
                            .iter()
                            .map(|h| h.to_string())
                            .collect::<Vec<_>>()
                            .join(", ")
                    )
                }
            })?;
        set_mode(&name, mode)
    }

    fn apply_controller(
        &mut self,
        settings: &Settings,
        effective_mode: ControllerMode,
    ) -> Result<()> {
        if effective_mode == ControllerMode::Skip {
            return Ok(());
        }
        // Auto should already be resolved by the caller; if it slips through,
        // gamepad is the safe firmware mode.
        let effective = if effective_mode == ControllerMode::Auto {
            ControllerMode::Gamepad
        } else {
            effective_mode
        };
        let firmware_mode = effective.firmware_value().ok_or_else(|| {
            anyhow!(
                "controller mode {} has no firmware value",
                effective.label()
            )
        })?;
        let desktop = effective == ControllerMode::Mouse;

        let mut reports: Vec<Vec<u8>> = vec![
            asus::wake_report(),
            asus::controller_mode_report(firmware_mode).to_vec(),
        ];
        for zone in asus::all_binding_reports(&settings.bindings, desktop)
            .map_err(|e| anyhow!("encoding controller bindings: {e}"))?
        {
            reports.push(zone.to_vec());
        }
        reports.push(asus::turbo_report(&settings.turbo_ms).to_vec());
        reports.push(asus::stick_deadzone_report(&settings.deadzones).to_vec());
        reports.push(asus::trigger_deadzone_report(&settings.deadzones).to_vec());
        reports.push(asus::vibration_report(settings.vibration).to_vec());
        reports.push(asus::flush_report().to_vec());
        self.send_reports(&reports)
            .context("applying controller settings")
    }

    fn set_rgb(&mut self, rgb: &RgbSettings) -> Result<()> {
        let reports = asus::rgb_reports(rgb);
        if self.hid_rgb.is_none() {
            // Probe collections with an actual RGB report: the config
            // collection rejects 0x5D on the Ally X.
            self.hid_rgb = Some(open_device_for(&reports[0]).context("opening RGB HID interface")?);
        }
        let (device, transport) = self.hid_rgb.as_ref().expect("rgb hid just opened");
        for (i, report) in reports.iter().enumerate() {
            if i > 0 {
                std::thread::sleep(Duration::from_millis(5));
            }
            if let Err(e) = send_report_once(device, *transport, report) {
                self.hid_rgb = None;
                return Err(e).context("applying stick RGB");
            }
        }
        Ok(())
    }

    fn asus_services(&mut self) -> Result<Vec<ServiceState>> {
        let scm = open_scm()?;
        let mut states = Vec::new();
        for name in asus::ASUS_SERVICES_DISABLE
            .iter()
            .chain(asus::ASUS_SERVICES_MANUAL)
        {
            states.push(service_state(&scm, name)?);
        }
        Ok(states)
    }

    fn set_asus_services_stopped(&mut self, stopped: bool) -> Result<()> {
        let scm = open_scm()?;
        let mut errors: Vec<String> = Vec::new();
        let access = SERVICE_STOP | SERVICE_START | SERVICE_CHANGE_CONFIG | SERVICE_QUERY_STATUS;

        if stopped {
            // Disable-list -> Disabled, manual-list -> Manual; stop all.
            let plan: Vec<(&str, SERVICE_START_TYPE)> = asus::ASUS_SERVICES_DISABLE
                .iter()
                .map(|n| (*n, SERVICE_DISABLED))
                .chain(
                    asus::ASUS_SERVICES_MANUAL
                        .iter()
                        .map(|n| (*n, SERVICE_DEMAND_START)),
                )
                .collect();
            for (name, start_type) in plan {
                match open_service(&scm, name, access) {
                    Ok(Some(service)) => {
                        if let Err(e) = stop_service(&service, name) {
                            errors.push(format!("{e:#}"));
                        }
                        if let Err(e) = set_service_start_type(&service, name, start_type) {
                            errors.push(format!("{e:#}"));
                        }
                    }
                    Ok(None) => {} // not installed: nothing to stop
                    Err(e) => errors.push(format!("{e:#}")),
                }
            }
        } else {
            // Restore: everything back to Manual, and start the core services
            // Armoury Crate needs to function again.
            for name in asus::ASUS_SERVICES_DISABLE
                .iter()
                .chain(asus::ASUS_SERVICES_MANUAL)
            {
                match open_service(&scm, name, access) {
                    Ok(Some(service)) => {
                        if let Err(e) = set_service_start_type(&service, name, SERVICE_DEMAND_START)
                        {
                            errors.push(format!("{e:#}"));
                        }
                    }
                    Ok(None) => {}
                    Err(e) => errors.push(format!("{e:#}")),
                }
            }
            for name in [
                "ArmouryCrateService",
                "ArmouryCrateSEService",
                "LightingService",
                "ASUSOptimization",
            ] {
                match open_service(&scm, name, access) {
                    Ok(Some(service)) => {
                        if let Err(e) = start_service(&service, name) {
                            errors.push(format!("{e:#}"));
                        }
                    }
                    Ok(None) => {}
                    Err(e) => errors.push(format!("{e:#}")),
                }
            }
        }

        if errors.is_empty() {
            Ok(())
        } else {
            // Dedupe (e.g. the admin hint repeated per service).
            let mut seen = HashSet::new();
            errors.retain(|e| seen.insert(e.clone()));
            bail!("{}", errors.join("; "))
        }
    }

    fn installed_drivers(&mut self) -> Result<Vec<InstalledDriver>> {
        // SAFETY: NULL class GUID + NULL enumerator with DIGCF_ALLCLASSES
        // enumerates every present device; no parent window.
        let set = unsafe {
            SetupDiGetClassDevsW(None, PCWSTR::null(), None, DIGCF_PRESENT | DIGCF_ALLCLASSES)
        }
        .context("enumerating installed devices")?;
        let set = DeviceInfoSet(set);

        let mut drivers = Vec::new();
        let mut seen: HashSet<(String, String, String)> = HashSet::new();
        for index in 0.. {
            let mut data = SP_DEVINFO_DATA {
                cbSize: std::mem::size_of::<SP_DEVINFO_DATA>() as u32,
                ..Default::default()
            };
            // SAFETY: set is live; `data` is a valid out-param with cbSize
            // set. An error (ERROR_NO_MORE_ITEMS) ends enumeration.
            if unsafe { SetupDiEnumDeviceInfo(set.0, index, &mut data) }.is_err() {
                break;
            }
            // Best effort per device: the update matcher needs hardware IDs
            // and a version; anything missing either is useless to it.
            let Some(hw_bytes) = device_registry_property(set.0, &data, SPDRP_HARDWAREID) else {
                continue;
            };
            let hardware_ids: Vec<String> = utf16_bytes_to_units(&hw_bytes)
                .split(|&u| u == 0)
                .map(|part| String::from_utf16_lossy(part).trim().to_string())
                .filter(|s| !s.is_empty())
                .collect();
            if hardware_ids.is_empty() {
                continue;
            }
            let Some(version) = device_driver_version(set.0, &data) else {
                continue;
            };
            let name = device_registry_property(set.0, &data, SPDRP_DEVICEDESC)
                .map(|b| wide_buf_to_string(&utf16_bytes_to_units(&b)))
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| hardware_ids[0].clone());
            let key = (name.clone(), version.clone(), hardware_ids.join(";"));
            if seen.insert(key) {
                drivers.push(InstalledDriver {
                    name,
                    version,
                    hardware_ids,
                });
            }
        }
        Ok(drivers)
    }

    fn mcu_version(&mut self) -> Option<String> {
        reg_read_string(
            HKEY_LOCAL_MACHINE,
            r"SOFTWARE\ASUS\FWVersion\ROGMCUFW",
            "Main FW version",
        )
        .or_else(|| {
            reg_read_string(
                HKEY_LOCAL_MACHINE,
                r"SOFTWARE\ASUS\FWVersion\ROGMCUFW",
                "FW version",
            )
        })
    }

    fn brightness_step(&mut self, up: bool) -> Result<()> {
        self.atk
            .require_supported(DEV_BRIGHTNESS_STEP, "brightness control")?;
        self.atk
            .set_scalar(DEV_BRIGHTNESS_STEP, if up { 0x10 } else { 0x20 })
            .context("stepping brightness")
    }

    fn set_apu_vram(&mut self, gb: Option<u8>) -> Result<()> {
        let value = asus::apu_vram_value(gb).ok_or_else(|| {
            anyhow!("APU VRAM size {gb:?} GB is not a supported option (Auto or 1-8 GB)")
        })?;
        self.atk
            .require_supported(asus::dev::APU_VRAM, "APU VRAM allocation")?;
        self.atk
            .set_scalar(asus::dev::APU_VRAM, value)
            .context("setting APU VRAM allocation (takes effect after reboot)")
    }

    fn set_boot_sound(&mut self, on: bool) -> Result<()> {
        self.atk
            .require_supported(asus::dev::BOOT_SOUND, "boot sound")?;
        // TODO(verify-on-device): 1 = on / 0 = off assumed from G-Helper.
        self.atk
            .set_scalar(asus::dev::BOOT_SOUND, on as u32)
            .context("setting boot sound")
    }

    fn set_status_led(&mut self, on: bool) -> Result<()> {
        self.atk
            .require_supported(asus::dev::STATUS_LED, "status LED")?;
        // TODO(verify-on-device): 1 = on / 0 = off assumed; some ASUS
        // firmware uses a mode enum here instead.
        self.atk
            .set_scalar(asus::dev::STATUS_LED, on as u32)
            .context("setting status LED")
    }

    fn set_autostart(&mut self, on: bool, background: bool) -> Result<()> {
        const RUN_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
        if on {
            let exe = std::env::current_exe().context("finding the ally-ally executable path")?;
            let command = format!(
                "\"{}\"{}",
                exe.display(),
                if background { " --background" } else { "" }
            );
            reg_write_string(HKEY_CURRENT_USER, RUN_KEY, "ally-ally", &command)
                .context("enabling autostart")
        } else {
            reg_delete_value(HKEY_CURRENT_USER, RUN_KEY, "ally-ally").context("disabling autostart")
        }
    }

    fn autostart_enabled(&mut self) -> bool {
        reg_read_string(
            HKEY_CURRENT_USER,
            r"Software\Microsoft\Windows\CurrentVersion\Run",
            "ally-ally",
        )
        .is_some()
    }

    fn foreground_is_fullscreen_app(&mut self) -> bool {
        // SAFETY: no arguments; returns NULL when no window is foreground.
        let hwnd = unsafe { GetForegroundWindow() };
        if hwnd.is_invalid() {
            return false;
        }
        let mut pid: u32 = 0;
        // SAFETY: hwnd is a live window handle; `pid` is a valid out-param.
        unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
        // SAFETY: no arguments.
        if pid == unsafe { GetCurrentProcessId() } {
            return false; // the daemon itself
        }
        if process_image_name(pid).is_some_and(|name| {
            name.eq_ignore_ascii_case("ally-ally.exe")
                || name.eq_ignore_ascii_case("ally-ally-daemon.exe")
        }) {
            return false; // our own UI (separate process since the split)
        }
        // SAFETY: hwnd is live; both are pure queries.
        if unsafe { IsIconic(hwnd) }.as_bool() || !unsafe { IsWindowVisible(hwnd) }.as_bool() {
            return false;
        }
        let mut class_buf = [0u16; 256];
        // SAFETY: hwnd is live; class_buf is writable for its full length.
        let class_len = unsafe { GetClassNameW(hwnd, &mut class_buf) };
        if class_len > 0 {
            let class = wide_buf_to_string(&class_buf[..class_len as usize]);
            // Shell surfaces cover the monitor but are not games.
            if matches!(
                class.as_str(),
                "Progman" | "WorkerW" | "Shell_TrayWnd" | "Shell_SecondaryTrayWnd" | "Button"
            ) {
                return false;
            }
        }
        let mut rect = RECT::default();
        // SAFETY: hwnd is live; `rect` is a valid out-param.
        if unsafe { GetWindowRect(hwnd, &mut rect) }.is_err() {
            return false;
        }
        // SAFETY: hwnd is live; NEAREST always yields a monitor.
        let monitor = unsafe { MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST) };
        let mut info = MONITORINFO {
            cbSize: std::mem::size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        // SAFETY: monitor is live; `info` is a valid out-param with cbSize set.
        if !unsafe { GetMonitorInfoW(monitor, &mut info) }.as_bool() {
            return false;
        }
        let m = info.rcMonitor;
        // Covers the whole monitor (2 px tolerance for borderless windows
        // that sit a pixel inside).
        rect.left <= m.left + 2
            && rect.top <= m.top + 2
            && rect.right >= m.right - 2
            && rect.bottom >= m.bottom - 2
            && rect.right > rect.left
            && rect.bottom > rect.top
    }

    fn spawn_oem_listener(&mut self, tx: flume::Sender<OemEvent>) -> Result<()> {
        std::thread::Builder::new()
            .name("ally-ally-oem".into())
            .spawn(move || oem_listener_loop(tx))
            .context("spawning the OEM button listener thread")?;
        Ok(())
    }
}
