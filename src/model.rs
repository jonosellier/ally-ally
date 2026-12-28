//! Domain model: settings, profiles, bindings. Platform-independent and
//! serialised to the JSON config file, so every type here is `serde` friendly
//! and has a `Default` that matches stock Armoury Crate behaviour as closely
//! as we know it.

use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::str::FromStr;

/// Which handheld we are running on. Detection is from the DMI/SMBIOS model
/// string (`Win32_ComputerSystem.Model` / registry `SystemProductName`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum AllyModel {
    /// ROG Ally (2023), RC71L — Z1 or Z1 Extreme.
    Ally,
    /// ROG Ally X (2024), RC72LA — Z1 Extreme, 80 Wh, USB4.
    AllyX,
    /// Anything else (dev machine, mock mode). Carries the raw model string.
    Unknown(String),
}

impl AllyModel {
    pub fn from_model_string(s: &str) -> Self {
        let up = s.to_ascii_uppercase();
        if up.contains("RC72LA") || up.contains("ALLY X") {
            AllyModel::AllyX
        } else if up.contains("RC71L") || up.contains("ROG ALLY") {
            AllyModel::Ally
        } else {
            AllyModel::Unknown(s.trim().to_string())
        }
    }

    pub fn label(&self) -> String {
        match self {
            AllyModel::Ally => "ROG Ally".into(),
            AllyModel::AllyX => "ROG Ally X".into(),
            AllyModel::Unknown(s) if s.is_empty() => "Unknown device".into(),
            AllyModel::Unknown(s) => s.clone(),
        }
    }

    /// Model code the ASUS support API expects (`model=` / `cpu=` params).
    pub fn asus_model_code(&self) -> &'static str {
        match self {
            AllyModel::AllyX => "RC72LA",
            // Unknown defaults to the original Ally so update checks still
            // return something sensible in mock/dev mode.
            _ => "RC71L",
        }
    }

    pub fn is_ally_x(&self) -> bool {
        matches!(self, AllyModel::AllyX)
    }
}

impl Default for AllyModel {
    fn default() -> Self {
        AllyModel::Unknown(String::new())
    }
}

/// The three BIOS operating modes. Values are the ASUS ACPI `DEVS` codes for
/// device `0x00120075` (see `asus::dev`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub enum PerfMode {
    Silent,
    Performance,
    Turbo,
}

impl PerfMode {
    pub const ALL: [PerfMode; 3] = [PerfMode::Silent, PerfMode::Performance, PerfMode::Turbo];

    pub fn label(&self) -> &'static str {
        match self {
            PerfMode::Silent => "Silent",
            PerfMode::Performance => "Performance",
            PerfMode::Turbo => "Turbo",
        }
    }

    /// ACPI value for the operating-mode endpoint. Note the odd numbering:
    /// Balanced/Performance is 0, Turbo 1, Silent 2.
    pub fn acpi_value(&self) -> u32 {
        match self {
            PerfMode::Performance => 0,
            PerfMode::Turbo => 1,
            PerfMode::Silent => 2,
        }
    }

    pub fn next(&self) -> PerfMode {
        match self {
            PerfMode::Silent => PerfMode::Performance,
            PerfMode::Performance => PerfMode::Turbo,
            PerfMode::Turbo => PerfMode::Silent,
        }
    }

    /// Stock sustained-power (SPL) target ASUS ships for this mode.
    /// Ally: 9/15/25 W (30 W Turbo on a 65 W charger).
    /// Ally X: 13/17/25 W (30 W on AC).
    pub fn stock_spl_w(&self, model: &AllyModel) -> u8 {
        match (model.is_ally_x(), self) {
            (false, PerfMode::Silent) => 9,
            (false, PerfMode::Performance) => 15,
            (false, PerfMode::Turbo) => 25,
            (true, PerfMode::Silent) => 13,
            (true, PerfMode::Performance) => 17,
            (true, PerfMode::Turbo) => 25,
        }
    }
}

/// APU power limits in watts.
/// SPL = sustained indefinitely, sPPT = slow boost (~2 min),
/// fPPT = fast boost (~10 s). Normally SPL <= sPPT <= fPPT.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct PowerLimits {
    pub spl: u8,
    pub sppt: u8,
    pub fppt: u8,
}

impl PowerLimits {
    /// G-Helper's slider range. Firmware clamps above ~30 W SPL on AC;
    /// values past that are allowed here to mirror G-Helper, not because
    /// they are known to do anything useful.
    pub const MIN_W: u8 = 5;
    pub const MAX_W: u8 = 50;

    pub fn new(spl: u8, sppt: u8, fppt: u8) -> Self {
        let mut p = PowerLimits { spl, sppt, fppt };
        p.clamp();
        p
    }

    /// Stock limits for a mode, from measured Ally values
    /// (Silent 9/14/17, Performance 15/20/25, Turbo 25/30/35 on battery).
    /// Ally X raises Silent/Performance SPL; boost values are extrapolated.
    pub fn stock(mode: PerfMode, model: &AllyModel) -> Self {
        let spl = mode.stock_spl_w(model);
        match mode {
            PerfMode::Silent => PowerLimits::new(spl, spl + 5, spl + 8),
            PerfMode::Performance => PowerLimits::new(spl, spl + 5, spl + 10),
            PerfMode::Turbo => PowerLimits::new(spl, spl + 5, spl + 10),
        }
    }

