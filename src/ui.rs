//! Fullscreen, controller-first GPUI interface.
//!
//! Navigation is our own state machine (selected page + selected row), fed
//! by three sources that all converge on [`AllyApp::handle_nav`]:
//! - `NavEvent`s from the gamepad poller (`input.rs`, XInput on Windows),
//! - keyboard fallback on the root div (arrows/Enter/Esc/Tab/Q/E) — which
//!   is also what the built-in controller emits in desktop/mouse mode,
//! - mouse clicks on rows / sidebar entries.
//!
//! The same entity owns the daemon loops: OEM-button events, a 1 s sensor
//! poll (header, AC-change auto-switch, resume detection, controller Auto
//! re-evaluation). B hides the window instead of quitting; the process is
//! the daemon, so `QuitMode::Explicit` and quit only from the System page.

use crate::actions::{self, ActionOutcome};
use crate::app_state::{self, AppState};
use crate::asus::OemEvent;
use crate::config;
use crate::hw::ServiceState;
use crate::input::{NavButton, NavEvent};
use crate::model::{
    Binding, ControlId, ControllerMode, DisplayInfo, FanPreset, OemAction, OemButton, PerfMode,
    RefreshMode, Resolution, RgbMode, Sensors, Settings, SystemInfo, WindowsPowerMode,
};
use crate::updates::{self, AssessedUpdate, UpdateStatus};
use gpui::{
    Bounds, Context, FocusHandle, FontWeight, KeyDownEvent, QuitMode, Render, ScrollHandle, Task,
    TaskExt, Window, WindowBounds, WindowOptions, div, prelude::*, px, rgb, size,
};
use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

// ---------------------------------------------------------------------------
// Theme
// ---------------------------------------------------------------------------

const BG: u32 = 0x0B0E14;
const PANEL: u32 = 0x121722;
const CARD: u32 = 0x171D2B;
const CARD_SELECTED: u32 = 0x232D45;
const BORDER: u32 = 0x2A3348;
const TEXT: u32 = 0xE8ECF4;
const MUTED: u32 = 0x93A0B8;
const FAINT: u32 = 0x5E6B84;
const ACCENT: u32 = 0xE6002E; // ROG red
const ACCENT_SOFT: u32 = 0x3A1220;
const GOOD: u32 = 0x3FB96B;
const WARN: u32 = 0xE0A83C;
const BAD: u32 = 0xE5484D;

// ---------------------------------------------------------------------------
// Responsive layout
// ---------------------------------------------------------------------------

/// Sizes derived from the window's logical bounds each frame. The Ally's
/// 1920x1080 panel at 125-150% Windows scaling reports ~1536x864 or
/// 1280x720 logical pixels, so nothing may assume 1920 wide: fixed widths
/// (264px sidebar, 220px slider, 900px toast) and unwrapped text overflow
/// at those sizes. `scale` shrinks paddings/fonts; text containers also
/// get `min_w(0)` so flex layout can shrink them below their unwrapped
/// content width and the text actually wraps (GPUI text defaults to
/// WhiteSpace::Normal, but a flex item's automatic minimum size is its
/// min-content width, which for text is the unwrapped line).
#[derive(Debug, Clone, Copy)]
struct Layout {
    width: f32,
    height: f32,
    scale: f32,
}

impl Layout {
    fn from_window(window: &Window) -> Self {
        let size = window.bounds().size;
        let width = size.width.as_f32().max(320.);
        let height = size.height.as_f32().max(240.);
        // Full size at >=1600x900 logical; ~0.8 at 1280x720, ~0.64 at
        // 1024x576, floored so text stays readable on tiny windows.
        let scale = (width / 1600.).min(height / 900.).clamp(0.6, 1.0);
        Layout {
            width,
            height,
            scale,
        }
    }

    /// A design-space length scaled to the window.
    fn s(&self, value: f32) -> gpui::Pixels {
        px(value * self.scale)
    }

    fn sidebar_width(&self) -> gpui::Pixels {
        px((self.width * 0.17).clamp(148., 264.))
    }

    fn narrow(&self) -> bool {
        self.width < 1150.
    }
}

/// Hide/show the native window. Minimize is not enough: in Xbox Full
/// Screen Experience, minimize/maximize do not change window state
/// (Microsoft's FSE documentation), so B-hide and close-intercept must
/// use SW_HIDE, with SW_SHOW on the way back.
fn set_native_window_visible(window: &Window, visible: bool) {
    #[cfg(windows)]
    {
        use raw_window_handle::{HasWindowHandle, RawWindowHandle};
        use windows::Win32::Foundation::HWND;
        use windows::Win32::UI::WindowsAndMessaging::{SW_HIDE, SW_SHOW, ShowWindow};
        if let Ok(handle) = <Window as HasWindowHandle>::window_handle(window) {
            if let RawWindowHandle::Win32(win32) = handle.as_raw() {
                // SAFETY: hwnd comes from GPUI's live platform window.
                unsafe {
                    let _ = ShowWindow(
                        HWND(win32.hwnd.get() as *mut core::ffi::c_void),
                        if visible { SW_SHOW } else { SW_HIDE },
                    );
                }
                return;
            }
        }
        crate::log!("could not get native window handle for visibility change");
    }
    #[cfg(not(windows))]
    {
        let _ = (window, visible);
    }
}

// ---------------------------------------------------------------------------
// Pages and rows
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Page {
    Performance,
    Display,
    Battery,
    Controller,
    Buttons,
    Lighting,
    Updates,
    System,
}

impl Page {
    const ALL: [Page; 8] = [
        Page::Performance,
        Page::Display,
        Page::Battery,
        Page::Controller,
        Page::Buttons,
        Page::Lighting,
        Page::Updates,
        Page::System,
    ];

    fn label(&self) -> &'static str {
        match self {
            Page::Performance => "Performance",
            Page::Display => "Display",
            Page::Battery => "Battery",
            Page::Controller => "Controller",
            Page::Buttons => "Buttons",
            Page::Lighting => "Lighting",
            Page::Updates => "Updates",
            Page::System => "System",
        }
    }

    fn index(&self) -> usize {
        Page::ALL.iter().position(|p| p == self).unwrap_or(0)
    }

    fn shifted(&self, dir: i32) -> Page {
        let n = Page::ALL.len() as i32;
        Page::ALL[((self.index() as i32 + dir).rem_euclid(n)) as usize]
    }
}

/// Identity of a row, used to dispatch adjust/confirm. Rows are rebuilt
/// from settings on every render / nav event, so this is the only stable
/// handle a row needs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RowId {
    // Performance
    PerfMode,
    ApplyLimits,
    Spl,
    Sppt,
    Fppt,
    FanPreset,
    CpuFan(usize),
    GpuFan(usize),
    WinPower,
    CpuBoost,
    FpsLimit,
    AutoSwitch,
    ModeOnAc,
    ModeOnBattery,
    // Display
    DisplayInfo,
    Refresh,
    Resolution,
    BrightnessUp,
    BrightnessDown,
    // Battery
    BatteryInfo,
    BatteryLimitChoice,
    BatteryLimitSlider,
    ChargeFullOnce,
    // Controller
    ControllerMode,
    Vibration,
    Deadzone(usize), // 0..8: LS min/max, RS min/max, LT min/max, RT min/max
    BindingLayer,
    Binding(ControlId),
    Turbo(ControlId),
    // Buttons
    Oem(OemButton),
    OemHint,
    GotoSystem,
    PaddleBinding(ControlId), // M1/M2 primary, duplicated for convenience
    // Lighting
    RgbMode,
    RgbBrightness,
    RgbColour,
    RgbColour2,
    RgbSpeed,
    // Updates
    CheckUpdates,
    UpdatesSummary,
    UpdateRow(usize),
    // System
    SysModel,
    SysBios,
    SysCpu,
    ServicesInfo,
    StopServices,
    RestoreServices,
    Autostart,
    StartInBackground,
    StopAsusOnStartup,
    Vram,
    BootSound,
    StatusLed,
    ConfigPath,
    AboutVersion,
    AboutPlanned,
    Quit,
}

#[derive(Debug, Clone)]
enum Control {
    Slider {
        fraction: f32,
        text: String,
    },
    Toggle(bool),
    /// `‹ value ›` — Left/Right (or A) cycles.
    Choice(String),
    /// `value ›` — A opens the picker overlay.
    Picker(String),
    Action(String),
    Info(String),
    InfoColoured(String, u32),
    Swatch([u8; 3], String),
}

#[derive(Debug, Clone)]
struct Row {
    id: RowId,
    /// Section header rendered above this row, if it starts a group.
    section: Option<&'static str>,
    label: String,
    hint: Option<String>,
    control: Control,
}

impl Row {
    fn new(id: RowId, label: impl Into<String>, control: Control) -> Self {
        Row {
            id,
            section: None,
            label: label.into(),
            hint: None,
            control,
        }
    }

    fn section(mut self, section: &'static str) -> Self {
        self.section = Some(section);
        self
    }

    fn hint(mut self, hint: impl Into<String>) -> Self {
        self.hint = Some(hint.into());
        self
    }

    fn is_info(&self) -> bool {
        matches!(self.control, Control::Info(_) | Control::InfoColoured(..))
    }
}

fn slider(value: i32, min: i32, max: i32, text: String) -> Control {
    let fraction = if max > min {
        (value - min) as f32 / (max - min) as f32
    } else {
        0.0
    };
    Control::Slider {
        fraction: fraction.clamp(0.0, 1.0),
        text,
    }
}

// ---------------------------------------------------------------------------
// Picker overlay
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PickerTarget {
    Binding { control: ControlId, secondary: bool },
    Oem(OemButton),
    Colour { second: bool },
}

#[derive(Debug, Clone)]
struct PickerOption {
    label: String,
    swatch: Option<[u8; 3]>,
}

struct Picker {
    title: String,
    target: PickerTarget,
    options: Vec<PickerOption>,
    /// Parallel to `options`: the value each option applies. Only the
    /// variant matching `target` is meaningful; kept as one enum so the
    /// picker stays generic without boxing closures.
    values: Vec<PickerValue>,
    selected: usize,
}

#[derive(Debug, Clone)]
enum PickerValue {
    Binding(Binding),
    Oem(OemAction),
    Colour([u8; 3]),
}

const COLOUR_PRESETS: &[(&str, [u8; 3])] = &[
    ("ROG red", [255, 0, 64]),
    ("Orange", [255, 96, 0]),
    ("Gold", [255, 180, 0]),
    ("Green", [0, 220, 80]),
    ("Cyan", [0, 220, 220]),
    ("Blue", [0, 64, 255]),
    ("Purple", [140, 0, 255]),
    ("Pink", [255, 64, 180]),
    ("White", [255, 255, 255]),
];

fn colour_name(rgb_value: [u8; 3]) -> String {
    for (name, value) in COLOUR_PRESETS {
        if *value == rgb_value {
            return (*name).to_string();
        }
    }
    format!(
        "#{:02X}{:02X}{:02X}",
        rgb_value[0], rgb_value[1], rgb_value[2]
    )
}

// ---------------------------------------------------------------------------
// Updates state
// ---------------------------------------------------------------------------

enum UpdatesState {
    NotChecked,
    Checking,
    Done(Vec<AssessedUpdate>),
    Error(String),
}

impl UpdatesState {
    fn newer_count(&self) -> usize {
        match self {
            UpdatesState::Done(list) => list
                .iter()
                .filter(|u| u.status == UpdateStatus::Newer)
                .count(),
            _ => 0,
        }
    }
}

