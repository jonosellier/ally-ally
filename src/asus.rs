//! ASUS protocol constants and pure report builders.
//!
//! Everything here is platform-independent byte construction so it can be
//! unit-tested anywhere. The transports that carry these bytes (ATKACPI
//! DeviceIoControl, HID feature reports) live in `hw::windows`.
//!
//! Sources: G-Helper (`AsusACPI.cs`, `Ally/AllyControl.cs`, `USB/AsusHid.cs`),
//! Handheld Companion (`ROGAlly.cs`), hhd, and the Linux `asus-wmi` /
//! `hid-asus` drivers. See `docs/hardware-notes.md` for what is verified
//! versus inferred, and the list of things that still need on-device checks.

use crate::model::{Binding, Bindings, ControlId, Deadzones, OemButton, RgbMode, RgbSettings};

/// ASUS ACPI device IDs (`DEVS` = write, `DSTS` = read/probe).
pub mod dev {
    pub const PERF_MODE: u32 = 0x0012_0075;
    pub const SPL: u32 = 0x0012_00A3;
    pub const SPPT: u32 = 0x0012_00A0;
    pub const FPPT: u32 = 0x0012_00C1;
    pub const BATTERY_LIMIT: u32 = 0x0012_0057;
    pub const BATTERY_DISCHARGE: u32 = 0x0012_005A;
    pub const CPU_TEMP: u32 = 0x0012_0094;
    pub const GPU_TEMP: u32 = 0x0012_0097;
    pub const CPU_FAN_RPM: u32 = 0x0011_0013;
    pub const GPU_FAN_RPM: u32 = 0x0011_0014;
    pub const CPU_FAN_RANGE: u32 = 0x0011_0022;
    pub const GPU_FAN_RANGE: u32 = 0x0011_0023;
    pub const CPU_FAN_CURVE: u32 = 0x0011_0024;
    pub const GPU_FAN_CURVE: u32 = 0x0011_0025;
    pub const CPU_FAN_FLOOR: u32 = 0x0011_0026;
    pub const GPU_FAN_FLOOR: u32 = 0x0011_0027;
    pub const FAN_HYSTERESIS: u32 = 0x0011_0034;
    pub const PANEL_OVERDRIVE: u32 = 0x0005_0019;
    pub const PANEL_OVERDRIVE_SUPPORTED: u32 = 0x0005_0020;
    pub const APU_VRAM: u32 = 0x0006_00C1;
    pub const STATUS_LED: u32 = 0x0006_00C2;
    pub const BOOT_SOUND: u32 = 0x0013_0022;
    pub const CHARGER_MODE: u32 = 0x0012_006C;
}

/// ATKACPI transport constants.
pub mod atk {
    pub const DEVICE_PATH: &str = r"\\.\ATKACPI";
    pub const IOCTL: u32 = 0x0022_240C;
    /// ASCII method names as little-endian u32.
    pub const METHOD_DEVS: u32 = 0x5356_4544; // "DEVS"
    pub const METHOD_DSTS: u32 = 0x5354_5344; // "DSTS"
    pub const METHOD_INIT: u32 = 0x5449_4E49; // "INIT"
    /// `DSTS` results carry this presence bit; value = raw - 0x10000 and a
    /// negative result means "endpoint not supported".
    pub const PRESENCE_BIT: i32 = 0x10000;
}

/// Build an ATKACPI input buffer: `[method u32][args_len u32][args...]`.
pub fn atk_buffer(method: u32, args: &[u8]) -> Vec<u8> {
    let mut buf = Vec::with_capacity(8 + args.len());
    buf.extend_from_slice(&method.to_le_bytes());
    buf.extend_from_slice(&(args.len() as u32).to_le_bytes());
    buf.extend_from_slice(args);
    buf
}

pub fn atk_set_scalar(device_id: u32, value: u32) -> Vec<u8> {
    let mut args = Vec::with_capacity(8);
    args.extend_from_slice(&device_id.to_le_bytes());
    args.extend_from_slice(&value.to_le_bytes());
    atk_buffer(atk::METHOD_DEVS, &args)
}