    pub fn clamp(&mut self) {
        for v in [&mut self.spl, &mut self.sppt, &mut self.fppt] {
            *v = (*v).clamp(Self::MIN_W, Self::MAX_W);
        }
        // Keep the invariant SPL <= sPPT <= fPPT by raising the boost
        // limits rather than lowering the sustained one the user just set.
        self.sppt = self.sppt.max(self.spl);
        self.fppt = self.fppt.max(self.sppt);
    }
}

impl Default for PowerLimits {
    fn default() -> Self {
        PowerLimits::new(15, 20, 25)
    }
}

/// One fan's curve: 8 temperature points (degC) and the fan duty (%) at each.
/// This is exactly the 16-byte payload the ACPI fan-curve endpoints take.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct FanCurve {
    pub temps: [u8; 8],
    pub percents: [u8; 8],
}

impl FanCurve {
    pub fn payload(&self) -> [u8; 16] {
        let mut out = [0u8; 16];
        out[..8].copy_from_slice(&self.temps);
        out[8..].copy_from_slice(&self.percents);
        out
    }

    pub fn from_payload(p: &[u8]) -> Option<Self> {
        if p.len() < 16 {
            return None;
        }
        let mut temps = [0u8; 8];
        let mut percents = [0u8; 8];
        temps.copy_from_slice(&p[..8]);
        percents.copy_from_slice(&p[8..16]);
        Some(FanCurve { temps, percents })
    }

    /// Force temps strictly increasing and percents non-decreasing, which is
    /// what the firmware expects; a malformed curve can be rejected or,
    /// worse, interpreted as "fans off".
    pub fn sanitise(&mut self) {
        for i in 1..8 {
            if self.temps[i] <= self.temps[i - 1] {
                self.temps[i] = self.temps[i - 1].saturating_add(1);
            }
            if self.percents[i] < self.percents[i - 1] {
                self.percents[i] = self.percents[i - 1];
            }
        }
        for p in &mut self.percents {
            *p = (*p).min(100);
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum FanPreset {
    /// Leave the BIOS curve for the mode alone.
    Default,
    Silent,
    Balanced,
    Aggressive,
    Custom,
}

impl FanPreset {
    pub const ALL: [FanPreset; 5] = [
        FanPreset::Default,
        FanPreset::Silent,
        FanPreset::Balanced,
        FanPreset::Aggressive,
        FanPreset::Custom,
    ];

    pub fn label(&self) -> &'static str {
        match self {
            FanPreset::Default => "BIOS default",
            FanPreset::Silent => "Silent",
            FanPreset::Balanced => "Balanced",
            FanPreset::Aggressive => "Aggressive",
            FanPreset::Custom => "Custom",
        }
    }

    /// Preset curves. `None` for Default (don't touch) and Custom (use the
    /// per-profile curves). The Ally BIOS still overrides curves it deems
    /// too slow for the temperature, so these are floors, not guarantees.
    pub fn curve(&self) -> Option<FanCurve> {
        let temps = [30, 40, 50, 60, 70, 80, 90, 100];
        let percents = match self {
            FanPreset::Silent => [0, 0, 10, 20, 35, 55, 80, 100],
            FanPreset::Balanced => [0, 10, 20, 35, 50, 70, 90, 100],
            FanPreset::Aggressive => [20, 30, 45, 60, 75, 90, 100, 100],
            FanPreset::Default | FanPreset::Custom => return None,
        };
        Some(FanCurve { temps, percents })
    }
}

/// Windows power overlay paired with a performance mode
/// (`PowerSetActiveOverlayScheme`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum WindowsPowerMode {
    BestEfficiency,
    Balanced,
    BestPerformance,
}

impl WindowsPowerMode {
    pub const ALL: [WindowsPowerMode; 3] = [
        WindowsPowerMode::BestEfficiency,
        WindowsPowerMode::Balanced,
        WindowsPowerMode::BestPerformance,
    ];

    pub fn label(&self) -> &'static str {
        match self {
            WindowsPowerMode::BestEfficiency => "Best efficiency",
            WindowsPowerMode::Balanced => "Balanced",
            WindowsPowerMode::BestPerformance => "Best performance",
        }
    }

    pub fn for_perf_mode(mode: PerfMode) -> Self {
        match mode {
            PerfMode::Silent => WindowsPowerMode::BestEfficiency,
            PerfMode::Performance => WindowsPowerMode::Balanced,
            PerfMode::Turbo => WindowsPowerMode::BestPerformance,
        }
    }
}

/// Everything configurable about one performance mode. Like G-Helper, each
/// of the three modes carries its own limits and fan curves.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ModeProfile {
    /// When false, only the BIOS mode is set and firmware power limits stand.
    pub apply_power_limits: bool,
    pub limits: PowerLimits,
    pub fan_preset: FanPreset,
    pub cpu_fan: FanCurve,
    pub gpu_fan: FanCurve,
    pub windows_power: WindowsPowerMode,
    /// CPU boost (aggressive turbo) policy in the active power plan.
    pub cpu_boost: bool,
}