/// Which hardware call follows a settings mutation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Apply {
    None,
    Profile,
    Controller,
    Rgb,
    BatteryLimit,
    Refresh,
    Resolution,
}

// ---------------------------------------------------------------------------
// The app entity
// ---------------------------------------------------------------------------

struct AllyApp {
    settings: Arc<Mutex<Settings>>,
    hw: Arc<Mutex<dyn crate::hw::Hardware>>,
    mock: bool,
    visible: bool,
    /// Set only by System -> Quit, so the close interceptor lets that
    /// one close through. Shared with the should-close callback.
    quitting: std::sync::Arc<std::sync::atomic::AtomicBool>,

    page: Page,
    selected: [usize; 8],
    focus: FocusHandle,
    scroll: ScrollHandle,
    picker_scroll: ScrollHandle,
    picker: Option<Picker>,

    toast: Option<(String, Instant)>,
    toast_queue: VecDeque<String>,

    system: SystemInfo,
    sensors: Sensors,
    display: Option<DisplayInfo>,
    services: Vec<ServiceState>,
    services_error: Option<String>,
    updates: UpdatesState,

    /// Which binding layer the Controller page is editing.
    secondary_layer: bool,

    clock: String,
    last_ac: Option<bool>,
    last_tick: Instant,
    last_auto_check: Instant,
    last_effective_mode: Option<ControllerMode>,

    _tasks: Vec<Task<()>>,
}

impl AllyApp {
    fn new(state: AppState, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let AppState {
            settings,
            hw,
            nav_rx,
            oem_rx,
            open_rx,
            toast_rx,
            start_hidden,
            mock,
            startup_warnings,
        } = state;

        let (system, sensors, display, services, services_error) = match hw.lock() {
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

        let focus = cx.focus_handle();
        if !start_hidden {
            focus.focus(window, cx);
        }

        let mut app = AllyApp {
            settings,
            hw,
            mock,
            visible: !start_hidden,
            quitting: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
            page: Page::Performance,
            selected: [0; 8],
            focus,
            scroll: ScrollHandle::new(),
            picker_scroll: ScrollHandle::new(),
            picker: None,
            toast: None,
            toast_queue: startup_warnings.into(),
            system,
            sensors,
            display,
            services,
            services_error,
            updates: UpdatesState::NotChecked,
            secondary_layer: false,
            clock: clock_now(),
            last_ac: None,
            last_tick: Instant::now(),
            last_auto_check: Instant::now(),
            last_effective_mode: None,
            _tasks: Vec::new(),
        };
        app.advance_toast();

        // Closing the window (FSE task-view close, Alt+F4, taskbar close)
        // must hide to the daemon, not kill it: the OEM/IPC/sensor loops
        // live in this entity, and a destroyed window takes the process
        // with it. Only System -> Quit actually exits.
        {
            let quitting = app.quitting.clone();
            let this = cx.weak_entity();
            window.on_window_should_close(cx, move |window, cx| {
                if quitting.load(std::sync::atomic::Ordering::SeqCst) {
                    crate::log!("window close allowed (quit requested)");
                    return true;
                }
                crate::log!("window close intercepted; hiding to daemon");
                let _ = this.update(cx, |this, _cx| {
                    this.visible = false;
                    this.picker = None;
                });
                set_native_window_visible(window, false);
                window.minimize_window();
                false
            });
        }

        // Gamepad navigation events.
        app._tasks.push(cx.spawn_in(window, async move |this, cx| {
            while let Ok(NavEvent::Press(button)) = nav_rx.recv_async().await {
                if this
                    .update_in(cx, |this, window, cx| {
                        this.handle_nav(button, window, cx);
                        cx.notify();
                    })
                    .is_err()
                {
                    break;
                }
            }
        }));

        // OEM button events (the daemon half).
        app._tasks.push(cx.spawn_in(window, async move |this, cx| {
            while let Ok(event) = oem_rx.recv_async().await {
                if this
                    .update_in(cx, |this, window, cx| {
                        this.handle_oem(event, window, cx);
                        cx.notify();
                    })
                    .is_err()
                {
                    break;
                }
            }
        }));

        // Game Bar widget asking the daemon to open the full app.
        // Always show (never toggle-hide): the widget's button means
        // "open", unlike an OEM button bound to OpenApp.
        app._tasks.push(cx.spawn_in(window, async move |this, cx| {
            while open_rx.recv_async().await.is_ok() {
                if this
                    .update_in(cx, |this, window, cx| {
                        this.show_window(window, cx);
                        cx.notify();
                    })
                    .is_err()
                {
                    break;
                }
            }
        }));

        // Background startup-apply warnings -> toast queue.
        app._tasks.push(cx.spawn_in(window, async move |this, cx| {
            while let Ok(message) = toast_rx.recv_async().await {
                if this
                    .update_in(cx, |this, _, cx| {
                        this.toast(message);
                        cx.notify();
                    })
                    .is_err()
                {
                    break;
                }
            }
        }));

        // 1 s sensor / daemon poll.
        app._tasks.push(cx.spawn_in(window, async move |this, cx| {
            loop {
                cx.background_executor().timer(Duration::from_secs(1)).await;
                if this
                    .update_in(cx, |this, window, cx| {
                        this.tick(window, cx);
                        cx.notify();
                    })
                    .is_err()
                {
                    break;
                }
            }
        }));

        app
    }

    // -- settings / hardware helpers ---------------------------------------

    fn settings_snapshot(&self) -> Settings {
        match self.settings.lock() {
            Ok(s) => s.clone(),
            Err(poisoned) => poisoned.into_inner().clone(),
        }
    }

    /// Mutate settings, persist, then apply to hardware. Errors surface as
    /// toasts; nothing here unwraps a lock or a hardware result.
    fn commit(&mut self, mutate: impl FnOnce(&mut Settings), apply: Apply) {
        let snapshot = {
            let mut guard = match self.settings.lock() {
                Ok(g) => g,
                Err(poisoned) => poisoned.into_inner(),
            };
            mutate(&mut guard);
            guard.clone()
        };
        let mut warnings = Vec::new();
        if let Some(w) = app_state::save_settings(&snapshot) {
            warnings.push(w);
        }
        warnings.extend(self.apply(apply, &snapshot));
        if !warnings.is_empty() {
            self.toast(warnings.join("; "));
        }
    }

    fn apply(&mut self, apply: Apply, settings: &Settings) -> Vec<String> {
        let mut warnings = Vec::new();
        match apply {
            Apply::None => {}
            Apply::Profile => {
                let profile = settings.profile(settings.active_mode);
                if let Err(e) = self.with_hw(|h| h.apply_profile(settings.active_mode, &profile)) {
                    warnings.push(format!("Performance profile: {e}"));
                }
            }
            Apply::Controller => {
                let effective = app_state::effective_controller_mode(&self.hw, settings);
                self.last_effective_mode = Some(effective);
                if let Err(e) = self.with_hw(|h| h.apply_controller(settings, effective)) {
                    warnings.push(format!("Controller: {e}"));
                }
            }
            Apply::Rgb => {
                if let Err(e) = self.with_hw(|h| h.set_rgb(&settings.rgb)) {
                    warnings.push(format!("Lighting: {e}"));
                }
            }
            Apply::BatteryLimit => {
                if let Err(e) = self.with_hw(|h| h.set_battery_limit(settings.battery_limit)) {
                    warnings.push(format!("Battery limit: {e}"));
                }
            }
            Apply::Refresh | Apply::Resolution => {
                let on_ac = self.sensors.on_ac;
                let target_hz = settings.refresh.target_hz(on_ac);
                let result = if apply == Apply::Resolution {
                    let (w, h) = settings.resolution.size();
                    self.with_hw(|hw| hw.set_resolution(w, h, target_hz))
                } else {
                    self.with_hw(|hw| hw.set_refresh_hz(target_hz))
                };
                if let Err(e) = result {
                    warnings.push(format!("Display: {e}"));
                }
                self.refresh_display();
            }
        }
        warnings
    }

    /// Run a hardware call, flattening lock poisoning and anyhow errors
    /// into a display string.
    fn with_hw<T>(
        &self,
        f: impl FnOnce(&mut dyn crate::hw::Hardware) -> anyhow::Result<T>,
    ) -> Result<T, String> {
        match self.hw.lock() {
            Ok(mut h) => f(&mut *h).map_err(|e| format!("{e:#}")),
            Err(_) => Err("hardware lock poisoned".into()),
        }
    }

    fn refresh_display(&mut self) {
        if let Ok(info) = self.with_hw(|h| h.display_info()) {
            self.display = Some(info);
        }
    }

    fn refresh_services(&mut self) {
        match self.with_hw(|h| h.asus_services()) {
            Ok(list) => {
                self.services = list;
                self.services_error = None;
            }
            Err(e) => self.services_error = Some(e),
        }
    }

    // -- toast --------------------------------------------------------------

    fn toast(&mut self, message: impl Into<String>) {
        self.toast_queue.push_back(message.into());
        if self.toast.is_none() {
            self.advance_toast();
        }
    }

    fn advance_toast(&mut self) {
        self.toast = self
            .toast_queue
            .pop_front()
            .map(|m| (m, Instant::now() + Duration::from_secs(3)));
    }

    // -- window visibility ---------------------------------------------------

    fn show_window(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.visible = true;
        set_native_window_visible(window, true);
        window.activate_window();
        if !window.is_fullscreen() {
            window.toggle_fullscreen();
        }
        self.focus.focus(window, cx);
        // Sensors/display may have changed while hidden.
        if let Ok(s) = self.with_hw(|h| h.sensors()) {
            self.sensors = s;
        }
        self.refresh_display();
    }

    fn hide_window(&mut self, window: &mut Window) {
        self.visible = false;
        self.picker = None;
        set_native_window_visible(window, false);
        // Also minimize for desktop mode, where that is the expected
        // taskbar behaviour; in FSE it is a no-op and SW_HIDE did the work.
        window.minimize_window();
    }

    fn toggle_window(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.visible {
            self.hide_window(window);
        } else {
            self.show_window(window, cx);
        }
    }

    // -- daemon --------------------------------------------------------------

    fn handle_oem(&mut self, event: OemEvent, window: &mut Window, cx: &mut Context<Self>) {
        let button = match event {
            OemEvent::Pressed(button) => button,
            OemEvent::ArmouryHeld => {
                // Long-press of the ROG button: only acts if the user
                // has explicitly bound that button to OpenApp (nothing
                // is bound by default).
                if self.settings_snapshot().oem_action(OemButton::ArmouryCrate)
                    == OemAction::OpenApp
                {
                    self.toggle_window(window, cx);
                }
                return;
            }
            OemEvent::Released | OemEvent::Other(_) => return,
        };
        let action = self.settings_snapshot().oem_action(button);
        match actions::execute_oem_action(&action, &self.settings, &self.hw) {
            ActionOutcome::None => {}
            ActionOutcome::OpenApp => self.toggle_window(window, cx),
            // A toast must not pop the UI open over a game.
            ActionOutcome::Message(message) => self.toast(message),
        }
    }

    fn tick(&mut self, _window: &mut Window, _cx: &mut Context<Self>) {
        let now = Instant::now();
        let gap = now.duration_since(self.last_tick);
        self.last_tick = now;
        self.clock = clock_now();

        if self
            .toast
            .as_ref()
            .is_some_and(|(_, expiry)| now >= *expiry)
        {
            self.advance_toast();
        }

        // Resume from sleep: firmware forgets TDP/bindings/etc.
        if gap > Duration::from_secs(5) {
            let warnings = actions::reapply(&self.settings, &self.hw);
            if !warnings.is_empty() {
                self.toast(format!("After resume: {}", warnings.join("; ")));
            }
            self.last_ac = None; // re-evaluate power source below
        }

        if let Ok(sensors) = self.with_hw(|h| h.sensors()) {
            let ac_changed = self.last_ac.is_some_and(|prev| prev != sensors.on_ac);
            self.sensors = sensors;
            if ac_changed {
                self.on_power_source_changed(sensors.on_ac);
            }
            self.last_ac = Some(sensors.on_ac);
        }

        // Controller Auto: flip gamepad/desktop as fullscreen apps come
        // and go. Checked every ~2 s; only writes on an actual flip.
        if now.duration_since(self.last_auto_check) >= Duration::from_secs(2) {
            self.last_auto_check = now;
            let settings = self.settings_snapshot();
            if settings.controller_mode == ControllerMode::Auto {
                let effective = app_state::effective_controller_mode(&self.hw, &settings);
                if self.last_effective_mode != Some(effective) {
                    self.last_effective_mode = Some(effective);
                    if let Err(e) = self.with_hw(|h| h.apply_controller(&settings, effective)) {
                        self.toast(format!("Controller: {e}"));
                    }
                }
            }
        }
    }

    fn on_power_source_changed(&mut self, on_ac: bool) {
        let settings = self.settings_snapshot();
        if settings.auto_switch_power {
            let target = if on_ac {
                settings.mode_on_ac
            } else {
                settings.mode_on_battery
            };
            if target != settings.active_mode {
                self.commit(|s| s.active_mode = target, Apply::Profile);
                self.toast(format!(
                    "{} — performance: {}",
                    if on_ac { "Plugged in" } else { "On battery" },
                    target.label()
                ));
            }
        }
        // Refresh Auto (120 on AC / 60 on battery) and anything else the
        // firmware resets on a power transition.
        let warnings = app_state::apply_all(&self.hw, &self.settings_snapshot());
        if !warnings.is_empty() {
            self.toast(warnings.join("; "));
        }
        self.refresh_display();
    }
}

fn clock_now() -> String {
    chrono::Local::now().format("%H:%M").to_string()
}

// ---------------------------------------------------------------------------
// Navigation and row activation
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Adjust {
    Left,
    Right,
    Confirm,
}

impl Adjust {
    fn dir(&self) -> i32 {
        match self {
            Adjust::Left => -1,
            Adjust::Right | Adjust::Confirm => 1,
        }
    }
}

fn cycle<T: Copy + PartialEq>(all: &[T], current: T, dir: i32) -> T {
    let idx = all.iter().position(|v| *v == current).unwrap_or(0) as i32;
    all[(idx + dir).rem_euclid(all.len() as i32) as usize]
}

fn stepped(current: i32, dir: i32, step: i32, min: i32, max: i32) -> i32 {
    (current + dir * step).clamp(min, max)
}

impl AllyApp {
    fn rows(&self) -> Vec<Row> {
        build_rows(self.page, self, &self.settings_snapshot())
    }