pub fn atk_set_bytes(device_id: u32, payload: &[u8]) -> Vec<u8> {
    let mut args = Vec::with_capacity(4 + payload.len());
    args.extend_from_slice(&device_id.to_le_bytes());
    args.extend_from_slice(payload);
    atk_buffer(atk::METHOD_DEVS, &args)
}

pub fn atk_get_scalar(device_id: u32) -> Vec<u8> {
    let mut args = Vec::with_capacity(8);
    args.extend_from_slice(&device_id.to_le_bytes());
    args.extend_from_slice(&0u32.to_le_bytes());
    atk_buffer(atk::METHOD_DSTS, &args)
}

/// Interpret a `DSTS` output buffer. `None` = unsupported endpoint.
pub fn atk_parse_get(out: &[u8]) -> Option<i32> {
    if out.len() < 4 {
        return None;
    }
    let raw = i32::from_le_bytes(out[..4].try_into().ok()?);
    let value = raw - atk::PRESENCE_BIT;
    if value < 0 { None } else { Some(value) }
}

/// APU VRAM encoding for `dev::APU_VRAM`. `None` (Auto) writes 0; fixed
/// sizes write `0x100 | enum` where the enum order is ASUS's, not numeric.
pub fn apu_vram_value(gb: Option<u8>) -> Option<u32> {
    match gb {
        None => Some(0),
        Some(gb) => {
            // index of gb in [0,2,3,4,5,7,8,9,6] for gb in 1..=8
            let table = [0u32, 2, 3, 4, 5, 7, 8, 9, 6];
            if (1..=8).contains(&gb) {
                Some(0x100 | table[gb as usize])
            } else {
                None
            }
        }
    }
}

/// Controller MCU HID constants.
pub mod hid {
    pub const ASUS_VID: u16 = 0x0B05;
    /// Original Ally vendor/config device ("N-KEY Device").
    pub const ALLY_PID: u16 = 0x1ABE;
    /// Ally X controller (gamepad + vendor config on one PID).
    pub const ALLY_X_PID: u16 = 0x1B4C;
    /// Report ID for controller config + OEM button events.
    pub const INPUT_ID: u8 = 0x5A;
    /// Report ID for stick-ring RGB (Aura).
    pub const AURA_ID: u8 = 0x5D;
    /// Vendor collection usage page / usage (from hhd).
    pub const USAGE_PAGE: u16 = 0xFF31;
    pub const USAGE: u16 = 0x0080;
}

/// Wake/init feature report: `[0x5A, "ASUS Tech.Inc."]`.
pub fn wake_report() -> Vec<u8> {
    let mut r = vec![hid::INPUT_ID];
    r.extend_from_slice(b"ASUS Tech.Inc.");
    r
}

/// Controller mode: 1 = gamepad, 2 = WASD, 3 = mouse/desktop.
pub fn controller_mode_report(mode: u8) -> [u8; 5] {
    [hid::INPUT_ID, 0xD1, 0x01, 0x01, mode]
}

/// Flush/apply pending config.
pub fn flush_report() -> [u8; 4] {
    [hid::INPUT_ID, 0xD1, 0x0A, 0x01]
}

/// Enable/disable the embedded Xbox controller interface.
pub fn xbox_interface_report(enabled: bool) -> [u8; 5] {
    [
        hid::INPUT_ID,
        0xD1,
        0x0B,
        0x01,
        if enabled { 0x01 } else { 0x02 },
    ]
}

pub fn stick_deadzone_report(d: &Deadzones) -> [u8; 8] {
    [
        hid::INPUT_ID,
        0xD1,
        0x04,
        0x04,
        d.ls_min,
        d.ls_max,
        d.rs_min,
        d.rs_max,
    ]
}

pub fn trigger_deadzone_report(d: &Deadzones) -> [u8; 8] {
    [
        hid::INPUT_ID,
        0xD1,
        0x05,
        0x04,
        d.lt_min,
        d.lt_max,
        d.rt_min,
        d.rt_max,
    ]
}

pub fn vibration_report(percent: u8) -> [u8; 6] {
    let v = percent.min(100);
    [hid::INPUT_ID, 0xD1, 0x06, 0x02, v, v]
}