impl ModeProfile {
    pub fn stock(mode: PerfMode, model: &AllyModel) -> Self {
        let curve = FanPreset::Balanced.curve().unwrap();
        ModeProfile {
            apply_power_limits: false,
            limits: PowerLimits::stock(mode, model),
            fan_preset: FanPreset::Default,
            cpu_fan: curve,
            gpu_fan: curve,
            windows_power: WindowsPowerMode::for_perf_mode(mode),
            cpu_boost: mode != PerfMode::Silent,
        }
    }

    /// The fan curves to actually write, if any.
    pub fn effective_fan_curves(&self) -> Option<(FanCurve, FanCurve)> {
        match self.fan_preset {
            FanPreset::Default => None,
            FanPreset::Custom => Some((self.cpu_fan, self.gpu_fan)),
            preset => preset.curve().map(|c| (c, c)),
        }
    }
}

impl Default for ModeProfile {
    fn default() -> Self {
        ModeProfile::stock(PerfMode::Performance, &AllyModel::default())
    }
}

/// How the built-in controller presents itself. Written to the controller
/// MCU over HID; `Auto` and `Skip` are app-side policies, not firmware modes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ControllerMode {
    /// Gamepad in games, mouse/desktop elsewhere (app heuristic).
    Auto,
    Gamepad,
    /// Desktop/mouse emulation (A=Enter, B=Esc, sticks=mouse, ...).
    Mouse,
    /// Don't touch the controller at all (Steam Input etc. owns it).
    Skip,
}

impl ControllerMode {
    pub const ALL: [ControllerMode; 4] = [
        ControllerMode::Auto,
        ControllerMode::Gamepad,
        ControllerMode::Mouse,
        ControllerMode::Skip,
    ];

    pub fn label(&self) -> &'static str {
        match self {
            ControllerMode::Auto => "Auto",
            ControllerMode::Gamepad => "Gamepad",
            ControllerMode::Mouse => "Desktop (mouse)",
            ControllerMode::Skip => "Don't touch",
        }
    }

    /// Firmware mode byte, if this policy maps to one directly.
    pub fn firmware_value(&self) -> Option<u8> {
        match self {
            ControllerMode::Gamepad => Some(1),
            ControllerMode::Mouse => Some(3),
            ControllerMode::Auto | ControllerMode::Skip => None,
        }
    }
}

/// A physical control on the built-in controller that can be remapped in
/// firmware (primary, plus secondary while a back paddle is held).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub enum ControlId {
    A,
    B,
    X,
    Y,
    DPadUp,
    DPadDown,
    DPadLeft,
    DPadRight,
    LB,
    RB,
    LT,
    RT,
    L3,
    R3,
    View,
    Menu,
    /// Left back paddle (M1 in ASUS naming; zone order is M2-then-M1 in
    /// firmware — see `asus::binding_zone`).
    M1,
    /// Right back paddle.
    M2,
}

impl ControlId {
    pub const ALL: [ControlId; 18] = [
        ControlId::A,
        ControlId::B,
        ControlId::X,
        ControlId::Y,
        ControlId::DPadUp,
        ControlId::DPadDown,
        ControlId::DPadLeft,
        ControlId::DPadRight,
        ControlId::LB,
        ControlId::RB,
        ControlId::LT,
        ControlId::RT,
        ControlId::L3,
        ControlId::R3,
        ControlId::View,
        ControlId::Menu,
        ControlId::M1,
        ControlId::M2,
    ];

    pub fn label(&self) -> &'static str {
        match self {
            ControlId::A => "A",
            ControlId::B => "B",
            ControlId::X => "X",
            ControlId::Y => "Y",
            ControlId::DPadUp => "D-pad Up",
            ControlId::DPadDown => "D-pad Down",
            ControlId::DPadLeft => "D-pad Left",
            ControlId::DPadRight => "D-pad Right",
            ControlId::LB => "LB",
            ControlId::RB => "RB",
            ControlId::LT => "LT",
            ControlId::RT => "RT",
            ControlId::L3 => "Left stick click",
            ControlId::R3 => "Right stick click",
            ControlId::View => "View",
            ControlId::Menu => "Menu",
            ControlId::M1 => "M1 (left paddle)",
            ControlId::M2 => "M2 (right paddle)",
        }
    }
}

/// What a control does. Serialised as a compact string so the config file
/// stays hand-editable: `default`, `none`, `pad:A`, `key:F17`,
/// `mouse:left`, `media:vol_up`, `macro:screenshot`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Binding {
    /// Firmware default for the current controller mode.
    Default,
    Disabled,
    /// Another gamepad button (name as in `ControlId` plus `Xbox`).
    Gamepad(String),
    /// Keyboard key by name (`Enter`, `Esc`, `F17`, `W`, `Space`, ...).
    Keyboard(String),
    /// `left` / `right` / `middle` / `scroll_up` / `scroll_down`.
    Mouse(String),
    /// Consumer/media key: `vol_up`, `vol_down`, `mute`, `play_pause`,
    /// `next`, `prev`, `show_keyboard`.
    Media(String),
    /// Built-in macro chords the MCU can emit: `screenshot`, `alt_tab`,
    /// `brightness_up`, `brightness_down`, `controller_mode`, `fps_limit`,
    /// `touchscreen`, `show_desktop`, `task_view`.
    Macro(String),
}