    fn selected_row(&self, rows: &[Row]) -> usize {
        self.selected[self.page.index()].min(rows.len().saturating_sub(1))
    }

    fn scroll_to_selected(&self, rows: &[Row]) {
        // Child index includes section headers.
        let selected = self.selected_row(rows);
        let child_index = rows[..=selected]
            .iter()
            .filter(|r| r.section.is_some())
            .count()
            + selected;
        self.scroll.scroll_to_item(child_index);
    }

    fn handle_nav(&mut self, button: NavButton, window: &mut Window, cx: &mut Context<Self>) {
        if self.picker.is_some() {
            self.handle_picker_nav(button, cx);
            return;
        }
        // Nav events while hidden: the pad belongs to the game/desktop.
        // (Keyboard events can't arrive while minimized anyway.)
        if !self.visible {
            return;
        }
        match button {
            NavButton::Up | NavButton::Down => {
                let rows = self.rows();
                if rows.is_empty() {
                    return;
                }
                let dir: i32 = if button == NavButton::Up { -1 } else { 1 };
                let len = rows.len() as i32;
                let current = self.selected_row(&rows) as i32;
                // Wrap around; skip nothing (info rows are selectable so
                // long info text can be scrolled into view).
                let next = (current + dir).rem_euclid(len) as usize;
                self.selected[self.page.index()] = next;
                self.scroll_to_selected(&rows);
            }
            NavButton::Left => self.adjust_selected(Adjust::Left, window, cx),
            NavButton::Right => self.adjust_selected(Adjust::Right, window, cx),
            NavButton::Confirm => self.adjust_selected(Adjust::Confirm, window, cx),
            NavButton::Back => self.hide_window(window),
            NavButton::PrevPage => self.switch_page(-1),
            NavButton::NextPage => self.switch_page(1),
            NavButton::Menu | NavButton::View => {}
        }
    }

    fn switch_page(&mut self, dir: i32) {
        self.page = self.page.shifted(dir);
        if self.page == Page::System {
            self.refresh_services();
        }
        if self.page == Page::Display {
            self.refresh_display();
        }
        let rows = self.rows();
        self.scroll_to_selected(&rows);
    }

    fn goto_page(&mut self, page: Page) {
        self.page = page;
        if page == Page::System {
            self.refresh_services();
        }
        let rows = self.rows();
        self.scroll_to_selected(&rows);
    }

    fn handle_key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let key = event.keystroke.key.as_str();
        let shift = event.keystroke.modifiers.shift;
        let button = match key {
            "up" => Some(NavButton::Up),
            "down" => Some(NavButton::Down),
            "left" => Some(NavButton::Left),
            "right" => Some(NavButton::Right),
            "enter" | "space" => Some(NavButton::Confirm),
            "escape" => Some(NavButton::Back),
            "tab" if shift => Some(NavButton::PrevPage),
            "tab" => Some(NavButton::NextPage),
            "q" => Some(NavButton::PrevPage),
            "e" => Some(NavButton::NextPage),
            "pageup" => Some(NavButton::PrevPage),
            "pagedown" => Some(NavButton::NextPage),
            _ => None,
        };
        if let Some(button) = button {
            // Picker handles its own keys through the same path.
            if self.picker.is_some() {
                self.handle_picker_nav(button, cx);
            } else {
                self.handle_nav(button, window, cx);
            }
            cx.notify();
        }
    }

    fn adjust_selected(&mut self, adjust: Adjust, window: &mut Window, cx: &mut Context<Self>) {
        let rows = self.rows();
        if rows.is_empty() {
            return;
        }
        let row = rows[self.selected_row(&rows)].clone();
        self.adjust_row(row.id, adjust, window, cx);
    }