/// Gamepad button codes (binding type 0x01, code at block byte 1).
pub fn gamepad_code(name: &str) -> Option<u8> {
    Some(match name {
        "A" => 0x01,
        "B" => 0x02,
        "X" => 0x03,
        "Y" => 0x04,
        "LB" => 0x05,
        "RB" => 0x06,
        "L3" => 0x07,
        "R3" => 0x08,
        "DPadUp" => 0x09,
        "DPadDown" => 0x0A,
        "DPadLeft" => 0x0B,
        "DPadRight" => 0x0C,
        "LT" => 0x0D,
        "RT" => 0x0E,
        "View" => 0x11,
        "Menu" => 0x12,
        "Xbox" => 0x13,
        _ => return None,
    })
}

/// Keyboard codes (binding type 0x02, code at block byte 2). These are
/// ASUS/PS2-set-2-like scan codes, not USB HID usages. Table from G-Helper's
/// binding list; F17/F18 from Handheld Companion/hhd (used to surface the
/// paddles as distinct keys).
pub fn keyboard_code(name: &str) -> Option<u8> {
    Some(match name {
        "Esc" => 0x76,
        "F1" => 0x05,
        "F2" => 0x06,
        "F3" => 0x04,
        "F4" => 0x0C,
        "F5" => 0x03,
        "F6" => 0x0B,
        "F7" => 0x80,
        "F8" => 0x0A,
        "F9" => 0x01,
        "F10" => 0x09,
        "F11" => 0x78,
        "F12" => 0x07,
        "F17" => 0x28,
        "F18" => 0x30,
        "`" => 0x0E,
        "1" => 0x16,
        "2" => 0x1E,
        "3" => 0x26,
        "4" => 0x25,
        "5" => 0x2E,
        "6" => 0x36,
        "7" => 0x3D,
        "8" => 0x3E,
        "9" => 0x46,
        "0" => 0x45,
        "-" => 0x4E,
        "=" => 0x55,
        "Backspace" => 0x66,
        "Tab" => 0x0D,
        "Q" => 0x15,
        "W" => 0x1D,
        "E" => 0x24,
        "R" => 0x2D,
        "T" => 0x2C,
        "Y" => 0x35,
        "U" => 0x3C,
        "I" => 0x43,
        "O" => 0x44,
        "P" => 0x4D,
        "[" => 0x54,
        "]" => 0x5B,
        "\\" | "|" => 0x5D,
        "Caps" => 0x58,
        "A" => 0x1C,
        "S" => 0x1B,
        "D" => 0x23,
        "F" => 0x2B,
        "G" => 0x34,
        "H" => 0x33,
        "J" => 0x3B,
        "K" => 0x42,
        "L" => 0x4B,
        ";" => 0x4C,
        "'" => 0x52,
        "Enter" => 0x5A,
        "Shift" => 0x88,
        "Z" => 0x1A,
        "X" => 0x22,
        "C" => 0x21,
        "V" => 0x2A,
        "B" => 0x32,
        "N" => 0x31,
        "M" => 0x3A,
        "," => 0x41,
        "." => 0x49,
        "/" => 0x4A,
        "Ctrl" => 0x8C,
        "Win" => 0x82,
        "Alt" => 0x8A,
        "Space" => 0x29,
        "MenuKey" => 0x84,
        "RShift" => 0x89,
        "RAlt" => 0x8B,
        "RCtrl" => 0x8D,
        "Insert" => 0xC2,
        "Delete" => 0xC0,
        "Home" => 0x94,
        "End" => 0x95,
        "PgUp" => 0x96,
        "PgDn" => 0x97,
        "Up" => 0x98,
        "Down" => 0x99,
        "Left" => 0x9A,
        "Right" => 0x9B,
        "PrintScreen" => 0xC3,
        "Pause" => 0x91,
        "ScrollLock" => 0x7E,
        "NumLock" => 0x77,
        // The paddles' own default codes.
        "M1" => 0x8F,
        "M2" => 0x8E,
        _ => return None,
    })
}