impl Binding {
    pub fn label(&self) -> String {
        match self {
            Binding::Default => "Default".into(),
            Binding::Disabled => "Disabled".into(),
            Binding::Gamepad(b) => format!("Gamepad {b}"),
            Binding::Keyboard(k) => format!("Key {k}"),
            Binding::Mouse(m) => format!("Mouse {m}"),
            Binding::Media(m) => format!("Media {m}"),
            Binding::Macro(m) => format!("Macro {m}"),
        }
    }

    /// Options offered in the binding picker. Keyboard entries are the ones
    /// people actually bind on a handheld; anything else can be typed into
    /// the config file as `key:<name>` (see `asus::keyboard_code`).
    pub fn picker_options() -> Vec<Binding> {
        let mut v = vec![Binding::Default, Binding::Disabled];
        for b in [
            "A",
            "B",
            "X",
            "Y",
            "LB",
            "RB",
            "LT",
            "RT",
            "L3",
            "R3",
            "DPadUp",
            "DPadDown",
            "DPadLeft",
            "DPadRight",
            "View",
            "Menu",
            "Xbox",
        ] {
            v.push(Binding::Gamepad(b.into()));
        }
        for k in [
            "Enter",
            "Esc",
            "Space",
            "Tab",
            "Backspace",
            "Up",
            "Down",
            "Left",
            "Right",
            "PgUp",
            "PgDn",
            "Home",
            "End",
            "F1",
            "F2",
            "F3",
            "F4",
            "F5",
            "F6",
            "F7",
            "F8",
            "F9",
            "F10",
            "F11",
            "F12",
            "F17",
            "F18",
            "W",
            "A",
            "S",
            "D",
            "Q",
            "E",
            "R",
            "F",
            "Shift",
            "Ctrl",
            "Alt",
            "Win",
        ] {
            v.push(Binding::Keyboard(k.into()));
        }
        for m in ["left", "right", "middle", "scroll_up", "scroll_down"] {
            v.push(Binding::Mouse(m.into()));
        }
        // Only media codes verified in G-Helper's table; there is no known
        // mute/play-pause code in the MCU binding format.
        for m in [
            "vol_up",
            "vol_down",
            "mic_off",
            "show_keyboard",
            "start_recording",
        ] {
            v.push(Binding::Media(m.into()));
        }
        for m in [
            "screenshot",
            "alt_tab",
            "brightness_up",
            "brightness_down",
            "controller_mode",
            "fps_limit",
            "touchscreen",
            "show_desktop",
            "task_view",
        ] {
            v.push(Binding::Macro(m.into()));
        }
        v
    }
}

impl fmt::Display for Binding {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Binding::Default => write!(f, "default"),
            Binding::Disabled => write!(f, "none"),
            Binding::Gamepad(b) => write!(f, "pad:{b}"),
            Binding::Keyboard(k) => write!(f, "key:{k}"),
            Binding::Mouse(m) => write!(f, "mouse:{m}"),
            Binding::Media(m) => write!(f, "media:{m}"),
            Binding::Macro(m) => write!(f, "macro:{m}"),
        }
    }
}

impl FromStr for Binding {
    type Err = String;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let s = s.trim();
        match s {
            "default" | "" => Ok(Binding::Default),
            "none" | "disabled" => Ok(Binding::Disabled),
            _ => {
                let (kind, rest) = s
                    .split_once(':')
                    .ok_or_else(|| format!("invalid binding {s:?}"))?;
                match kind {
                    "pad" => Ok(Binding::Gamepad(rest.into())),
                    "key" => Ok(Binding::Keyboard(rest.into())),
                    "mouse" => Ok(Binding::Mouse(rest.into())),
                    "media" => Ok(Binding::Media(rest.into())),
                    "macro" => Ok(Binding::Macro(rest.into())),
                    other => Err(format!("unknown binding kind {other:?}")),
                }
            }
        }
    }
}

impl Serialize for Binding {
    fn serialize<S: serde::Serializer>(&self, ser: S) -> Result<S::Ok, S::Error> {
        ser.serialize_str(&self.to_string())
    }
}

impl<'de> Deserialize<'de> for Binding {
    fn deserialize<D: serde::Deserializer<'de>>(de: D) -> Result<Self, D::Error> {
        let s = String::deserialize(de)?;
        Binding::from_str(&s).map_err(serde::de::Error::custom)
    }
}

/// Primary + secondary ("paddle held + control") bindings for every control.
/// Missing entries mean `Binding::Default`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Bindings {
    pub primary: BTreeMap<ControlId, Binding>,
    pub secondary: BTreeMap<ControlId, Binding>,
}