    fn adjust_row(
        &mut self,
        id: RowId,
        adjust: Adjust,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let dir = adjust.dir();
        let settings = self.settings_snapshot();
        let mode = settings.active_mode;

        match id {
            // -- Performance ------------------------------------------------
            RowId::PerfMode => {
                let next = cycle(&PerfMode::ALL, mode, dir);
                let on_ac = self.sensors.on_ac;
                self.commit(
                    |s| {
                        s.active_mode = next;
                        if s.auto_switch_power {
                            if on_ac {
                                s.mode_on_ac = next;
                            } else {
                                s.mode_on_battery = next;
                            }
                        }
                    },
                    Apply::Profile,
                );
            }
            RowId::ApplyLimits => {
                let current = settings.profile(mode).apply_power_limits;
                self.commit(
                    |s| s.profile_mut(mode).apply_power_limits = !current,
                    Apply::Profile,
                );
            }
            RowId::Spl | RowId::Sppt | RowId::Fppt => {
                self.commit(
                    |s| {
                        let profile = s.profile_mut(mode);
                        // Editing limits is the intent to use them.
                        profile.apply_power_limits = true;
                        let limits = &mut profile.limits;
                        match id {
                            RowId::Spl => {
                                limits.spl = stepped(limits.spl as i32, dir, 1, 5, 50) as u8
                            }
                            RowId::Sppt => {
                                limits.sppt = stepped(limits.sppt as i32, dir, 1, 5, 50) as u8
                            }
                            _ => limits.fppt = stepped(limits.fppt as i32, dir, 1, 5, 50) as u8,
                        }
                        limits.clamp();
                    },
                    Apply::Profile,
                );
            }
            RowId::FanPreset => {
                let next = cycle(&FanPreset::ALL, settings.profile(mode).fan_preset, dir);
                self.commit(|s| s.profile_mut(mode).fan_preset = next, Apply::Profile);
                // Row count changes with Custom; keep selection in range.
                let rows = self.rows();
                let sel = self.selected_row(&rows);
                self.selected[self.page.index()] = sel;
            }
            RowId::CpuFan(i) | RowId::GpuFan(i) => {
                let cpu = matches!(id, RowId::CpuFan(_));
                self.commit(
                    |s| {
                        let profile = s.profile_mut(mode);
                        let curve = if cpu {
                            &mut profile.cpu_fan
                        } else {
                            &mut profile.gpu_fan
                        };
                        // Clamp between neighbours so the curve stays
                        // non-decreasing, as the firmware expects.
                        let lo = if i == 0 { 0 } else { curve.percents[i - 1] };
                        let hi = if i == 7 { 100 } else { curve.percents[i + 1] };
                        curve.percents[i] =
                            stepped(curve.percents[i] as i32, dir, 5, lo as i32, hi as i32) as u8;
                    },
                    Apply::Profile,
                );
            }
            RowId::WinPower => {
                let next = cycle(
                    &WindowsPowerMode::ALL,
                    settings.profile(mode).windows_power,
                    dir,
                );
                self.commit(|s| s.profile_mut(mode).windows_power = next, Apply::Profile);
            }
            RowId::CpuBoost => {
                let current = settings.profile(mode).cpu_boost;
                self.commit(|s| s.profile_mut(mode).cpu_boost = !current, Apply::Profile);
            }
            RowId::FpsLimit => {
                const STEPS: [Option<u32>; 9] = [
                    None,
                    Some(30),
                    Some(40),
                    Some(45),
                    Some(50),
                    Some(60),
                    Some(75),
                    Some(90),
                    Some(120),
                ];
                let next = cycle(&STEPS, settings.fps_limit, dir);
                self.commit(|s| s.fps_limit = next, Apply::None);
                self.toast(match next {
                    Some(fps) => {
                        format!("FPS limit {fps} stored (ADL apply not implemented yet)")
                    }
                    None => "FPS limit off".into(),
                });
            }
            RowId::AutoSwitch => {
                let current = settings.auto_switch_power;
                self.commit(|s| s.auto_switch_power = !current, Apply::None);
            }
            RowId::ModeOnAc => {
                let next = cycle(&PerfMode::ALL, settings.mode_on_ac, dir);
                self.commit(|s| s.mode_on_ac = next, Apply::None);
            }
            RowId::ModeOnBattery => {
                let next = cycle(&PerfMode::ALL, settings.mode_on_battery, dir);
                self.commit(|s| s.mode_on_battery = next, Apply::None);
            }

            // -- Display ------------------------------------------------------
            RowId::DisplayInfo => {}
            RowId::Refresh => {
                let next = cycle(&RefreshMode::ALL, settings.refresh, dir);
                self.commit(|s| s.refresh = next, Apply::Refresh);
            }
            RowId::Resolution => {
                let next = cycle(&Resolution::ALL, settings.resolution, dir);
                self.commit(|s| s.resolution = next, Apply::Resolution);
            }
            RowId::BrightnessUp | RowId::BrightnessDown => {
                if adjust == Adjust::Confirm {
                    let up = id == RowId::BrightnessUp;
                    if let Err(e) = self.with_hw(|h| h.brightness_step(up)) {
                        self.toast(format!("Brightness: {e}"));
                    }
                }
            }

            // -- Battery ------------------------------------------------------
            RowId::BatteryInfo => {}
            RowId::BatteryLimitChoice => {
                let next = if settings.battery_limit == 80 {
                    100
                } else {
                    80
                };
                self.commit(|s| s.battery_limit = next, Apply::BatteryLimit);
            }
            RowId::BatteryLimitSlider => {
                let next = stepped(settings.battery_limit as i32, dir, 1, 40, 100) as u8;
                self.commit(|s| s.battery_limit = next, Apply::BatteryLimit);
            }
            RowId::ChargeFullOnce => {
                if adjust == Adjust::Confirm {
                    // Temporary: write 100% to the EC without changing the
                    // saved limit, so the saved limit re-applies on the
                    // next resume / power change / restart.
                    match self.with_hw(|h| h.set_battery_limit(100)) {
                        Ok(()) => self.toast(format!(
                            "Charging to 100% this once (saved limit stays {}%)",
                            settings.battery_limit
                        )),
                        Err(e) => self.toast(format!("Battery limit: {e}")),
                    }
                }
            }

            // -- Controller ---------------------------------------------------
            RowId::ControllerMode => {
                let next = cycle(&ControllerMode::ALL, settings.controller_mode, dir);
                self.commit(|s| s.controller_mode = next, Apply::Controller);
            }
            RowId::Vibration => {
                let next = stepped(settings.vibration as i32, dir, 5, 0, 100) as u8;
                self.commit(|s| s.vibration = next, Apply::Controller);
            }
            RowId::Deadzone(i) => {
                self.commit(
                    |s| {
                        let dz = &mut s.deadzones;
                        let fields = [
                            &mut dz.ls_min,
                            &mut dz.ls_max,
                            &mut dz.rs_min,
                            &mut dz.rs_max,
                            &mut dz.lt_min,
                            &mut dz.lt_max,
                            &mut dz.rt_min,
                            &mut dz.rt_max,
                        ];
                        // Keep min <= max within each pair by clamping the
                        // edited side against its partner.
                        let partner = *fields[i ^ 1];
                        let (lo, hi) = if i % 2 == 0 {
                            (0, partner as i32)
                        } else {
                            (partner as i32, 100)
                        };
                        *fields[i] = stepped(*fields[i] as i32, dir, 1, lo, hi) as u8;
                    },
                    Apply::Controller,
                );
            }
            RowId::BindingLayer => {
                self.secondary_layer = !self.secondary_layer;
            }
            RowId::Binding(control) => {
                if adjust == Adjust::Confirm {
                    self.open_binding_picker(control, self.secondary_layer);
                }
            }
            RowId::Turbo(control) => {
                let current = settings.turbo_ms.get(&control).copied().unwrap_or(0);
                let next = stepped(current as i32, dir, 50, 0, 500) as u16;
                self.commit(
                    |s| {
                        if next == 0 {
                            s.turbo_ms.remove(&control);
                        } else {
                            s.turbo_ms.insert(control, next);
                        }
                    },
                    Apply::Controller,
                );
            }

            // -- Buttons --------------------------------------------------------
            RowId::Oem(button) => {
                if adjust == Adjust::Confirm {
                    self.open_oem_picker(button);
                }
            }
            RowId::OemHint => {}
            RowId::GotoSystem => {
                if adjust == Adjust::Confirm {
                    self.goto_page(Page::System);
                }
            }
            RowId::PaddleBinding(control) => {
                if adjust == Adjust::Confirm {
                    self.open_binding_picker(control, false);
                }
            }

            // -- Lighting -------------------------------------------------------
            RowId::RgbMode => {
                let next = cycle(&RgbMode::ALL, settings.rgb.mode, dir);
                self.commit(|s| s.rgb.mode = next, Apply::Rgb);
            }
            RowId::RgbBrightness => {
                let next = stepped(settings.rgb.brightness as i32, dir, 1, 0, 3) as u8;
                self.commit(|s| s.rgb.brightness = next, Apply::Rgb);
            }
            RowId::RgbColour => {
                if adjust == Adjust::Confirm {
                    self.open_colour_picker(false);
                }
            }
            RowId::RgbColour2 => {
                if adjust == Adjust::Confirm {
                    self.open_colour_picker(true);
                }
            }
            RowId::RgbSpeed => {
                let next = stepped(settings.rgb.speed as i32, dir, 16, 0, 255) as u8;
                self.commit(|s| s.rgb.speed = next, Apply::Rgb);
            }

            // -- Updates --------------------------------------------------------
            RowId::CheckUpdates => {
                if adjust == Adjust::Confirm {
                    self.start_update_check(cx);
                }
            }
            RowId::UpdatesSummary => {}
            RowId::UpdateRow(i) => {
                if adjust == Adjust::Confirm {
                    self.open_update_download(i);
                }
            }

            // -- System ---------------------------------------------------------
            RowId::SysModel
            | RowId::SysBios
            | RowId::SysCpu
            | RowId::ServicesInfo
            | RowId::ConfigPath
            | RowId::AboutVersion
            | RowId::AboutPlanned => {}
            RowId::StopServices | RowId::RestoreServices => {
                if adjust == Adjust::Confirm {
                    let stopped = id == RowId::StopServices;
                    match self.with_hw(|h| h.set_asus_services_stopped(stopped)) {
                        Ok(()) => self.toast(if stopped {
                            "ASUS services stopped — ally-ally owns the OEM buttons"
                        } else {
                            "ASUS services restored"
                        }),
                        Err(e) => self.toast(format!("ASUS services: {e}")),
                    }
                    self.refresh_services();
                }
            }
            RowId::Autostart => {
                let next = !settings.autostart;
                let background = settings.start_in_background;
                self.commit(|s| s.autostart = next, Apply::None);
                if let Err(e) = self.with_hw(|h| h.set_autostart(next, background)) {
                    self.toast(format!("Start with Windows: {e}"));
                }
            }
            RowId::StartInBackground => {
                let next = !settings.start_in_background;
                self.commit(|s| s.start_in_background = next, Apply::None);
                if settings.autostart {
                    if let Err(e) = self.with_hw(|h| h.set_autostart(true, next)) {
                        self.toast(format!("Start with Windows: {e}"));
                    }
                }
            }
            RowId::StopAsusOnStartup => {
                let next = !settings.stop_asus_services;
                self.commit(|s| s.stop_asus_services = next, Apply::None);
                self.toast(if next {
                    "ASUS services will be stopped on next launch"
                } else {
                    "ASUS services will be left alone on launch"
                });
            }
            RowId::Vram => {
                const OPTIONS: [Option<u8>; 9] = [
                    None,
                    Some(1),
                    Some(2),
                    Some(3),
                    Some(4),
                    Some(5),
                    Some(6),
                    Some(7),
                    Some(8),
                ];
                let next = cycle(&OPTIONS, settings.apu_vram_gb, dir);
                self.commit(|s| s.apu_vram_gb = next, Apply::None);
                if let Err(e) = self.with_hw(|h| h.set_apu_vram(next)) {
                    self.toast(format!("APU VRAM: {e}"));
                } else {
                    self.toast("APU VRAM set — takes effect after a reboot");
                }
            }
            RowId::BootSound => {
                let next = !settings.boot_sound;
                self.commit(|s| s.boot_sound = next, Apply::None);
                if let Err(e) = self.with_hw(|h| h.set_boot_sound(next)) {
                    self.toast(format!("Boot sound: {e}"));
                }
            }
            RowId::StatusLed => {
                let next = !settings.status_led;
                self.commit(|s| s.status_led = next, Apply::None);
                if let Err(e) = self.with_hw(|h| h.set_status_led(next)) {
                    self.toast(format!("Status LED: {e}"));
                }
            }
            RowId::Quit => {
                if adjust == Adjust::Confirm {
                    crate::log!("quit requested from System page");
                    self.quitting
                        .store(true, std::sync::atomic::Ordering::SeqCst);
                    cx.quit();
                }
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Picker overlay logic
// ---------------------------------------------------------------------------

impl AllyApp {
    fn open_binding_picker(&mut self, control: ControlId, secondary: bool) {
        let current = self.settings_snapshot().bindings.get(control, secondary);
        let options = Binding::picker_options();
        let selected = options.iter().position(|b| *b == current).unwrap_or(0);
        self.picker = Some(Picker {
            title: format!(
                "{} — {} binding",
                control.label(),
                if secondary {
                    "secondary (paddle held)"
                } else {
                    "primary"
                }
            ),
            target: PickerTarget::Binding { control, secondary },
            options: options
                .iter()
                .map(|b| PickerOption {
                    label: b.label(),
                    swatch: None,
                })
                .collect(),
            values: options.into_iter().map(PickerValue::Binding).collect(),
            selected,
        });
        self.picker_scroll.scroll_to_item(selected);
    }

    fn open_oem_picker(&mut self, button: OemButton) {
        let current = self.settings_snapshot().oem_action(button);
        let mut options = OemAction::picker_options();
        // Custom command / key chord are config-file only; if one is set,
        // keep it in the list so it stays visible and re-selectable.
        if !options.contains(&current) {
            options.insert(0, current.clone());
        }
        let selected = options.iter().position(|a| *a == current).unwrap_or(0);
        self.picker = Some(Picker {
            title: button.label().to_string(),
            target: PickerTarget::Oem(button),
            options: options
                .iter()
                .map(|a| PickerOption {
                    label: a.label(),
                    swatch: None,
                })
                .collect(),
            values: options.into_iter().map(PickerValue::Oem).collect(),
            selected,
        });
        self.picker_scroll.scroll_to_item(selected);
    }

    fn open_colour_picker(&mut self, second: bool) {
        let settings = self.settings_snapshot();
        let current = if second {
            settings.rgb.color2
        } else {
            settings.rgb.color
        };
        let selected = COLOUR_PRESETS
            .iter()
            .position(|(_, value)| *value == current)
            .unwrap_or(0);
        self.picker = Some(Picker {
            title: if second {
                "Second colour".into()
            } else {
                "Colour".into()
            },
            target: PickerTarget::Colour { second },
            options: COLOUR_PRESETS
                .iter()
                .map(|(name, value)| PickerOption {
                    label: (*name).to_string(),
                    swatch: Some(*value),
                })
                .collect(),
            values: COLOUR_PRESETS
                .iter()
                .map(|(_, value)| PickerValue::Colour(*value))
                .collect(),
            selected,
        });
        self.picker_scroll.scroll_to_item(selected);
    }

    fn handle_picker_nav(&mut self, button: NavButton, _cx: &mut Context<Self>) {
        match button {
            NavButton::Up | NavButton::Down => {
                if let Some(picker) = &mut self.picker {
                    if picker.options.is_empty() {
                        return;
                    }
                    let dir: i32 = if button == NavButton::Up { -1 } else { 1 };
                    let len = picker.options.len() as i32;
                    picker.selected = (picker.selected as i32 + dir).rem_euclid(len) as usize;
                    self.picker_scroll.scroll_to_item(picker.selected);
                }
            }
            NavButton::Confirm => self.apply_picker_selection(),
            NavButton::Back => self.picker = None,
            _ => {}
        }
    }

    fn apply_picker_selection(&mut self) {
        let Some(picker) = self.picker.take() else {
            return;
        };
        let Some(value) = picker.values.get(picker.selected).cloned() else {
            return;
        };
        match (picker.target, value) {
            (PickerTarget::Binding { control, secondary }, PickerValue::Binding(binding)) => {
                self.commit(
                    |s| s.bindings.set(control, secondary, binding),
                    Apply::Controller,
                );
            }
            (PickerTarget::Oem(button), PickerValue::Oem(action)) => {
                self.commit(
                    |s| {
                        s.oem_actions.insert(button, action);
                    },
                    Apply::None,
                );
            }
            (PickerTarget::Colour { second }, PickerValue::Colour(colour)) => {
                self.commit(
                    |s| {
                        if second {
                            s.rgb.color2 = colour;
                        } else {
                            s.rgb.color = colour;
                        }
                    },
                    Apply::Rgb,
                );
            }
            _ => {}
        }
    }

    // -- updates -------------------------------------------------------------

    fn start_update_check(&mut self, cx: &mut Context<Self>) {
        if matches!(self.updates, UpdatesState::Checking) {
            return;
        }
        self.updates = UpdatesState::Checking;
        let model_code = self.system.model.asus_model_code().to_string();
        let bios_version = self.system.bios_version.clone();
        let hw = self.hw.clone();
        let (tx, rx) = flume::bounded::<Result<Vec<AssessedUpdate>, String>>(1);

        // Blocking HTTP + driver inventory on a plain thread; the result
        // comes back over the channel into a GPUI task.
        std::thread::spawn(move || {
            let result = (|| -> Result<Vec<AssessedUpdate>, String> {
                let catalogue =
                    updates::fetch_updates(&model_code).map_err(|e| format!("{e:#}"))?;
                let (installed, mcu) = match hw.lock() {
                    Ok(mut h) => (h.installed_drivers().unwrap_or_default(), h.mcu_version()),
                    Err(_) => (Vec::new(), None),
                };
                let mut assessed =
                    updates::assess(catalogue, &bios_version, mcu.as_deref(), &installed);
                assessed.sort_by(|a, b| {
                    fn rank(status: UpdateStatus) -> u8 {
                        match status {
                            UpdateStatus::Newer => 0,
                            UpdateStatus::Unknown => 1,
                            UpdateStatus::UpToDate => 2,
                        }
                    }
                    rank(a.status)
                        .cmp(&rank(b.status))
                        .then_with(|| a.update.title.cmp(&b.update.title))
                });
                Ok(assessed)
            })();
            let _ = tx.send(result);
        });

        let task = cx.spawn(async move |this, cx| {
            let result = rx.recv_async().await;
            let _ = this.update(cx, |this, cx| {
                match result {
                    Ok(Ok(list)) => {
                        let newer = list
                            .iter()
                            .filter(|u| u.status == UpdateStatus::Newer)
                            .count();
                        this.updates = UpdatesState::Done(list);
                        this.toast(if newer == 0 {
                            "Everything ASUS lists is up to date or unknown".into()
                        } else {
                            format!("{newer} update(s) available")
                        });
                    }
                    Ok(Err(e)) => {
                        this.updates = UpdatesState::Error(e.clone());
                        this.toast(format!("Update check failed: {e}"));
                    }
                    Err(_) => {
                        this.updates = UpdatesState::Error("update check thread died".into());
                    }
                }
                cx.notify();
            });
        });
        self._tasks.push(task);
    }

    fn open_update_download(&mut self, index: usize) {
        let url = match &self.updates {
            UpdatesState::Done(list) => list
                .get(index)
                .map(|u| u.update.download_url.clone())
                .unwrap_or_default(),
            _ => String::new(),
        };
        if url.is_empty() {
            self.toast("No download URL for this entry");
            return;
        }
        #[cfg(windows)]
        {
            match crate::hw::windows::os::open_url(&url) {
                Ok(()) => self.toast("Opening download in your browser…"),
                Err(e) => self.toast(format!("Opening download: {e:#}")),
            }
        }
        #[cfg(not(windows))]
        {
            self.toast(url);
        }
    }
}

// ---------------------------------------------------------------------------
// Row construction per page
// ---------------------------------------------------------------------------

fn build_rows(page: Page, app: &AllyApp, settings: &Settings) -> Vec<Row> {
    match page {
        Page::Performance => performance_rows(app, settings),
        Page::Display => display_rows(app, settings),
        Page::Battery => battery_rows(app, settings),
        Page::Controller => controller_rows(app, settings),
        Page::Buttons => buttons_rows(app, settings),
        Page::Lighting => lighting_rows(settings),
        Page::Updates => updates_rows(app),
        Page::System => system_rows(app, settings),
    }
}

fn performance_rows(app: &AllyApp, settings: &Settings) -> Vec<Row> {
    let mode = settings.active_mode;
    let profile = settings.profile(mode);
    let limits = profile.limits;
    let mut rows = vec![
        Row::new(
            RowId::PerfMode,
            "Performance mode",
            Control::Choice(mode.label().into()),
        )
        .section("Mode")
        .hint(format!(
            "BIOS operating mode. Stock SPL for {}: {} W",
            app.system.model.label(),
            mode.stock_spl_w(&app.system.model)
        )),
        Row::new(
            RowId::ApplyLimits,
            "Apply custom power limits",
            Control::Toggle(profile.apply_power_limits),
        )
        .section("Power limits")
        .hint("Off: firmware limits for the mode stand. Editing a slider below turns this on."),
        Row::new(
            RowId::Spl,
            "SPL (sustained)",
            slider(limits.spl as i32, 5, 50, format!("{} W", limits.spl)),
        )
        .hint("Sustained power limit. Firmware clamps around 30 W on AC."),
        Row::new(
            RowId::Sppt,
            "sPPT (slow boost)",
            slider(limits.sppt as i32, 5, 50, format!("{} W", limits.sppt)),
        )
        .hint("~2 minute boost limit. Kept ≥ SPL."),
        Row::new(
            RowId::Fppt,
            "fPPT (fast boost)",
            slider(limits.fppt as i32, 5, 50, format!("{} W", limits.fppt)),
        )
        .hint("~10 second boost limit. Kept ≥ sPPT."),
        Row::new(
            RowId::FanPreset,
            "Fan preset",
            Control::Choice(profile.fan_preset.label().into()),
        )
        .section("Fans")
        .hint("BIOS still overrides curves it deems too slow for the temperature."),
    ];

    if profile.fan_preset == FanPreset::Custom {
        for (i, temp) in profile.cpu_fan.temps.iter().enumerate() {
            rows.push(
                Row::new(
                    RowId::CpuFan(i),
                    format!("CPU fan @ {temp} °C"),
                    slider(
                        profile.cpu_fan.percents[i] as i32,
                        0,
                        100,
                        format!("{}%", profile.cpu_fan.percents[i]),
                    ),
                )
                .section(if i == 0 { "CPU fan curve" } else { "" })
                .hint(if i == 0 {
                    "Curve points are clamped between neighbours (non-decreasing)."
                } else {
                    ""
                }),
            );
        }
        // Empty section strings would render blank headers; clear them.
        for row in &mut rows {
            if row.section == Some("") {
                row.section = None;
            }
            if row.hint.as_deref() == Some("") {
                row.hint = None;
            }
        }
        for (i, temp) in profile.gpu_fan.temps.iter().enumerate() {
            let mut row = Row::new(
                RowId::GpuFan(i),
                format!("GPU fan @ {temp} °C"),
                slider(
                    profile.gpu_fan.percents[i] as i32,
                    0,
                    100,
                    format!("{}%", profile.gpu_fan.percents[i]),
                ),
            );
            if i == 0 {
                row = row.section("GPU fan curve");
            }
            rows.push(row);
        }
    }

    rows.extend([
        Row::new(
            RowId::WinPower,
            "Windows power mode",
            Control::Choice(profile.windows_power.label().into()),
        )
        .section("Windows")
        .hint("Power overlay paired with this performance mode."),
        Row::new(
            RowId::CpuBoost,
            "CPU boost",
            Control::Toggle(profile.cpu_boost),
        )
        .hint("Aggressive turbo policy in the active power plan."),
        Row::new(
            RowId::FpsLimit,
            "FPS limit",
            Control::Choice(match settings.fps_limit {
                Some(fps) => format!("{fps} fps"),
                None => "Off".into(),
            }),
        )
        .hint("Stored only for now — applying via AMD ADL is not implemented yet."),
        Row::new(
            RowId::AutoSwitch,
            "Auto-switch on AC / battery",
            Control::Toggle(settings.auto_switch_power),
        )
        .section("Power source")
        .hint("Switch performance mode when the charger is plugged or unplugged."),
        Row::new(
            RowId::ModeOnAc,
            "Mode on AC",
            Control::Choice(settings.mode_on_ac.label().into()),
        ),
        Row::new(
            RowId::ModeOnBattery,
            "Mode on battery",
            Control::Choice(settings.mode_on_battery.label().into()),
        ),
    ]);
    rows
}

fn display_rows(app: &AllyApp, settings: &Settings) -> Vec<Row> {
    let current = match app.display {
        Some(info) => format!(
            "{} × {} @ {} Hz (max {} Hz)",
            info.width, info.height, info.refresh_hz, info.max_refresh_hz
        ),
        None => "unknown".into(),
    };
    vec![
        Row::new(
            RowId::DisplayInfo,
            "Current display",
            Control::Info(current),
        )
        .section("Display"),
        Row::new(
            RowId::Refresh,
            "Refresh rate",
            Control::Choice(settings.refresh.label().into()),
        )
        .hint("Auto follows the power source: 120 Hz on AC, 60 Hz on battery."),
        Row::new(
            RowId::Resolution,
            "Resolution",
            Control::Choice(settings.resolution.label().into()),
        )
        .hint("Lower resolutions are upscaled by the panel/driver."),
        Row::new(
            RowId::BrightnessUp,
            "Brightness up",
            Control::Action("Step up".into()),
        )
        .section("Brightness"),
        Row::new(
            RowId::BrightnessDown,
            "Brightness down",
            Control::Action("Step down".into()),
        ),
    ]
}

fn battery_rows(app: &AllyApp, settings: &Settings) -> Vec<Row> {
    let s = &app.sensors;
    let percent = s
        .battery_percent
        .map(|p| format!("{p}%"))
        .unwrap_or_else(|| "—".into());
    let state = if s.on_ac {
        if s.charging {
            "on AC, charging"
        } else {
            "on AC"
        }
    } else {
        "on battery"
    };
    let draw = s
        .battery_w
        .map(|w| {
            if w >= 0.0 {
                format!(" · drawing {w:.1} W")
            } else {
                format!(" · charging at {:.1} W", -w)
            }
        })
        .unwrap_or_default();
    vec![
        Row::new(
            RowId::BatteryInfo,
            "Battery",
            Control::Info(format!("{percent} · {state}{draw}")),
        )
        .section("Status"),
        Row::new(
            RowId::BatteryLimitChoice,
            "Charge limit",
            Control::Choice(format!("{}%", settings.battery_limit)),
        )
        .section("Charge limit")
        .hint("80% is the battery-care limit; 100% for full runtime. A cycles 80 / 100."),
        Row::new(
            RowId::BatteryLimitSlider,
            "Charge limit (fine)",
            slider(
                settings.battery_limit as i32,
                40,
                100,
                format!("{}%", settings.battery_limit),
            ),
        )
        .hint("Only 80% and 100% are verified on Ally firmware; other values may be ignored by the EC."),
        Row::new(
            RowId::ChargeFullOnce,
            "Charge to full once",
            Control::Action("Charge to 100%".into()),
        )
        .hint("Temporary: your saved limit re-applies on resume, power change, or restart."),
    ]
}

const DEADZONE_LABELS: [&str; 8] = [
    "Left stick inner deadzone",
    "Left stick outer deadzone",
    "Right stick inner deadzone",
    "Right stick outer deadzone",
    "Left trigger inner deadzone",
    "Left trigger outer deadzone",
    "Right trigger inner deadzone",
    "Right trigger outer deadzone",
];

fn deadzone_values(settings: &Settings) -> [u8; 8] {
    let dz = &settings.deadzones;
    [
        dz.ls_min, dz.ls_max, dz.rs_min, dz.rs_max, dz.lt_min, dz.lt_max, dz.rt_min, dz.rt_max,
    ]
}

const TURBO_CONTROLS: [ControlId; 8] = [
    ControlId::A,
    ControlId::B,
    ControlId::X,
    ControlId::Y,
    ControlId::LB,
    ControlId::RB,
    ControlId::LT,
    ControlId::RT,
];

fn controller_rows(app: &AllyApp, settings: &Settings) -> Vec<Row> {
    let mut rows = vec![
        Row::new(
            RowId::ControllerMode,
            "Controller mode",
            Control::Choice(settings.controller_mode.label().into()),
        )
        .section("Mode")
        .hint("Auto: gamepad in fullscreen games, desktop (mouse) elsewhere. Don't touch leaves it to Steam Input etc."),
        Row::new(
            RowId::Vibration,
            "Vibration strength",
            slider(
                settings.vibration as i32,
                0,
                100,
                format!("{}%", settings.vibration),
            ),
        ),
    ];

    for (i, label) in DEADZONE_LABELS.iter().enumerate() {
        let value = deadzone_values(settings)[i];
        let mut row = Row::new(
            RowId::Deadzone(i),
            *label,
            slider(value as i32, 0, 100, format!("{value}%")),
        );
        if i == 0 {
            row = row
                .section("Deadzones")
                .hint("Written to the controller firmware. Inner ≤ outer per control.");
        }
        rows.push(row);
    }

    rows.push(
        Row::new(
            RowId::BindingLayer,
            "Binding layer",
            Control::Choice(
                if app.secondary_layer {
                    "Secondary (paddle held)"
                } else {
                    "Primary"
                }
                .into(),
            ),
        )
        .section("Bindings")
        .hint("Bindings are written to the controller firmware and work with ally-ally closed. A switches layer."),
    );
    for control in ControlId::ALL {
        let binding = settings.bindings.get(control, app.secondary_layer);
        rows.push(Row::new(
            RowId::Binding(control),
            control.label(),
            Control::Picker(binding.label()),
        ));
    }

    for (i, control) in TURBO_CONTROLS.iter().enumerate() {
        let ms = settings.turbo_ms.get(control).copied().unwrap_or(0);
        let mut row = Row::new(
            RowId::Turbo(*control),
            format!("{} turbo", control.label()),
            slider(
                ms as i32,
                0,
                500,
                if ms == 0 {
                    "Off".into()
                } else {
                    format!("{ms} ms")
                },
            ),
        );
        if i == 0 {
            row = row
                .section("Turbo (auto-fire)")
                .hint("Repeat interval while held; 0 is off.");
        }
        rows.push(row);
    }
    rows
}

fn buttons_rows(_app: &AllyApp, settings: &Settings) -> Vec<Row> {
    let mut rows = Vec::new();
    for (i, button) in OemButton::ALL.iter().enumerate() {
        let mut row = Row::new(
            RowId::Oem(*button),
            button.label(),
            Control::Picker(settings.oem_action(*button).label()),
        );
        if i == 0 {
            row = row.section("OEM buttons");
        }
        rows.push(row);
    }
    rows.push(
        Row::new(
            RowId::OemHint,
            "How OEM bindings work",
            Control::Info("Unbound by default".into()),
        )
        .hint("OEM buttons are fully customisable and unbound by default: ASUS / Game Bar keep them until you bind an action here and stop the ASUS services (System page). Bound actions are handled by ally-ally in the background and work with the UI closed."),
    );
    rows.push(
        Row::new(
            RowId::GotoSystem,
            "Stop ASUS services…",
            Control::Action("Go to System".into()),
        )
        .hint("Opens the System page, where the ASUS services can be stopped or restored."),
    );
    for (i, control) in [ControlId::M1, ControlId::M2].iter().enumerate() {
        let binding = settings.bindings.get(*control, false);
        let mut row = Row::new(
            RowId::PaddleBinding(*control),
            format!("{} binding (primary)", control.label()),
            Control::Picker(binding.label()),
        );
        if i == 0 {
            row = row.section("Back paddles as gamepad buttons").hint(
                "Same firmware binding as on the Controller page; secondary layer lives there.",
            );
        }
        rows.push(row);
    }
    rows
}

fn lighting_rows(settings: &Settings) -> Vec<Row> {
    vec![
        Row::new(
            RowId::RgbMode,
            "Stick ring lighting",
            Control::Choice(settings.rgb.mode.label().into()),
        )
        .section("Lighting"),
        Row::new(
            RowId::RgbBrightness,
            "Brightness",
            slider(
                settings.rgb.brightness as i32,
                0,
                3,
                format!("{}", settings.rgb.brightness),
            ),
        ),
        Row::new(
            RowId::RgbColour,
            "Colour",
            Control::Swatch(settings.rgb.color, colour_name(settings.rgb.color)),
        ),
        Row::new(
            RowId::RgbColour2,
            "Second colour",
            Control::Swatch(settings.rgb.color2, colour_name(settings.rgb.color2)),
        )
        .hint("Used by breathe / colour-cycle effects."),
        Row::new(
            RowId::RgbSpeed,
            "Effect speed",
            slider(
                settings.rgb.speed as i32,
                0,
                255,
                format!("{}", settings.rgb.speed),
            ),
        ),
    ]
}

fn updates_rows(app: &AllyApp) -> Vec<Row> {
    let checking = matches!(app.updates, UpdatesState::Checking);
    let mut rows = vec![Row::new(
        RowId::CheckUpdates,
        "Check for updates",
        Control::Action(if checking {
            "Checking…".into()
        } else {
            "Check now".into()
        }),
    )
    .section("ASUS software updates")
    .hint(format!(
        "BIOS, drivers and firmware for {} from ASUS. Check-and-link only — nothing installs itself.",
        app.system.model.label()
    ))];

    match &app.updates {
        UpdatesState::NotChecked => {
            rows.push(Row::new(
                RowId::UpdatesSummary,
                "Status",
                Control::Info("Not checked yet".into()),
            ));
        }
        UpdatesState::Checking => {
            rows.push(Row::new(
                RowId::UpdatesSummary,
                "Status",
                Control::Info("Checking ASUS…".into()),
            ));
        }
        UpdatesState::Error(e) => {
            rows.push(Row::new(
                RowId::UpdatesSummary,
                "Status",
                Control::InfoColoured(format!("Check failed: {e}"), BAD),
            ));
        }
        UpdatesState::Done(list) => {
            let newer = app.updates.newer_count();
            rows.push(Row::new(
                RowId::UpdatesSummary,
                "Status",
                if newer == 0 {
                    Control::InfoColoured("No updates available".into(), GOOD)
                } else {
                    Control::InfoColoured(format!("{newer} update(s) available"), WARN)
                },
            ));
            for (i, assessed) in list.iter().enumerate() {
                let installed = assessed.installed_version.as_deref().unwrap_or("unknown");
                let (status_text, colour) = match assessed.status {
                    UpdateStatus::Newer => ("Update", WARN),
                    UpdateStatus::UpToDate => ("Up to date", GOOD),
                    UpdateStatus::Unknown => ("Unknown", MUTED),
                };
                let mut row = Row::new(
                    RowId::UpdateRow(i),
                    assessed.update.title.clone(),
                    Control::InfoColoured(
                        format!("{installed} → {} · {status_text}", assessed.update.version),
                        colour,
                    ),
                )
                .hint(format!(
                    "{}{}A opens the official ASUS download.",
                    if assessed.update.category.is_empty() {
                        String::new()
                    } else {
                        format!("{} · ", assessed.update.category)
                    },
                    if assessed.update.release_date.is_empty() {
                        String::new()
                    } else {
                        format!("{} · ", assessed.update.release_date)
                    },
                ));
                if i == 0 {
                    row = row.section("Catalogue");
                }
                rows.push(row);
            }
        }
    }
    rows
}

fn system_rows(app: &AllyApp, settings: &Settings) -> Vec<Row> {
    let services_summary = if let Some(error) = &app.services_error {
        format!("unknown ({error})")
    } else if app.services.is_empty() {
        "none found".into()
    } else {
        let running = app
            .services
            .iter()
            .filter(|s| s.installed && s.running)
            .count();
        let installed = app.services.iter().filter(|s| s.installed).count();
        format!("{running} of {installed} ASUS services running")
    };
    let services_hint = if app.services.is_empty() {
        "Armoury Crate / ASUS background services.".to_string()
    } else {
        app.services
            .iter()
            .map(|s| {
                format!(
                    "{}: {}",
                    s.name,
                    if !s.installed {
                        "not installed"
                    } else if s.running {
                        "running"
                    } else {
                        "stopped"
                    }
                )
            })
            .collect::<Vec<_>>()
            .join(" · ")
    };

    vec![
        Row::new(
            RowId::SysModel,
            "Device",
            Control::Info(app.system.model.label()),
        )
        .section("Device")
        .hint(app.system.model_string.clone()),
        Row::new(
            RowId::SysBios,
            "BIOS",
            Control::Info(if app.system.bios_version.is_empty() {
                "unknown".into()
            } else {
                app.system.bios_version.clone()
            }),
        ),
        Row::new(
            RowId::SysCpu,
            "CPU",
            Control::Info(if app.system.cpu_name.is_empty() {
                "unknown".into()
            } else {
                app.system.cpu_name.clone()
            }),
        ),
        Row::new(
            RowId::ServicesInfo,
            "ASUS services",
            Control::Info(services_summary),
        )
        .section("ASUS services")
        .hint(services_hint),
        Row::new(
            RowId::StopServices,
            "Stop ASUS services",
            Control::Action("Stop".into()),
        )
        .hint("Stops Armoury Crate claiming the OEM buttons. Needs admin; the ATKACPI driver stays."),
        Row::new(
            RowId::RestoreServices,
            "Restore ASUS services",
            Control::Action("Restore".into()),
        ),
        Row::new(
            RowId::Autostart,
            "Start with Windows",
            Control::Toggle(settings.autostart),
        )
        .section("Startup")
        .hint("In Xbox Full Screen Experience, also set ally-ally to 'Start at log in' in Windows Settings > Apps > Startup, or Windows defers it until you visit the desktop."),
        Row::new(
            RowId::StartInBackground,
            "Start in background",
            Control::Toggle(settings.start_in_background),
        )
        .hint("Launch hidden. Bind an OEM button to 'Open ally-ally' on the Buttons page if you want a button that brings the UI back."),
        Row::new(
            RowId::StopAsusOnStartup,
            "Stop ASUS services on startup",
            Control::Toggle(settings.stop_asus_services),
        ),
        Row::new(
            RowId::Vram,
            "APU VRAM",
            Control::Choice(match settings.apu_vram_gb {
                Some(gb) => format!("{gb} GB"),
                None => "Auto".into(),
            }),
        )
        .section("Firmware")
        .hint("Graphics memory carve-out. Takes effect after a reboot."),
        Row::new(
            RowId::BootSound,
            "Boot sound",
            Control::Toggle(settings.boot_sound),
        ),
        Row::new(
            RowId::StatusLed,
            "Status LED",
            Control::Toggle(settings.status_led),
        ),
        Row::new(
            RowId::ConfigPath,
            "Config file",
            Control::Info(config::config_path().display().to_string()),
        )
        .section("About")
        .hint("Hand-editable JSON; custom OEM commands and extra key bindings live there for now."),
        Row::new(
            RowId::AboutVersion,
            "ally-ally",
            Control::Info(format!("v{}", env!("CARGO_PKG_VERSION"))),
        ),
        Row::new(
            RowId::AboutPlanned,
            "Planned",
            Control::Info("Game Bar quick-settings widget · Overlay · AutoTDP · gyro".into()),
        ),
        Row::new(RowId::Quit, "Quit ally-ally", Control::Action("Quit".into()))
            .hint("B only hides the UI; quitting also stops the OEM-button daemon."),
    ]
}

// ---------------------------------------------------------------------------
// Rendering
// ---------------------------------------------------------------------------

fn fmt_temp(temp: Option<f32>) -> String {
    temp.map(|t| format!("{t:.0}°C"))
        .unwrap_or_else(|| "—".into())
}

impl AllyApp {
    fn render_header(&self, settings: &Settings, layout: Layout) -> impl IntoElement {
        let profile = settings.profile(settings.active_mode);
        let spl = if profile.apply_power_limits {
            profile.limits.spl
        } else {
            settings.active_mode.stock_spl_w(&self.system.model)
        };
        let battery = self
            .sensors
            .battery_percent
            .map(|p| format!("{p}%"))
            .unwrap_or_else(|| "—".into());
        let power = if self.sensors.on_ac {
            if self.sensors.charging {
                "AC · charging"
            } else {
                "AC"
            }
        } else {
            "battery"
        };
        // Drop lower-priority stats as width shrinks so the header never
        // overflows: GPU temp first, then CPU temp / power source.
        let stats = if layout.width >= 1400. {
            format!(
                "{} · {} W   CPU {}   GPU {}   Battery {} ({})",
                settings.active_mode.label(),
                spl,
                fmt_temp(self.sensors.cpu_temp_c),
                fmt_temp(self.sensors.gpu_temp_c),
                battery,
                power,
            )
        } else if layout.width >= 1050. {
            format!(
                "{} · {} W   CPU {}   Battery {} ({})",
                settings.active_mode.label(),
                spl,
                fmt_temp(self.sensors.cpu_temp_c),
                battery,
                power,
            )
        } else {
            format!(
                "{} · {} W   Battery {}",
                settings.active_mode.label(),
                spl,
                battery
            )
        };

        div()
            .h(layout.s(72.).max(px(46.)))
            .flex()
            .flex_row()
            .items_center()
            .gap(layout.s(16.))
            .px(layout.s(24.))
            .overflow_hidden()
            .bg(rgb(PANEL))
            .border_b_1()
            .border_color(rgb(BORDER))
            .child(
                div()
                    .flex_shrink_0()
                    .text_size(layout.s(20.))
                    .font_weight(FontWeight::BOLD)
                    .child("ally-ally"),
            )
            .when(!layout.narrow(), |this| {
                this.child(
                    div()
                        .flex_shrink_0()
                        .text_size(layout.s(16.))
                        .text_color(rgb(MUTED))
                        .child(self.system.model.label()),
                )
            })
            .when(self.mock, |this| {
                this.child(
                    div()
                        .px_2()
                        .py_1()
                        .rounded_md()
                        .bg(rgb(ACCENT_SOFT))
                        .text_color(rgb(WARN))
                        .text_sm()
                        .font_weight(FontWeight::BOLD)
                        .child("MOCK"),
                )
            })
            .child(div().flex_1().min_w(px(0.)))
            .child(
                div()
                    .min_w(px(0.))
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_size(layout.s(16.))
                    .text_color(rgb(MUTED))
                    .child(stats),
            )
            .child(
                div()
                    .flex_shrink_0()
                    .text_size(layout.s(18.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(self.clock.clone()),
            )
    }

    fn render_sidebar(&self, layout: Layout, cx: &mut Context<Self>) -> impl IntoElement {
        let newer = self.updates.newer_count();
        let items: Vec<_> = Page::ALL
            .iter()
            .map(|page| {
                let selected = *page == self.page;
                let page = *page;
                div()
                    .id(gpui::ElementId::named_usize("page", page.index()))
                    .flex_shrink_0()
                    .min_h(layout.s(52.).max(px(38.)))
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(layout.s(12.))
                    .px(layout.s(12.))
                    .py(layout.s(6.))
                    .rounded_lg()
                    .cursor_pointer()
                    .when(selected, |this| this.bg(rgb(CARD_SELECTED)))
                    .hover(|this| this.bg(rgb(CARD)))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.goto_page(page);
                        cx.notify();
                    }))
                    .child(div().w(px(4.)).h(px(28.)).rounded_full().bg(if selected {
                        rgb(ACCENT)
                    } else {
                        rgb(PANEL)
                    }))
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.))
                            .whitespace_normal()
                            .text_size(layout.s(18.))
                            .when(selected, |this| this.font_weight(FontWeight::SEMIBOLD))
                            .text_color(if selected { rgb(TEXT) } else { rgb(MUTED) })
                            .child(page.label()),
                    )
                    .when(page == Page::Updates && newer > 0, |this| {
                        this.child(
                            div()
                                .min_w(px(26.))
                                .h(px(26.))
                                .flex()
                                .items_center()
                                .justify_center()
                                .rounded_full()
                                .bg(rgb(ACCENT))
                                .text_sm()
                                .font_weight(FontWeight::BOLD)
                                .child(format!("{newer}")),
                        )
                    })
                    .into_any_element()
            })
            .collect();

        div()
            .w(layout.sidebar_width())
            .flex_shrink_0()
            .min_h(px(0.))
            .overflow_hidden()
            .flex()
            .flex_col()
            .gap_1()
            .p(layout.s(16.))
            .bg(rgb(PANEL))
            .border_r_1()
            .border_color(rgb(BORDER))
            .children(items)
            .child(div().flex_1())
            .child(
                div()
                    .px(layout.s(12.))
                    .min_w(px(0.))
                    .whitespace_normal()
                    .text_size(layout.s(14.))
                    .text_color(rgb(FAINT))
                    .child("LB / RB switch page"),
            )
    }