/// Mouse codes (binding type 0x03, code at block byte 4).
pub fn mouse_code(name: &str) -> Option<u8> {
    Some(match name {
        "left" => 0x01,
        "right" => 0x02,
        "middle" => 0x03,
        "scroll_up" => 0x04,
        "scroll_down" => 0x05,
        _ => return None,
    })
}

/// Consumer/system codes (binding type 0x05, code at block byte 3).
/// Only values seen in G-Helper's binding list; there is no known
/// mute/play-pause code in this table.
pub fn media_code(name: &str) -> Option<u8> {
    Some(match name {
        "mic_off" => 0x01,
        "vol_down" => 0x02,
        "vol_up" => 0x03,
        "show_keyboard" => 0x19,
        "start_recording" => 0x1E,
        _ => return None,
    })
}

/// Macro chords (binding type 0x04): a count byte then that many keyboard
/// codes, stored from block byte 5. The Ctrl+Shift+Alt+F-key ones are the
/// hotkeys ASUS firmware/G-Helper listen for.
pub fn macro_chord(name: &str) -> Option<&'static [u8]> {
    // 8C=Ctrl 88=Shift 8A=Alt 82=Win
    Some(match name {
        "fps_limit" => &[0x8C, 0x88, 0x8A, 0x01], // Ctrl+Shift+Alt+F9-code
        "xgm_toggle" => &[0x8C, 0x88, 0x8A, 0x04],
        "brightness_down" => &[0x8C, 0x88, 0x8A, 0x05],
        "brightness_up" => &[0x8C, 0x88, 0x8A, 0x06],
        "touchscreen" => &[0x8C, 0x88, 0x8A, 0x0B],
        "controller_mode" => &[0x8C, 0x88, 0x8A, 0x0C],
        "overlay" => &[0x8C, 0x88, 0x8A, 0x44],
        "screenshot" => &[0x82, 0x88, 0x1B], // Win+Shift+S
        "show_desktop" => &[0x82, 0x23],     // Win+D
        "task_view" => &[0x82, 0x0D],        // Win+Tab
        "alt_tab" => &[0x8A, 0x0D],
        "shift_tab" => &[0x88, 0x0D],
        "task_manager" => &[0x8C, 0x88, 0x76], // Ctrl+Shift+Esc
        "close_window" => &[0x8A, 0x0C],       // Alt+F4
        _ => return None,
    })
}

/// Encode one binding into its 10-byte slot within a zone report.
/// Layout: `[type, gamepad, keyboard, media, mouse, chord_len, chord...]`.
/// `Binding::Default` must be resolved by the caller (it depends on the
/// controller mode); here it encodes as disabled.
pub fn encode_binding(binding: &Binding) -> Result<[u8; 10], String> {
    let mut code = [0u8; 10];
    match binding {
        Binding::Default | Binding::Disabled => {}
        Binding::Gamepad(name) => {
            code[0] = 0x01;
            code[1] = gamepad_code(name).ok_or_else(|| format!("unknown gamepad button {name}"))?;
        }
        Binding::Keyboard(name) => {
            code[0] = 0x02;
            code[2] = keyboard_code(name).ok_or_else(|| format!("unknown key {name}"))?;
        }
        Binding::Mouse(name) => {
            code[0] = 0x03;
            code[4] = mouse_code(name).ok_or_else(|| format!("unknown mouse action {name}"))?;
        }
        Binding::Media(name) => {
            code[0] = 0x05;
            code[3] = media_code(name).ok_or_else(|| format!("unknown media action {name}"))?;
        }
        Binding::Macro(name) => {
            let chord = macro_chord(name).ok_or_else(|| format!("unknown macro {name}"))?;
            code[0] = 0x04;
            code[5] = chord.len() as u8;
            code[6..6 + chord.len()].copy_from_slice(chord);
        }
    }
    Ok(code)
}