impl Bindings {
    pub fn get(&self, control: ControlId, secondary: bool) -> Binding {
        let map = if secondary {
            &self.secondary
        } else {
            &self.primary
        };
        map.get(&control).cloned().unwrap_or(Binding::Default)
    }

    pub fn set(&mut self, control: ControlId, secondary: bool, binding: Binding) {
        let map = if secondary {
            &mut self.secondary
        } else {
            &mut self.primary
        };
        if binding == Binding::Default {
            map.remove(&control);
        } else {
            map.insert(control, binding);
        }
    }

    pub fn is_all_default(&self) -> bool {
        self.primary.is_empty() && self.secondary.is_empty()
    }
}

/// The OEM buttons that arrive as HID input-report events rather than
/// gamepad buttons. These are the ones Armoury Crate normally owns.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub enum OemButton {
    /// Left top button (Command Center / "quick settings").
    CommandCenter,
    /// Right top button (Armoury Crate / ROG button).
    ArmouryCrate,
    /// Either back paddle, as an event. (The paddles *as gamepad buttons*
    /// are remapped separately via `Bindings` M1/M2; this event does not
    /// distinguish left from right.)
    Paddle,
}

impl OemButton {
    pub const ALL: [OemButton; 3] = [
        OemButton::CommandCenter,
        OemButton::ArmouryCrate,
        OemButton::Paddle,
    ];

    pub fn label(&self) -> &'static str {
        match self {
            OemButton::CommandCenter => "Command Center button",
            OemButton::ArmouryCrate => "Armoury Crate button",
            OemButton::Paddle => "Back paddle (either)",
        }
    }
}

/// What an OEM button does when pressed. Handled by ally-ally's background
/// listener, so these work while the UI is closed — provided the ASUS
/// services that would otherwise claim the buttons are stopped.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", content = "value")]
pub enum OemAction {
    None,
    /// Show/hide the ally-ally fullscreen UI.
    OpenApp,
    CyclePerfMode,
    ToggleControllerMode,
    CycleFpsLimit,
    Screenshot,
    /// Win+G — open Xbox Game Bar (where the quick-settings widget lives).
    OpenGameBar,
    /// Win+Tab — Task View.
    TaskView,
    ShowDesktop,
    OnScreenKeyboard,
    VolumeUp,
    VolumeDown,
    VolumeMute,
    BrightnessUp,
    BrightnessDown,
    MicMute,
    Lock,
    ScreenOff,
    /// Arbitrary command line, run via the shell.
    CustomCommand(String),
    /// Key chord by name, e.g. `["Ctrl", "Shift", "Esc"]`.
    KeyChord(Vec<String>),
}

impl OemAction {
    pub fn label(&self) -> String {
        match self {
            OemAction::None => "Do nothing".into(),
            OemAction::OpenApp => "Open ally-ally".into(),
            OemAction::CyclePerfMode => "Cycle performance mode".into(),
            OemAction::ToggleControllerMode => "Toggle controller mode".into(),
            OemAction::CycleFpsLimit => "Cycle FPS limit".into(),
            OemAction::Screenshot => "Screenshot".into(),
            OemAction::OpenGameBar => "Open Game Bar".into(),
            OemAction::TaskView => "Task View".into(),
            OemAction::ShowDesktop => "Show desktop".into(),
            OemAction::OnScreenKeyboard => "On-screen keyboard".into(),
            OemAction::VolumeUp => "Volume up".into(),
            OemAction::VolumeDown => "Volume down".into(),
            OemAction::VolumeMute => "Mute".into(),
            OemAction::BrightnessUp => "Brightness up".into(),
            OemAction::BrightnessDown => "Brightness down".into(),
            OemAction::MicMute => "Mic mute".into(),
            OemAction::Lock => "Lock".into(),
            OemAction::ScreenOff => "Screen off".into(),
            OemAction::CustomCommand(cmd) => format!("Run: {cmd}"),
            OemAction::KeyChord(keys) => format!("Keys: {}", keys.join("+")),
        }
    }

    /// Options in the picker. Custom command / key chord are config-file
    /// only for now (no text entry in the controller UI yet); if one is set
    /// it still shows as the current value.
    pub fn picker_options() -> Vec<OemAction> {
        vec![
            OemAction::None,
            OemAction::OpenApp,
            OemAction::CyclePerfMode,
            OemAction::ToggleControllerMode,
            OemAction::CycleFpsLimit,
            OemAction::Screenshot,
            OemAction::OpenGameBar,
            OemAction::TaskView,
            OemAction::ShowDesktop,
            OemAction::OnScreenKeyboard,
            OemAction::VolumeUp,
            OemAction::VolumeDown,
            OemAction::VolumeMute,
            OemAction::BrightnessUp,
            OemAction::BrightnessDown,
            OemAction::MicMute,
            OemAction::Lock,
            OemAction::ScreenOff,
        ]
    }
}

impl Default for OemAction {
    fn default() -> Self {
        OemAction::None
    }
}