    fn render_control(&self, control: &Control, layout: Layout) -> gpui::AnyElement {
        match control {
            Control::Slider { fraction, text } => {
                // Bar shrinks with the window; the value stays readable.
                let bar_width = (layout.width * 0.15).clamp(84., 220.);
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .flex_shrink_0()
                    .gap(layout.s(12.))
                    .child(
                        div()
                            .w(px(bar_width))
                            .h(layout.s(10.).max(px(7.)))
                            .rounded_full()
                            .bg(rgb(BORDER))
                            .child(
                                div()
                                    .w(px(bar_width * fraction))
                                    .h_full()
                                    .rounded_full()
                                    .bg(rgb(ACCENT)),
                            ),
                    )
                    .child(
                        div()
                            .min_w(layout.s(84.))
                            .text_size(layout.s(16.))
                            .text_right()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(text.clone()),
                    )
                    .into_any_element()
            }
            Control::Toggle(on) => div()
                .flex()
                .flex_row()
                .items_center()
                .flex_shrink_0()
                .gap(layout.s(12.))
                .child(
                    div()
                        .w(px(56.))
                        .h(px(30.))
                        .rounded_full()
                        .p_1()
                        .flex()
                        .when(*on, |this| this.justify_end().bg(rgb(ACCENT)))
                        .when(!*on, |this| this.justify_start().bg(rgb(BORDER)))
                        .child(div().size(px(22.)).rounded_full().bg(rgb(TEXT))),
                )
                .child(
                    div()
                        .min_w(layout.s(40.))
                        .text_size(layout.s(16.))
                        .text_color(if *on { rgb(TEXT) } else { rgb(MUTED) })
                        .child(if *on { "On" } else { "Off" }),
                )
                .into_any_element(),
            Control::Choice(text) => div()
                .flex()
                .flex_row()
                .items_center()
                .flex_shrink_0()
                .gap(layout.s(8.))
                .text_size(layout.s(18.))
                .child(div().flex_shrink_0().text_color(rgb(FAINT)).child("‹"))
                .child(
                    div()
                        .min_w(px((layout.width * 0.11).clamp(76., 150.)))
                        .max_w(px((layout.width * 0.22).clamp(110., 240.)))
                        .whitespace_normal()
                        .text_center()
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(text.clone()),
                )
                .child(div().text_color(rgb(FAINT)).child("›"))
                .into_any_element(),
            Control::Picker(text) => div()
                .flex()
                .flex_row()
                .items_center()
                .flex_shrink_0()
                .gap(layout.s(8.))
                .text_size(layout.s(18.))
                .child(
                    div()
                        .max_w(px((layout.width * 0.24).clamp(120., 300.)))
                        .whitespace_normal()
                        .text_right()
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(text.clone()),
                )
                .child(div().text_color(rgb(FAINT)).child("›"))
                .into_any_element(),
            Control::Action(text) => div()
                .flex_shrink_0()
                .max_w(px((layout.width * 0.26).clamp(130., 320.)))
                .whitespace_normal()
                .text_center()
                .text_size(layout.s(16.))
                .px(layout.s(16.))
                .py(layout.s(8.))
                .rounded_lg()
                .bg(rgb(ACCENT_SOFT))
                .border_1()
                .border_color(rgb(ACCENT))
                .font_weight(FontWeight::SEMIBOLD)
                .child(text.clone())
                .into_any_element(),
            Control::Info(text) => div()
                .flex_shrink(1.)
                .min_w(px(0.))
                .max_w(px((layout.width * 0.36).clamp(150., 560.)))
                .whitespace_normal()
                .overflow_hidden()
                .text_size(layout.s(16.))
                .text_right()
                .text_color(rgb(MUTED))
                .child(text.clone())
                .into_any_element(),
            Control::InfoColoured(text, colour) => div()
                .flex_shrink(1.)
                .min_w(px(0.))
                .max_w(px((layout.width * 0.36).clamp(150., 560.)))
                .whitespace_normal()
                .overflow_hidden()
                .text_size(layout.s(16.))
                .text_right()
                .text_color(rgb(*colour))
                .font_weight(FontWeight::SEMIBOLD)
                .child(text.clone())
                .into_any_element(),
            Control::Swatch(colour, text) => div()
                .flex()
                .flex_row()
                .items_center()
                .flex_shrink_0()
                .gap(layout.s(12.))
                .child(
                    div()
                        .size(px(28.))
                        .rounded_md()
                        .border_1()
                        .border_color(rgb(BORDER))
                        .bg(rgb(((colour[0] as u32) << 16)
                            | ((colour[1] as u32) << 8)
                            | colour[2] as u32)),
                )
                .child(
                    div()
                        .max_w(px((layout.width * 0.2).clamp(100., 240.)))
                        .whitespace_normal()
                        .text_size(layout.s(16.))
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(text.clone()),
                )
                .child(div().text_color(rgb(FAINT)).child("›"))
                .into_any_element(),
        }
    }