/// Which firmware zone a control belongs to, and whether it is the zone's
/// left ("L") or right ("R") slot. Zone 8 order is M2-then-M1.
pub fn binding_zone(control: ControlId) -> (u8, bool) {
    use ControlId::*;
    match control {
        DPadUp => (1, true),
        DPadDown => (1, false),
        DPadLeft => (2, true),
        DPadRight => (2, false),
        L3 => (3, true),
        R3 => (3, false),
        LB => (4, true),
        RB => (4, false),
        A => (5, true),
        B => (5, false),
        X => (6, true),
        Y => (6, false),
        View => (7, true),
        Menu => (7, false),
        M2 => (8, true),
        M1 => (8, false),
        LT => (9, true),
        RT => (9, false),
    }
}

fn zone_controls(zone: u8) -> (ControlId, ControlId) {
    use ControlId::*;
    match zone {
        1 => (DPadUp, DPadDown),
        2 => (DPadLeft, DPadRight),
        3 => (L3, R3),
        4 => (LB, RB),
        5 => (A, B),
        6 => (X, Y),
        7 => (View, Menu),
        8 => (M2, M1),
        _ => (LT, RT),
    }
}

/// The firmware-default binding for a control, mirroring G-Helper's
/// `BindZone` defaults. `desktop` = mouse/desktop controller mode.
/// Secondary defaults are the "M + control" shortcuts; controls with no
/// secondary default return `Disabled`.
pub fn default_binding(control: ControlId, secondary: bool, desktop: bool) -> Binding {
    use ControlId::*;
    if secondary {
        return match control {
            DPadUp => Binding::Media("show_keyboard".into()),
            DPadDown => Binding::Macro("show_desktop".into()),
            DPadLeft => Binding::Macro("brightness_down".into()),
            DPadRight => Binding::Macro("brightness_up".into()),
            R3 => Binding::Macro("controller_mode".into()),
            X => Binding::Macro("screenshot".into()),
            Y => Binding::Macro("overlay".into()),
            M1 => Binding::Keyboard("M1".into()),
            M2 => Binding::Keyboard("M2".into()),
            _ => Binding::Disabled,
        };
    }
    if desktop {
        return match control {
            A => Binding::Keyboard("Enter".into()),
            B => Binding::Keyboard("Esc".into()),
            X => Binding::Keyboard("PgDn".into()),
            Y => Binding::Keyboard("PgUp".into()),
            DPadUp => Binding::Keyboard("Up".into()),
            DPadDown => Binding::Keyboard("Down".into()),
            DPadLeft => Binding::Keyboard("Left".into()),
            DPadRight => Binding::Keyboard("Right".into()),
            L3 => Binding::Keyboard("Shift".into()),
            R3 => Binding::Mouse("left".into()),
            LB => Binding::Keyboard("Tab".into()),
            RB => Binding::Mouse("left".into()),
            LT => Binding::Macro("shift_tab".into()),
            RT => Binding::Mouse("right".into()),
            View => Binding::Gamepad("View".into()),
            Menu => Binding::Gamepad("Menu".into()),
            M1 => Binding::Keyboard("M1".into()),
            M2 => Binding::Keyboard("M2".into()),
        };
    }
    match control {
        M1 => Binding::Keyboard("M1".into()),
        M2 => Binding::Keyboard("M2".into()),
        c => Binding::Gamepad(format!("{c:?}")),
    }
}

fn resolve(bindings: &Bindings, control: ControlId, secondary: bool, desktop: bool) -> Binding {
    match bindings.get(control, secondary) {
        Binding::Default => default_binding(control, secondary, desktop),
        other => other,
    }
}

/// Build the 50-byte zone report:
/// `[0x5A, 0xD1, 0x02, zone, 0x2C, L1(10) pad L2(10) pad R1(10) pad R2(10) pad]`
/// where L1/R1 are primary and L2/R2 secondary bindings.
pub fn binding_zone_report(
    zone: u8,
    bindings: &Bindings,
    desktop: bool,
) -> Result<[u8; 50], String> {
    let (left, right) = zone_controls(zone);
    let mut report = [0u8; 50];
    report[..5].copy_from_slice(&[hid::INPUT_ID, 0xD1, 0x02, zone, 0x2C]);
    let slots = [
        (5, resolve(bindings, left, false, desktop)),
        (16, resolve(bindings, left, true, desktop)),
        (27, resolve(bindings, right, false, desktop)),
        (38, resolve(bindings, right, true, desktop)),
    ];
    for (offset, binding) in slots {
        let code = encode_binding(&binding)?;
        report[offset..offset + 10].copy_from_slice(&code);
    }
    Ok(report)
}