/// Stick/trigger deadzones as percentages. Note: sources disagree on the
/// firmware scale (G-Helper writes 0–100 directly; the Linux driver uses
/// ~0–64/0–96). We follow G-Helper; verify on hardware.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Deadzones {
    pub ls_min: u8,
    pub ls_max: u8,
    pub rs_min: u8,
    pub rs_max: u8,
    pub lt_min: u8,
    pub lt_max: u8,
    pub rt_min: u8,
    pub rt_max: u8,
}

impl Default for Deadzones {
    fn default() -> Self {
        Deadzones {
            ls_min: 0,
            ls_max: 100,
            rs_min: 0,
            rs_max: 100,
            lt_min: 0,
            lt_max: 100,
            rt_min: 0,
            rt_max: 100,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum RgbMode {
    Off,
    Static,
    Breathe,
    ColorCycle,
    Rainbow,
    Strobe,
}

impl RgbMode {
    pub const ALL: [RgbMode; 6] = [
        RgbMode::Off,
        RgbMode::Static,
        RgbMode::Breathe,
        RgbMode::ColorCycle,
        RgbMode::Rainbow,
        RgbMode::Strobe,
    ];

    pub fn label(&self) -> &'static str {
        match self {
            RgbMode::Off => "Off",
            RgbMode::Static => "Static",
            RgbMode::Breathe => "Breathe",
            RgbMode::ColorCycle => "Color cycle",
            RgbMode::Rainbow => "Rainbow",
            RgbMode::Strobe => "Strobe",
        }
    }

    /// Aura effect byte. Off is handled via brightness 0.
    pub fn aura_value(&self) -> u8 {
        match self {
            RgbMode::Off | RgbMode::Static => 0,
            RgbMode::Breathe => 1,
            RgbMode::ColorCycle => 2,
            RgbMode::Rainbow => 3,
            RgbMode::Strobe => 10,
        }
    }
}

/// Stick-ring RGB (Aura) settings.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct RgbSettings {
    pub mode: RgbMode,
    pub color: [u8; 3],
    pub color2: [u8; 3],
    /// 0..=3
    pub brightness: u8,
    /// Aura speed byte; exact mapping unverified.
    pub speed: u8,
}

impl Default for RgbSettings {
    fn default() -> Self {
        RgbSettings {
            mode: RgbMode::Static,
            color: [255, 0, 64],
            color2: [0, 64, 255],
            brightness: 2,
            speed: 0xEB,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum RefreshMode {
    /// 120 Hz on AC, 60 Hz on battery.
    Auto,
    Hz60,
    Hz120,
    Hz(u32),
}

impl RefreshMode {
    pub const ALL: [RefreshMode; 3] = [RefreshMode::Auto, RefreshMode::Hz60, RefreshMode::Hz120];
    pub fn from_hz(hz: u32) -> Self {
        match hz {
            60 => RefreshMode::Hz60,
            120 => RefreshMode::Hz120,
            _ => RefreshMode::Hz(hz),
        }
    }

    pub fn label(&self) -> String {
        match self {
            RefreshMode::Auto => "Auto (AC 120 / battery 60)".into(),
            RefreshMode::Hz60 => "60 Hz".into(),
            RefreshMode::Hz120 => "120 Hz".into(),
            RefreshMode::Hz(hz) => format!("{hz} Hz"),
        }
    }
    pub fn target_hz(&self, on_ac: bool) -> u32 {
        match self {
            RefreshMode::Auto => {
                if on_ac {
                    120
                } else {
                    60
                }
            }
            RefreshMode::Hz60 => 60,
            RefreshMode::Hz120 => 120,
            RefreshMode::Hz(hz) => *hz,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Resolution {
    Native1080p,
    P900,
    P720,
    Custom { width: u32, height: u32 },
}

impl Resolution {
    pub const ALL: [Resolution; 3] = [Resolution::Native1080p, Resolution::P900, Resolution::P720];
    pub fn from_size(width: u32, height: u32) -> Self {
        match (width, height) {
            (1920, 1080) => Resolution::Native1080p,
            (1600, 900) => Resolution::P900,
            (1280, 720) => Resolution::P720,
            _ => Resolution::Custom { width, height },
        }
    }

    pub fn label(&self) -> String {
        match self {
            Resolution::Native1080p => "1920 × 1080".into(),
            Resolution::P900 => "1600 × 900".into(),
            Resolution::P720 => "1280 × 720".into(),
            Resolution::Custom { width, height } => format!("{width} × {height}"),
        }
    }
    pub fn size(&self) -> (u32, u32) {
        match self {
            Resolution::Native1080p => (1920, 1080),
            Resolution::P900 => (1600, 900),
            Resolution::P720 => (1280, 720),
            Resolution::Custom { width, height } => (*width, *height),
        }
    }
}

/// The whole persisted configuration.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub version: u32,
    pub active_mode: PerfMode,
    /// Per-mode profiles, keyed by mode.
    pub profiles: BTreeMap<PerfMode, ModeProfile>,
    /// Remember a mode per power source and switch on plug/unplug.
    pub auto_switch_power: bool,
    pub mode_on_ac: PerfMode,
    pub mode_on_battery: PerfMode,
    /// Battery charge limit percent. Only 80/100 are verified on Ally
    /// firmware; other values are accepted but may be ignored by the EC.
    pub battery_limit: u8,
    pub refresh: RefreshMode,
    pub resolution: Resolution,
    pub controller_mode: ControllerMode,
    pub bindings: Bindings,
    /// Turbo (auto-fire) interval per control in ms; 0/absent = off.
    /// Firmware takes 50–500 ms in 50 ms steps.
    pub turbo_ms: BTreeMap<ControlId, u16>,
    pub oem_actions: BTreeMap<OemButton, OemAction>,
    pub deadzones: Deadzones,
    /// Vibration strength 0–100%.
    pub vibration: u8,
    pub rgb: RgbSettings,
    /// FPS cap (AMD ADL). Stored now; applying it is not implemented yet.
    pub fps_limit: Option<u32>,
    /// APU VRAM allocation in GB; `None` = Auto. Needs a reboot.
    pub apu_vram_gb: Option<u8>,
    pub boot_sound: bool,
    pub status_led: bool,
    pub autostart: bool,
    /// Stop the Armoury Crate / ASUS services on startup so ally-ally owns
    /// the OEM buttons. Needs admin; see docs.
    pub stop_asus_services: bool,
    /// Legacy: pre-split start-hidden flag. Kept so existing configs
    /// load; the daemon is always background and the UI always shows.
    pub start_in_background: bool,
}

impl Settings {
    pub fn profile(&self, mode: PerfMode) -> ModeProfile {
        self.profiles.get(&mode).cloned().unwrap_or_default()
    }

    pub fn profile_mut(&mut self, mode: PerfMode) -> &mut ModeProfile {
        self.profiles.entry(mode).or_default()
    }

    pub fn oem_action(&self, button: OemButton) -> OemAction {
        self.oem_actions.get(&button).cloned().unwrap_or_default()
    }

    /// Defaults tuned for the detected model (stock TDP per mode etc.).
    pub fn for_model(model: &AllyModel) -> Self {
        let mut s = Settings::default();
        for mode in PerfMode::ALL {
            s.profiles.insert(mode, ModeProfile::stock(mode, model));
        }
        s
    }
}

impl Default for Settings {
    fn default() -> Self {
        let mut profiles = BTreeMap::new();
        for mode in PerfMode::ALL {
            profiles.insert(mode, ModeProfile::stock(mode, &AllyModel::default()));
        }
        let mut oem_actions = BTreeMap::new();
        // OEM buttons are fully customisable but unbound by default: the
        // Armoury Crate / Command Center buttons keep doing whatever
        // ASUS/Game Bar does with them until the user binds an action here
        // (and stops the ASUS services). Quick settings live in the Game
        // Bar widget, not on a hardware button.
        oem_actions.insert(OemButton::ArmouryCrate, OemAction::None);
        oem_actions.insert(OemButton::CommandCenter, OemAction::None);
        oem_actions.insert(OemButton::Paddle, OemAction::None);
        Settings {
            version: 1,
            active_mode: PerfMode::Performance,
            profiles,
            auto_switch_power: false,
            mode_on_ac: PerfMode::Turbo,
            mode_on_battery: PerfMode::Performance,
            battery_limit: 100,
            refresh: RefreshMode::Auto,
            resolution: Resolution::Native1080p,
            controller_mode: ControllerMode::Auto,
            bindings: Bindings::default(),
            turbo_ms: BTreeMap::new(),
            oem_actions,
            deadzones: Deadzones::default(),
            vibration: 100,
            rgb: RgbSettings::default(),
            fps_limit: None,
            apu_vram_gb: None,
            boot_sound: true,
            status_led: true,
            autostart: false,
            stop_asus_services: false,
            start_in_background: false,
        }
    }
}

/// Live sensor snapshot for the header / System page.
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
pub struct Sensors {
    pub cpu_temp_c: Option<f32>,
    pub gpu_temp_c: Option<f32>,
    pub cpu_fan_rpm: Option<u32>,
    pub gpu_fan_rpm: Option<u32>,
    pub battery_percent: Option<u8>,
    pub on_ac: bool,
    pub charging: bool,
    /// Positive = discharging draw in watts, negative = charging.
    pub battery_w: Option<f32>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct SystemInfo {
    pub model: AllyModel,
    pub model_string: String,
    pub bios_version: String,
    pub cpu_name: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct DisplayMode {
    pub width: u32,
    pub height: u32,
    pub refresh_hz: u32,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct DisplayInfo {
    pub width: u32,
    pub height: u32,
    pub refresh_hz: u32,
    pub max_refresh_hz: u32,
    #[serde(default)]
    pub modes: Vec<DisplayMode>,
}

impl DisplayInfo {
    pub fn available_resolutions(&self) -> Vec<Resolution> {
        let mut sizes: BTreeSet<_> = self
            .modes
            .iter()
            .map(|mode| (mode.width, mode.height))
            .collect();
        sizes.insert((self.width, self.height));

        let mut resolutions: Vec<_> = sizes
            .into_iter()
            .map(|(width, height)| Resolution::from_size(width, height))
            .collect();
        resolutions.sort_by_key(|resolution| std::cmp::Reverse(resolution.size()));
        resolutions
    }

    pub fn refresh_rates_for(&self, resolution: Resolution) -> Vec<u32> {
        let (width, height) = resolution.size();
        let mut rates: BTreeSet<_> = self
            .modes
            .iter()
            .filter(|mode| mode.width == width && mode.height == height)
            .map(|mode| mode.refresh_hz)
            .collect();
        if (self.width, self.height) == (width, height) {
            rates.insert(self.refresh_hz);
        }
        rates.into_iter().collect()
    }

    pub fn refresh_modes_for(&self, resolution: Resolution) -> Vec<RefreshMode> {
        std::iter::once(RefreshMode::Auto)
            .chain(
                self.refresh_rates_for(resolution)
                    .into_iter()
                    .map(RefreshMode::from_hz),
            )
            .collect()
    }

    pub fn best_refresh_rate(&self, resolution: Resolution, requested_hz: u32) -> u32 {
        let rates = self.refresh_rates_for(resolution);
        if rates.contains(&requested_hz) || rates.is_empty() {
            return requested_hz;
        }
        rates
            .iter()
            .copied()
            .filter(|rate| *rate <= requested_hz)
            .max()
            .unwrap_or(rates[0])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn model_detection() {
        assert_eq!(
            AllyModel::from_model_string("ROG Ally X RC72LA_RC72LA"),
            AllyModel::AllyX
        );
        assert_eq!(
            AllyModel::from_model_string("ROG Ally RC71L_RC71L"),
            AllyModel::Ally
        );
        assert!(matches!(
            AllyModel::from_model_string("MS-7D75"),
            AllyModel::Unknown(_)
        ));
    }

    #[test]
    fn power_limits_keep_ordering() {
        let p = PowerLimits::new(30, 20, 10);
        assert_eq!((p.spl, p.sppt, p.fppt), (30, 30, 30));
        let p = PowerLimits::new(1, 100, 100);
        assert_eq!((p.spl, p.sppt, p.fppt), (5, 50, 50));
    }

    #[test]
    fn binding_string_round_trip() {
        for b in Binding::picker_options() {
            assert_eq!(Binding::from_str(&b.to_string()).unwrap(), b);
        }
    }

    #[test]
    fn settings_json_round_trip() {
        let mut s = Settings::for_model(&AllyModel::AllyX);
        s.refresh = RefreshMode::Hz(90);
        s.resolution = Resolution::Custom {
            width: 2560,
            height: 1600,
        };
        s.bindings
            .set(ControlId::M1, false, Binding::Keyboard("F17".into()));
        s.oem_actions.insert(
            OemButton::Paddle,
            OemAction::CustomCommand("notepad".into()),
        );
        let json = serde_json::to_string(&s).unwrap();
        let back: Settings = serde_json::from_str(&json).unwrap();
        assert_eq!(s, back);
    }

    #[test]
    fn display_choices_use_enumerated_modes_and_include_current_mode() {
        let display = DisplayInfo {
            width: 2560,
            height: 1600,
            refresh_hz: 90,
            max_refresh_hz: 120,
            modes: vec![
                DisplayMode {
                    width: 1920,
                    height: 1080,
                    refresh_hz: 60,
                },
                DisplayMode {
                    width: 1920,
                    height: 1080,
                    refresh_hz: 120,
                },
                DisplayMode {
                    width: 1920,
                    height: 1080,
                    refresh_hz: 120,
                },
            ],
        };

        assert_eq!(
            display.available_resolutions(),
            vec![
                Resolution::Custom {
                    width: 2560,
                    height: 1600
                },
                Resolution::Native1080p
            ]
        );
        assert_eq!(
            display.refresh_modes_for(Resolution::Native1080p),
            vec![RefreshMode::Auto, RefreshMode::Hz60, RefreshMode::Hz120]
        );
        assert_eq!(
            display.refresh_modes_for(Resolution::from_size(2560, 1600)),
            vec![RefreshMode::Auto, RefreshMode::Hz(90)]
        );
        assert_eq!(display.best_refresh_rate(Resolution::Native1080p, 90), 60);
    }

    #[test]
    fn legacy_display_settings_remain_deserializable() {
        assert_eq!(
            serde_json::from_str::<RefreshMode>("\"Hz120\"").unwrap(),
            RefreshMode::Hz120
        );
        assert_eq!(
            serde_json::from_str::<Resolution>("\"Native1080p\"").unwrap(),
            Resolution::Native1080p
        );
    }

    #[test]
    fn fan_curve_sanitise() {
        let mut c = FanCurve {
            temps: [30, 30, 20, 60, 70, 80, 90, 100],
            percents: [50, 10, 10, 10, 10, 10, 10, 200],
        };
        c.sanitise();
        assert!(c.temps.windows(2).all(|w| w[1] > w[0]));
        assert!(c.percents.windows(2).all(|w| w[1] >= w[0]));
        assert_eq!(c.percents[7], 100);
    }
}