    fn render_rows(
        &self,
        rows: &[Row],
        layout: Layout,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let selected = self.selected_row(rows);
        let mut children: Vec<gpui::AnyElement> = Vec::new();
        for (i, row) in rows.iter().enumerate() {
            if let Some(section) = row.section {
                children.push(
                    div()
                        .flex_shrink_0()
                        .pt(layout.s(16.))
                        .pb_1()
                        .min_w(px(0.))
                        .whitespace_normal()
                        .text_size(layout.s(14.))
                        .font_weight(FontWeight::BOLD)
                        .text_color(rgb(FAINT))
                        .child(section.to_uppercase())
                        .into_any_element(),
                );
            }
            let is_selected = i == selected;
            let row_id = row.id;
            let is_info = row.is_info();
            children.push(
                div()
                    .id(gpui::ElementId::named_usize(
                        "row",
                        self.page.index() * 1000 + i,
                    ))
                    .flex_shrink_0()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(layout.s(16.))
                    .px(layout.s(20.))
                    .py(layout.s(16.))
                    .overflow_hidden()
                    .rounded_xl()
                    .border_1()
                    .cursor_pointer()
                    .when(is_selected, |this| {
                        this.bg(rgb(CARD_SELECTED)).border_color(rgb(ACCENT))
                    })
                    .when(!is_selected, |this| {
                        this.bg(rgb(CARD)).border_color(rgb(BORDER))
                    })
                    .hover(|this| this.bg(rgb(CARD_SELECTED)))
                    .on_click(
                        cx.listener(move |this, event: &gpui::ClickEvent, window, cx| {
                            this.selected[this.page.index()] = i;
                            // Left/right half of the window adjusts sliders
                            // and choices; anything else confirms.
                            let width = window.bounds().size.width.as_f32();
                            let x = event.position().x.as_f32();
                            let adjust = if is_info {
                                Adjust::Confirm
                            } else if x < width * 0.55 {
                                Adjust::Left
                            } else {
                                Adjust::Right
                            };
                            // For non-directional rows Left == Confirm via
                            // dir() only for choices/sliders; force Confirm
                            // where direction is meaningless.
                            let adjust = match row_id {
                                RowId::Binding(_)
                                | RowId::Oem(_)
                                | RowId::PaddleBinding(_)
                                | RowId::RgbColour
                                | RowId::RgbColour2
                                | RowId::BrightnessUp
                                | RowId::BrightnessDown
                                | RowId::ChargeFullOnce
                                | RowId::CheckUpdates
                                | RowId::UpdateRow(_)
                                | RowId::StopServices
                                | RowId::RestoreServices
                                | RowId::GotoSystem
                                | RowId::Quit => Adjust::Confirm,
                                _ => adjust,
                            };
                            this.adjust_row(row_id, adjust, window, cx);
                            cx.notify();
                        }),
                    )
                    .child(
                        div()
                            .w(px(4.))
                            .flex_shrink_0()
                            .self_stretch()
                            .rounded_full()
                            .bg(if is_selected { rgb(ACCENT) } else { rgb(CARD) }),
                    )
                    .child(
                        // min_w(0) is the wrap fix: without it this flex
                        // item cannot shrink below its unwrapped text
                        // width, so long labels/hints overflow the row
                        // and push the control off-screen.
                        div()
                            .flex_1()
                            .min_w(px(0.))
                            .overflow_hidden()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .child(
                                div()
                                    .w_full()
                                    .min_w(px(0.))
                                    .whitespace_normal()
                                    .text_size(layout.s(18.))
                                    .when(is_selected, |this| {
                                        this.font_weight(FontWeight::SEMIBOLD)
                                    })
                                    .child(row.label.clone()),
                            )
                            .when_some(row.hint.clone(), |this, hint| {
                                this.child(
                                    div()
                                        .w_full()
                                        .min_w(px(0.))
                                        .whitespace_normal()
                                        .text_size(layout.s(14.))
                                        .text_color(rgb(MUTED))
                                        .child(hint),
                                )
                            }),
                    )
                    .child(self.render_control(&row.control, layout))
                    .into_any_element(),
            );
        }

        div()
            .id("rows")
            .flex_1()
            .min_w(px(0.))
            .min_h(px(0.))
            .overflow_y_scroll()
            .track_scroll(&self.scroll)
            .px(layout.s(24.))
            .pb(layout.s(24.))
            .flex()
            .flex_col()
            .gap_2()
            .children(children)
    }