/// All nine zone reports, in the order G-Helper applies them (M1/M2 first).
pub fn all_binding_reports(bindings: &Bindings, desktop: bool) -> Result<Vec<[u8; 50]>, String> {
    [8u8, 1, 2, 3, 4, 5, 6, 7, 9]
        .iter()
        .map(|&zone| binding_zone_report(zone, bindings, desktop))
        .collect()
}

/// Turbo (auto-fire) report: 64 bytes, per zone `[L1, L2, R1, R2]` values
/// of ms/50 (0 = off, max 10 = 500 ms) at offset `4 + (zone-1)*4`.
pub fn turbo_report(turbo_ms: &std::collections::BTreeMap<ControlId, u16>) -> [u8; 64] {
    let mut report = [0u8; 64];
    report[..4].copy_from_slice(&[hid::INPUT_ID, 0xD1, 0x0F, 0x20]);
    for (&control, &ms) in turbo_ms {
        let (zone, is_left) = binding_zone(control);
        // Primary slot only; secondary turbo is not exposed in the UI yet.
        let offset = 4 + (zone as usize - 1) * 4 + if is_left { 0 } else { 2 };
        report[offset] = (ms / 50).min(10) as u8;
    }
    report
}

/// Stick-ring RGB reports (Aura, report 0x5D): effect, apply, brightness.
/// Order follows G-Helper/Handheld Companion on Windows; the speed byte
/// mapping conflicts between sources and needs on-device verification.
pub fn rgb_reports(rgb: &RgbSettings) -> Vec<Vec<u8>> {
    let brightness = if rgb.mode == RgbMode::Off {
        0
    } else {
        rgb.brightness.min(3)
    };
    vec![
        vec![
            hid::AURA_ID,
            0xB3,
            0x00,
            rgb.mode.aura_value(),
            rgb.color[0],
            rgb.color[1],
            rgb.color[2],
            rgb.speed,
            0x00,
            0x00,
            rgb.color2[0],
            rgb.color2[1],
            rgb.color2[2],
            0x00,
            0x00,
            0x00,
            0x00,
        ],
        vec![hid::AURA_ID, 0xB5, 0x00, 0x00, 0x00],
        vec![hid::AURA_ID, 0xB4],
        vec![hid::AURA_ID, 0xBA, 0xC5, 0xC4, brightness],
    ]
}

/// An OEM-button event decoded from a vendor HID input report
/// (`[0x5A, code, ...]`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OemEvent {
    Pressed(OemButton),
    /// Armoury Crate button held (distinct code from the click).
    ArmouryHeld,
    Released,
    /// On-screen keyboard button / other known-but-unbound codes.
    Other(u8),
}

pub fn decode_oem_event(report: &[u8]) -> Option<OemEvent> {
    if report.len() < 2 || report[0] != hid::INPUT_ID {
        return None;
    }
    Some(match report[1] {
        0xA6 => OemEvent::Pressed(OemButton::CommandCenter),
        0x38 => OemEvent::Pressed(OemButton::ArmouryCrate),
        0xA7 => OemEvent::ArmouryHeld,
        0xA5 => OemEvent::Pressed(OemButton::Paddle),
        0x00 | 0xA8 => OemEvent::Released,
        other => OemEvent::Other(other),
    })
}

/// ASUS services G-Helper stops on the Ally so Armoury Crate stops claiming
/// the OEM buttons. The System Control Interface *driver* (ATKACPI) is not
/// in this list and must stay installed.
pub const ASUS_SERVICES_DISABLE: &[&str] = &[
    "ArmouryCrateControlInterface",
    "ArmouryCrateProArtService",
    "AsHidService",
    "ASUSOptimization",
    "AsusAppService",
    "ASUSLinkNear",
    "ASUSLinkRemote",
    "ASUSSoftwareManager",
    "ASUSLiveUpdateAgent",
    "ASUSSwitch",
    "ASUSSystemAnalysis",
    "ASUSSystemDiagnosis",
    "ASUSXGMobileService",
    "AsusCertService",
];

/// Stopped but set to Manual (not Disabled) on the Ally.
pub const ASUS_SERVICES_MANUAL: &[&str] = &[
    "ArmouryCrateSEService",
    "ArmouryCrateService",
    "LightingService",
];

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::Bindings;

    #[test]
    fn atk_buffers() {
        let buf = atk_set_scalar(dev::SPL, 25);
        assert_eq!(&buf[..4], &atk::METHOD_DEVS.to_le_bytes());
        assert_eq!(&buf[4..8], &8u32.to_le_bytes());
        assert_eq!(&buf[8..12], &dev::SPL.to_le_bytes());
        assert_eq!(&buf[12..16], &25u32.to_le_bytes());
        assert_eq!(atk_parse_get(&(0x10000i32 + 25).to_le_bytes()), Some(25));
        assert_eq!(atk_parse_get(&0i32.to_le_bytes()), None);
    }

    #[test]
    fn apu_vram_encoding() {
        assert_eq!(apu_vram_value(None), Some(0));
        assert_eq!(apu_vram_value(Some(4)), Some(0x105));
        assert_eq!(apu_vram_value(Some(8)), Some(0x106));
        assert_eq!(apu_vram_value(Some(9)), None);
    }

    #[test]
    fn binding_encoding_slots() {
        // Keyboard: type 02, code at byte 2.
        let code = encode_binding(&Binding::Keyboard("F17".into())).unwrap();
        assert_eq!(code[0], 0x02);
        assert_eq!(code[2], 0x28);
        // Macro: type 04, count at byte 5, chord from byte 6.
        let code = encode_binding(&Binding::Macro("screenshot".into())).unwrap();
        assert_eq!(&code[..10], &[0x04, 0, 0, 0, 0, 3, 0x82, 0x88, 0x1B, 0]);
        // Mouse: type 03, code at byte 4.
        let code = encode_binding(&Binding::Mouse("left".into())).unwrap();
        assert_eq!((code[0], code[4]), (0x03, 0x01));
    }

    #[test]
    fn zone_report_defaults_gamepad() {
        let report = binding_zone_report(5, &Bindings::default(), false).unwrap();
        assert_eq!(&report[..5], &[0x5A, 0xD1, 0x02, 5, 0x2C]);
        // A primary at offset 5: gamepad A.
        assert_eq!(&report[5..7], &[0x01, 0x01]);
        // B primary at offset 27: gamepad B.
        assert_eq!(&report[27..29], &[0x01, 0x02]);
        // Secondaries default to disabled for A/B.
        assert_eq!(&report[16..18], &[0x00, 0x00]);
    }

    #[test]
    fn zone_report_desktop_and_custom() {
        let mut bindings = Bindings::default();
        bindings.set(ControlId::M1, false, Binding::Keyboard("F18".into()));
        // Zone 8: L = M2 (default key M2 = 02-8E), R = M1 (custom F18).
        let report = binding_zone_report(8, &bindings, true).unwrap();
        assert_eq!(&report[5..8], &[0x02, 0x00, 0x8E]);
        assert_eq!(&report[27..30], &[0x02, 0x00, 0x30]);
        // Desktop A = Enter.
        let report = binding_zone_report(5, &Bindings::default(), true).unwrap();
        assert_eq!(&report[5..8], &[0x02, 0x00, 0x5A]);
    }

    #[test]
    fn oem_event_decode() {
        assert_eq!(
            decode_oem_event(&[0x5A, 0xA6]),
            Some(OemEvent::Pressed(OemButton::CommandCenter))
        );
        assert_eq!(
            decode_oem_event(&[0x5A, 0x38]),
            Some(OemEvent::Pressed(OemButton::ArmouryCrate))
        );
        assert_eq!(decode_oem_event(&[0x5A, 0x00]), Some(OemEvent::Released));
        assert_eq!(decode_oem_event(&[0x01, 0xA6]), None);
    }
}