    fn render_picker(&self, layout: Layout, cx: &mut Context<Self>) -> Option<gpui::AnyElement> {
        let picker = self.picker.as_ref()?;
        let options: Vec<_> = picker
            .options
            .iter()
            .enumerate()
            .map(|(i, option)| {
                let is_selected = i == picker.selected;
                div()
                    .id(gpui::ElementId::named_usize("picker", i))
                    .flex_shrink_0()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(layout.s(12.))
                    .px(layout.s(16.))
                    .py(layout.s(12.))
                    .overflow_hidden()
                    .rounded_lg()
                    .cursor_pointer()
                    .when(is_selected, |this| this.bg(rgb(CARD_SELECTED)))
                    .hover(|this| this.bg(rgb(CARD_SELECTED)))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        cx.stop_propagation();
                        if let Some(picker) = &mut this.picker {
                            picker.selected = i;
                        }
                        this.apply_picker_selection();
                        cx.notify();
                    }))
                    .child(
                        div()
                            .w(px(4.))
                            .h(px(24.))
                            .rounded_full()
                            .bg(if is_selected { rgb(ACCENT) } else { rgb(PANEL) }),
                    )
                    .when_some(option.swatch, |this, colour| {
                        this.child(
                            div()
                                .size(px(24.))
                                .rounded_md()
                                .border_1()
                                .border_color(rgb(BORDER))
                                .bg(rgb(((colour[0] as u32) << 16)
                                    | ((colour[1] as u32) << 8)
                                    | colour[2] as u32)),
                        )
                    })
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.))
                            .whitespace_normal()
                            .text_size(layout.s(18.))
                            .child(option.label.clone()),
                    )
                    .into_any_element()
            })
            .collect();

        Some(
            div()
                .id("picker-backdrop")
                .absolute()
                .inset_0()
                .flex()
                .items_center()
                .justify_center()
                .bg(rgb(0x000000).opacity(0.65))
                .on_click(cx.listener(|this, _, _, cx| {
                    this.picker = None;
                    cx.notify();
                }))
                .child(
                    div()
                        .w(px(560f32.min(layout.width - 32.)))
                        .max_h(px(760f32.min(layout.height - 32.)))
                        .flex()
                        .flex_col()
                        .rounded_2xl()
                        .border_1()
                        .border_color(rgb(BORDER))
                        .bg(rgb(PANEL))
                        .shadow_xl()
                        .occlude()
                        .child(
                            div()
                                .px(layout.s(20.))
                                .py(layout.s(16.))
                                .border_b_1()
                                .border_color(rgb(BORDER))
                                .flex()
                                .flex_row()
                                .items_center()
                                .gap(layout.s(12.))
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w(px(0.))
                                        .whitespace_normal()
                                        .text_size(layout.s(18.))
                                        .font_weight(FontWeight::BOLD)
                                        .child(picker.title.clone()),
                                )
                                .when(!layout.narrow(), |this| {
                                    this.child(
                                        div()
                                            .flex_shrink_0()
                                            .text_size(layout.s(14.))
                                            .text_color(rgb(MUTED))
                                            .child("A select · B cancel"),
                                    )
                                }),
                        )
                        .child(
                            div()
                                .id("picker-options")
                                .flex_1()
                                .min_h(px(0.))
                                .overflow_y_scroll()
                                .track_scroll(&self.picker_scroll)
                                .p_3()
                                .flex()
                                .flex_col()
                                .gap_1()
                                .children(options),
                        ),
                )
                .into_any_element(),
        )
    }

    fn render_toast(&self, layout: Layout) -> Option<gpui::AnyElement> {
        let (message, _) = self.toast.as_ref()?;
        Some(
            div()
                .absolute()
                .bottom(layout.s(72.))
                .left_0()
                .right_0()
                .px(layout.s(16.))
                .flex()
                .justify_center()
                .child(
                    div()
                        .min_w(px(0.))
                        .max_w(px(900f32.min(layout.width * 0.92)))
                        .whitespace_normal()
                        .overflow_hidden()
                        .text_size(layout.s(16.))
                        .px(layout.s(20.))
                        .py(layout.s(12.))
                        .rounded_xl()
                        .border_1()
                        .border_color(rgb(BORDER))
                        .bg(rgb(CARD_SELECTED))
                        .shadow_xl()
                        .child(message.clone()),
                )
                .into_any_element(),
        )
    }
}

impl Render for AllyApp {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let layout = Layout::from_window(window);
        let settings = self.settings_snapshot();
        let rows = build_rows(self.page, self, &settings);
        // Keep the stored selection valid as row counts change.
        let clamped = self.selected_row(&rows);
        self.selected[self.page.index()] = clamped;

        div()
            .size_full()
            .relative()
            .overflow_hidden()
            .flex()
            .flex_col()
            .bg(rgb(BG))
            .text_color(rgb(TEXT))
            .track_focus(&self.focus)
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                this.handle_key(event, window, cx);
            }))
            .child(self.render_header(&settings, layout))
            .child(
                div()
                    .flex_1()
                    .min_h(px(0.))
                    .flex()
                    .flex_row()
                    .overflow_hidden()
                    .child(self.render_sidebar(layout, cx))
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.))
                            .min_h(px(0.))
                            .flex()
                            .flex_col()
                            .child(
                                div()
                                    .px(layout.s(24.))
                                    .pt(layout.s(20.))
                                    .min_w(px(0.))
                                    .whitespace_normal()
                                    .text_size(layout.s(24.))
                                    .font_weight(FontWeight::BOLD)
                                    .child(self.page.label()),
                            )
                            .child(self.render_rows(&rows, layout, cx)),
                    ),
            )
            .child(
                div()
                    .h(layout.s(48.).max(px(36.)))
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(layout.s(24.))
                    .px(layout.s(24.))
                    .overflow_hidden()
                    .bg(rgb(PANEL))
                    .border_t_1()
                    .border_color(rgb(BORDER))
                    .text_size(layout.s(14.))
                    .text_color(rgb(MUTED))
                    .child(div().flex_shrink_0().child("D-pad navigate"))
                    .child(div().flex_shrink_0().child("A select"))
                    .when(!layout.narrow(), |this| {
                        this.child(div().flex_shrink_0().child("← → adjust"))
                    })
                    .child(div().flex_shrink_0().child("B hide"))
                    .when(layout.width >= 900., |this| {
                        this.child(div().flex_shrink_0().child("LB / RB page"))
                    })
                    .child(div().flex_1().min_w(px(0.)))
                    .child(format!("{} / {}", self.page.index() + 1, Page::ALL.len())),
            )
            .when_some(self.render_picker(layout, cx), |this, picker| {
                this.child(picker)
            })
            .when_some(self.render_toast(layout), |this, toast| this.child(toast))
    }
}

// ---------------------------------------------------------------------------
// Entry point
// ---------------------------------------------------------------------------

pub fn run(state: AppState) {
    let start_hidden = state.start_hidden;
    gpui_platform::application().run(move |cx| {
        cx.set_quit_mode(QuitMode::Explicit);
        let bounds = cx
            .primary_display()
            .map(|display| display.bounds())
            .unwrap_or_else(|| Bounds::centered(None, size(px(1920.), px(1080.)), cx));
        cx.open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Fullscreen(bounds)),
                titlebar: None,
                focus: !start_hidden,
                show: !start_hidden,
                ..Default::default()
            },
            move |window, cx| cx.new(|cx| AllyApp::new(state, window, cx)),
        )
        .detach_and_log_err(cx);
        if !start_hidden {
            cx.activate(true);
        }
    });
}
