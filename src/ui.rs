//! Fullscreen, controller-first GPUI interface — a client of the
//! ally-ally daemon (`ally-ally-daemon.exe`), which owns settings,
//! hardware, OEM buttons, and IPC. This process only renders and sends
//! edits over the pipe; closing it (B, FSE task-view close, Alt+F4)
//! never stops the daemon.
//!
//! Navigation is our own state machine (selected page + selected row), fed
//! by `NavEvent`s from the gamepad poller (`input.rs`, XInput on Windows),
//! keyboard fallback on the root div, and mouse clicks. State comes from
//! the daemon: fetched at launch, polled every second (sensors, header,
//! queued warnings as toasts), and returned with every edit. All IPC runs
//! on a single worker thread so the UI never blocks on hardware.

use crate::client;
use crate::hw::ServiceState;
use crate::input::{NavButton, NavEvent};
use crate::ipc::{ApplyKind as Apply, FullState, HwAction};
use crate::model::{
    Binding, ControlId, ControllerMode, DisplayInfo, FanPreset, OemAction, OemButton, PerfMode,
    RefreshMode, Sensors, Settings, SystemInfo, WindowsPowerMode,
};
use crate::updates::{self, AssessedUpdate, UpdateStatus};
use gpui::{
    Bounds, Context, FocusHandle, FontWeight, KeyDownEvent, QuitMode, Render, ScrollHandle, Task,
    TaskExt, Window, WindowBounds, WindowOptions, div, prelude::*, px, rgb, size,
};
use std::collections::VecDeque;
use std::time::{Duration, Instant};

// ---------------------------------------------------------------------------
// Theme
// ---------------------------------------------------------------------------

/// Windows 11 Fluent tokens, resolved from the user's system theme
/// (light/dark) and accent colour at startup. Registry sources:
/// HKCU\Software\Microsoft\Windows\CurrentVersion\Themes\Personalize
/// AppsUseLightTheme, and HKCU\Software\Microsoft\Windows\DWM
/// AccentColor (ABGR DWORD). Off Windows: dark + default blue accent.
#[derive(Clone, Copy)]
struct Theme {
    light: bool,
    bg: u32,
    panel: u32,
    card: u32,
    card_selected: u32,
    border: u32,
    text: u32,
    muted: u32,
    faint: u32,
    accent: u32,
    accent_soft: u32,
    good: u32,
    warn: u32,
    bad: u32,
}

fn blend(a: u32, b: u32, t: f32) -> u32 {
    let mix = |shift: u32| {
        let (x, y) = ((a >> shift) & 0xFF, (b >> shift) & 0xFF);
        ((x as f32 + (y as f32 - x as f32) * t) as u32) << shift
    };
    mix(16) | mix(8) | mix(0)
}

impl Theme {
    fn resolve() -> Theme {
        let (light, accent) = system_theme();
        // Fluent neutral ramps (Win11 Settings-like surfaces).
        let (bg, panel, card, border, text, muted, faint) = if light {
            (
                0xF3F3F3, 0xF9F9F9, 0xFFFFFF, 0xE5E5E5, 0x1B1B1B, 0x5D5D5D, 0x8A8A8A,
            )
        } else {
            (
                0x202020, 0x2C2C2C, 0x2B2B2B, 0x3D3D3D, 0xFFFFFF, 0xC7C7C7, 0x9A9A9A,
            )
        };
        Theme {
            light,
            bg,
            panel,
            card,
            card_selected: blend(card, accent, if light { 0.14 } else { 0.28 }),
            border,
            text,
            muted,
            faint,
            accent,
            accent_soft: blend(bg, accent, if light { 0.16 } else { 0.32 }),
            good: if light { 0x0F7B0F } else { 0x6CCB5F },
            warn: if light { 0x9D5D00 } else { 0xFCE100 },
            bad: if light { 0xC42B1C } else { 0xFF99A4 },
        }
    }
}

fn theme() -> &'static Theme {
    static THEME: std::sync::OnceLock<Theme> = std::sync::OnceLock::new();
    THEME.get_or_init(Theme::resolve)
}

#[cfg(windows)]
fn system_theme() -> (bool, u32) {
    use windows::Win32::System::Registry::{HKEY_CURRENT_USER, RRF_RT_REG_DWORD, RegGetValueW};
    use windows::core::PCWSTR;
    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(Some(0)).collect()
    }
    fn dword(path: &str, value: &str) -> Option<u32> {
        let (path_w, value_w) = (wide(path), wide(value));
        let mut data = 0u32;
        let mut size = 4u32;
        // SAFETY: buffers sized as declared; NUL-terminated wide strings.
        let result = unsafe {
            RegGetValueW(
                HKEY_CURRENT_USER,
                PCWSTR(path_w.as_ptr()),
                PCWSTR(value_w.as_ptr()),
                RRF_RT_REG_DWORD,
                None,
                Some(&mut data as *mut u32 as *mut core::ffi::c_void),
                Some(&mut size),
            )
        };
        result.is_ok().then_some(data)
    }
    let light = dword(
        r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize",
        "AppsUseLightTheme",
    )
    .map(|v| v != 0)
    .unwrap_or(false);
    // AccentColor is stored ABGR; convert to RGB. Default Win11 blue.
    let accent = dword(r"Software\Microsoft\Windows\DWM", "AccentColor")
        .map(|abgr| {
            let (r, g, b) = (abgr & 0xFF, (abgr >> 8) & 0xFF, (abgr >> 16) & 0xFF);
            (r << 16) | (g << 8) | b
        })
        .filter(|a| *a != 0)
        .unwrap_or(0x0067C0);
    (light, accent)
}

#[cfg(not(windows))]
fn system_theme() -> (bool, u32) {
    (false, 0x0067C0)
}

// ---------------------------------------------------------------------------
// Button glyphs (assets/buttons; Zacksly CC BY 3.0 — see ATTRIBUTION.md)
// ABXY are colored and used as-is; the rest are monochrome white and are
// recolored from their alpha channel to the theme text colour, so they
// work on light and dark themes.
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum Glyph {
    A,
    B,
    X,
    Y,
    Back,
    Start,
    Lb,
    Rb,
    Lt,
    Rt,
    Ls,
    Rs,
    DpadX,
    DpadY,
    DpadU,
    DpadD,
    DpadL,
    DpadR,
    CommandCenter,
    ArmoryCrate,
}

impl Glyph {
    fn bytes(self) -> &'static [u8] {
        match self {
            Glyph::A => include_bytes!("../assets/buttons/a.png"),
            Glyph::B => include_bytes!("../assets/buttons/b.png"),
            Glyph::X => include_bytes!("../assets/buttons/x.png"),
            Glyph::Y => include_bytes!("../assets/buttons/y.png"),
            Glyph::Back => include_bytes!("../assets/buttons/back.png"),
            Glyph::Start => include_bytes!("../assets/buttons/start.png"),
            Glyph::Lb => include_bytes!("../assets/buttons/lb.png"),
            Glyph::Rb => include_bytes!("../assets/buttons/rb.png"),
            Glyph::Lt => include_bytes!("../assets/buttons/lt.png"),
            Glyph::Rt => include_bytes!("../assets/buttons/rt.png"),
            Glyph::Ls => include_bytes!("../assets/buttons/ls.png"),
            Glyph::Rs => include_bytes!("../assets/buttons/rs.png"),
            Glyph::DpadX => include_bytes!("../assets/buttons/dpad-x.png"),
            Glyph::DpadY => include_bytes!("../assets/buttons/dpad-y.png"),
            Glyph::DpadU => include_bytes!("../assets/buttons/dpad-u.png"),
            Glyph::DpadD => include_bytes!("../assets/buttons/dpad-d.png"),
            Glyph::DpadL => include_bytes!("../assets/buttons/dpad-l.png"),
            Glyph::DpadR => include_bytes!("../assets/buttons/dpad-r.png"),
            Glyph::CommandCenter => include_bytes!("../assets/buttons/command-center.png"),
            Glyph::ArmoryCrate => include_bytes!("../assets/buttons/armory-crate.png"),
        }
    }

    fn monochrome(self) -> bool {
        !matches!(self, Glyph::A | Glyph::B | Glyph::X | Glyph::Y)
    }

    fn image(self) -> std::sync::Arc<gpui::RenderImage> {
        static CACHE: std::sync::OnceLock<
            std::sync::Mutex<std::collections::HashMap<Glyph, std::sync::Arc<gpui::RenderImage>>>,
        > = std::sync::OnceLock::new();
        let cache = CACHE.get_or_init(Default::default);
        if let Some(img) = cache.lock().unwrap().get(&self) {
            return img.clone();
        }
        let decoded = image::load_from_memory(self.bytes())
            .expect("embedded glyph PNG decodes")
            .to_rgba8();
        let (w, h) = decoded.dimensions();
        let tint = theme().text;
        let (tr, tg, tb) = ((tint >> 16) as u8, (tint >> 8) as u8, tint as u8);
        let mut bgra = image::RgbaImage::new(w, h);
        for (dst, src) in bgra.pixels_mut().zip(decoded.pixels()) {
            let [r, g, b, a] = src.0;
            // RenderImage wants BGRA; monochrome glyphs take the tint.
            *dst = if self.monochrome() {
                image::Rgba([tb, tg, tr, a])
            } else {
                image::Rgba([b, g, r, a])
            };
        }
        let img = std::sync::Arc::new(gpui::RenderImage::new(vec![image::Frame::new(bgra)]));
        cache.lock().unwrap().insert(self, img.clone());
        img
    }

    fn element(self, size: f32) -> gpui::AnyElement {
        gpui::img(self.image())
            .size(px(size))
            .flex_shrink_0()
            .into_any_element()
    }
}

fn hint(
    glyphs: impl IntoIterator<Item = Glyph>,
    label: &'static str,
    layout: Layout,
) -> gpui::AnyElement {
    let glyph_size = layout.s(24.).as_f32();
    let glyphs = glyphs
        .into_iter()
        .map(|glyph| glyph.element(glyph_size))
        .collect::<Vec<_>>();

    div()
        .flex()
        .flex_row()
        .items_center()
        .flex_shrink_0()
        .gap(layout.s(8.))
        .child(
            div()
                .flex()
                .items_center()
                .gap(layout.s(4.))
                .children(glyphs),
        )
        .child(label)
        .into_any_element()
}

fn glyph_for_control(control: ControlId) -> Option<Glyph> {
    Some(match control {
        ControlId::A => Glyph::A,
        ControlId::B => Glyph::B,
        ControlId::X => Glyph::X,
        ControlId::Y => Glyph::Y,
        ControlId::DPadUp => Glyph::DpadU,
        ControlId::DPadDown => Glyph::DpadD,
        ControlId::DPadLeft => Glyph::DpadL,
        ControlId::DPadRight => Glyph::DpadR,
        ControlId::LB => Glyph::Lb,
        ControlId::RB => Glyph::Rb,
        ControlId::LT => Glyph::Lt,
        ControlId::RT => Glyph::Rt,
        ControlId::L3 => Glyph::Ls,
        ControlId::R3 => Glyph::Rs,
        ControlId::View => Glyph::Back,
        ControlId::Menu => Glyph::Start,
        ControlId::M1 | ControlId::M2 => return None,
    })
}

// ---------------------------------------------------------------------------
// Responsive layout
// ---------------------------------------------------------------------------

/// Sizes derived from the window's logical bounds each frame. The Ally's
/// 1920x1080 panel at 125-150% Windows scaling reports ~1536x864 or
/// 1280x720 logical pixels, so nothing may assume 1920 wide: fixed widths
/// (264px sidebar, 220px slider, 900px toast) and unwrapped text overflow
/// at those sizes. `scale` keeps those dimensions responsive and applies the
/// 150% UI zoom; text containers also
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
    const UI_SCALE: f32 = 1.5;

    fn from_window(window: &Window) -> Self {
        let size = window.bounds().size;
        let width = size.width.as_f32().max(320.);
        let height = size.height.as_f32().max(240.);
        // Preserve responsive scaling, then apply the requested 150% UI size.
        let scale = (width / 1600.).min(height / 900.).clamp(0.6, 1.0) * Self::UI_SCALE;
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

    fn design_width(&self) -> f32 {
        self.width / self.scale
    }

    fn sidebar_width(&self) -> gpui::Pixels {
        self.s((self.width * 0.17).clamp(148., 264.))
    }

    fn narrow(&self) -> bool {
        self.design_width() < 1150.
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
    Updates,
    System,
}

impl Page {
    const ALL: [Page; 7] = [
        Page::Performance,
        Page::Display,
        Page::Battery,
        Page::Controller,
        Page::Buttons,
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
    // Updates
    SelfUpdate,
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
    StopAsusOnStartup,
    Vram,
    BootSound,
    StatusLed,
    ConfigPath,
    AboutVersion,
    AboutPlanned,
    AboutCredits,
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
}

#[derive(Debug, Clone)]
struct Row {
    id: RowId,
    /// Section header rendered above this row, if it starts a group.
    section: Option<&'static str>,
    label: String,
    hint: Option<String>,
    control: Control,
    glyph: Option<Glyph>,
}

impl Row {
    fn new(id: RowId, label: impl Into<String>, control: Control) -> Self {
        Row {
            id,
            section: None,
            label: label.into(),
            hint: None,
            control,
            glyph: None,
        }
    }

    fn glyph(mut self, glyph: Option<Glyph>) -> Self {
        self.glyph = glyph;
        self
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
}

#[derive(Debug, Clone)]
struct PickerOption {
    label: String,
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
}

// ---------------------------------------------------------------------------
// Updates state
// ---------------------------------------------------------------------------

enum SelfUpdateState {
    Idle,
    Checking,
    UpToDate,
    Available(String),
    Downloading(String),
    Error(String),
}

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

// ---------------------------------------------------------------------------
// The app entity
// ---------------------------------------------------------------------------

/// Handed to the UI by the `ally-ally` bin: nav channel, mock flag, the
/// daemon state fetched at launch (if reachable), and startup warnings.
pub struct UiState {
    pub nav_rx: flume::Receiver<NavEvent>,
    pub mock: bool,
    pub initial_state: Option<FullState>,
    pub startup_warnings: Vec<String>,
}

/// Work for the single IPC worker thread. Serialised so edits, hardware
/// actions, and polls can't interleave into stale-state overwrites.
enum Job {
    Poll,
    Update(Settings, Apply),
    Hw {
        action: HwAction,
        success: Option<String>,
        error_prefix: &'static str,
    },
}

enum JobResult {
    State(Box<FullState>),
    Updated {
        full: Option<Box<FullState>>,
        warnings: Vec<String>,
    },
    HwDone {
        full: Option<Box<FullState>>,
        success: Option<String>,
    },
    Failed(String),
    PollFailed(String),
}

fn spawn_ipc_worker(mock: bool) -> (flume::Sender<Job>, flume::Receiver<JobResult>) {
    let (job_tx, job_rx) = flume::unbounded::<Job>();
    let (result_tx, result_rx) = flume::unbounded::<JobResult>();
    std::thread::Builder::new()
        .name("ally-ally-ui-ipc".into())
        .spawn(move || {
            let mut last_ensure: Option<Instant> = None;
            while let Ok(job) = job_rx.recv() {
                let result = match job {
                    Job::Poll => match client::get_full_state() {
                        Ok(state) => JobResult::State(Box::new(state)),
                        Err(e) => {
                            // Daemon died (or never started): try to
                            // respawn it, at most every 5 s.
                            let due =
                                last_ensure.is_none_or(|t| t.elapsed() >= Duration::from_secs(5));
                            if due {
                                last_ensure = Some(Instant::now());
                                crate::log!("daemon poll failed ({e:#}); ensuring daemon");
                                match client::ensure_daemon(mock)
                                    .and_then(|()| client::get_full_state())
                                {
                                    Ok(state) => JobResult::State(Box::new(state)),
                                    Err(e2) => JobResult::PollFailed(format!("{e2:#}")),
                                }
                            } else {
                                JobResult::PollFailed(format!("{e:#}"))
                            }
                        }
                    },
                    Job::Update(settings, apply) => {
                        match client::update_settings(&settings, apply) {
                            Ok(response) => JobResult::Updated {
                                full: response.full_state.map(Box::new),
                                warnings: response.warnings,
                            },
                            Err(e) => JobResult::Failed(format!("Saving settings: {e:#}")),
                        }
                    }
                    Job::Hw {
                        action,
                        success,
                        error_prefix,
                    } => match client::hw_action(&action) {
                        Ok(response) => JobResult::HwDone {
                            full: response.full_state.map(Box::new),
                            success,
                        },
                        Err(e) => JobResult::Failed(format!("{error_prefix}: {e:#}")),
                    },
                };
                if result_tx.send(result).is_err() {
                    break;
                }
            }
        })
        .expect("spawning UI IPC worker");
    (job_tx, result_rx)
}

struct AllyApp {
    /// Local copy of daemon settings; edits mutate this, then ship the
    /// whole thing via `update_settings`.
    settings: Settings,
    mock: bool,
    config_path: String,
    daemon_connected: bool,
    jobs: flume::Sender<Job>,

    page: Page,
    selected: [usize; 7],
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
    self_update: SelfUpdateState,

    /// Which binding layer the Controller page is editing.
    secondary_layer: bool,

    clock: String,

    _tasks: Vec<Task<()>>,
}

impl AllyApp {
    fn new(state: UiState, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let UiState {
            nav_rx,
            mock,
            initial_state,
            startup_warnings,
        } = state;

        let focus = cx.focus_handle();
        focus.focus(window, cx);

        let (jobs, job_results) = spawn_ipc_worker(mock);

        let mut app = AllyApp {
            settings: Settings::default(),
            mock,
            config_path: String::new(),
            daemon_connected: false,
            jobs,
            page: Page::Performance,
            selected: [0; 7],
            focus,
            scroll: ScrollHandle::new(),
            picker_scroll: ScrollHandle::new(),
            picker: None,
            toast: None,
            toast_queue: startup_warnings.into(),
            system: SystemInfo::default(),
            sensors: Sensors::default(),
            display: None,
            services: Vec::new(),
            services_error: None,
            updates: UpdatesState::NotChecked,
            self_update: SelfUpdateState::Idle,
            secondary_layer: false,
            clock: clock_now(),
            _tasks: Vec::new(),
        };
        if let Some(full) = initial_state {
            app.apply_full_state(full);
        }
        app.advance_toast();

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

        // IPC worker results.
        app._tasks.push(cx.spawn_in(window, async move |this, cx| {
            while let Ok(result) = job_results.recv_async().await {
                if this
                    .update_in(cx, |this, _, cx| {
                        this.handle_job_result(result);
                        cx.notify();
                    })
                    .is_err()
                {
                    break;
                }
            }
        }));

        // 1 s poll: clock, toast expiry, daemon state.
        app._tasks.push(cx.spawn_in(window, async move |this, cx| {
            loop {
                cx.background_executor().timer(Duration::from_secs(1)).await;
                if this
                    .update_in(cx, |this, _, cx| {
                        this.tick();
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

    // -- daemon state --------------------------------------------------------

    fn apply_full_state(&mut self, full: FullState) {
        self.settings = full.settings;
        self.system = full.system;
        self.sensors = full.sensors;
        self.display = full.display;
        self.services = full.services;
        self.services_error = full.services_error;
        self.mock = full.mock;
        self.config_path = full.config_path;
        self.daemon_connected = true;
        for warning in full.warnings {
            self.toast(warning);
        }
    }

    fn handle_job_result(&mut self, result: JobResult) {
        match result {
            JobResult::State(full) => self.apply_full_state(*full),
            JobResult::Updated { full, warnings } => {
                if let Some(full) = full {
                    self.apply_full_state(*full);
                }
                if !warnings.is_empty() {
                    self.toast(warnings.join("; "));
                }
            }
            JobResult::HwDone { full, success } => {
                if let Some(full) = full {
                    self.apply_full_state(*full);
                }
                if let Some(message) = success {
                    self.toast(message);
                }
            }
            JobResult::Failed(message) => {
                crate::log!("IPC job failed: {message}");
                self.toast(message);
            }
            JobResult::PollFailed(message) => {
                if self.daemon_connected {
                    crate::log!("daemon connection lost: {message}");
                    self.toast("Daemon connection lost — retrying…");
                }
                self.daemon_connected = false;
            }
        }
    }

    fn settings_snapshot(&self) -> Settings {
        self.settings.clone()
    }

    /// Mutate local settings, then ship them to the daemon to persist +
    /// apply. The returned full state replaces the local copy.
    fn commit(&mut self, mutate: impl FnOnce(&mut Settings), apply: Apply) {
        mutate(&mut self.settings);
        let _ = self.jobs.send(Job::Update(self.settings.clone(), apply));
    }

    fn hw_action(&mut self, action: HwAction, success: Option<String>, error_prefix: &'static str) {
        let _ = self.jobs.send(Job::Hw {
            action,
            success,
            error_prefix,
        });
    }

    fn refresh_from_daemon(&mut self) {
        let _ = self.jobs.send(Job::Poll);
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

    fn tick(&mut self) {
        self.clock = clock_now();
        if self
            .toast
            .as_ref()
            .is_some_and(|(_, expiry)| Instant::now() >= *expiry)
        {
            self.advance_toast();
        }
        self.refresh_from_daemon();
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
            // B closes the UI only; the daemon keeps running.
            NavButton::Back => {
                crate::log!("B pressed; closing UI (daemon keeps running)");
                cx.quit();
            }
            NavButton::PrevPage => self.switch_page(-1),
            NavButton::NextPage => self.switch_page(1),
            NavButton::Menu | NavButton::View => {}
        }
    }

    fn switch_page(&mut self, dir: i32) {
        self.page = self.page.shifted(dir);
        if matches!(self.page, Page::System | Page::Display) {
            self.refresh_from_daemon();
        }
        let rows = self.rows();
        self.scroll_to_selected(&rows);
    }

    fn goto_page(&mut self, page: Page) {
        self.page = page;
        if page == Page::System {
            self.refresh_from_daemon();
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
                let mut choices = self
                    .display
                    .as_ref()
                    .map(|display| display.refresh_modes_for(settings.resolution))
                    .unwrap_or_else(|| vec![RefreshMode::Auto]);
                if !choices.contains(&settings.refresh) {
                    choices.push(settings.refresh);
                }
                let next = cycle(&choices, settings.refresh, dir);
                self.commit(|s| s.refresh = next, Apply::Refresh);
            }
            RowId::Resolution => {
                let mut choices = self
                    .display
                    .as_ref()
                    .map(DisplayInfo::available_resolutions)
                    .unwrap_or_default();
                if !choices.contains(&settings.resolution) {
                    choices.push(settings.resolution);
                }
                let next = cycle(&choices, settings.resolution, dir);
                let refresh =
                    if settings.refresh == RefreshMode::Auto {
                        settings.refresh
                    } else if let Some(display) = &self.display {
                        RefreshMode::from_hz(display.best_refresh_rate(
                            next,
                            settings.refresh.target_hz(self.sensors.on_ac),
                        ))
                    } else {
                        settings.refresh
                    };
                self.commit(
                    move |s| {
                        s.resolution = next;
                        s.refresh = refresh;
                    },
                    Apply::Resolution,
                );
            }
            RowId::BrightnessUp | RowId::BrightnessDown => {
                if adjust == Adjust::Confirm {
                    let up = id == RowId::BrightnessUp;
                    self.hw_action(HwAction::Brightness { up }, None, "Brightness");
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
                    self.hw_action(
                        HwAction::ChargeFullOnce,
                        Some(format!(
                            "Charging to 100% this once (saved limit stays {}%)",
                            settings.battery_limit
                        )),
                        "Battery limit",
                    );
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

            // -- Updates --------------------------------------------------------
            RowId::SelfUpdate => {
                if adjust == Adjust::Confirm {
                    self.start_self_update(cx);
                }
            }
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
            | RowId::AboutPlanned
            | RowId::AboutCredits => {}
            RowId::StopServices | RowId::RestoreServices => {
                if adjust == Adjust::Confirm {
                    let stopped = id == RowId::StopServices;
                    self.hw_action(
                        HwAction::SetAsusServicesStopped { stopped },
                        Some(
                            if stopped {
                                "ASUS services stopped — ally-ally owns the OEM buttons"
                            } else {
                                "ASUS services restored"
                            }
                            .into(),
                        ),
                        "ASUS services",
                    );
                }
            }
            RowId::Autostart => {
                // Registers the daemon exe (daemon handles the op, so
                // current_exe there is the daemon).
                let next = !settings.autostart;
                self.commit(|s| s.autostart = next, Apply::None);
                self.hw_action(
                    HwAction::SetAutostart { on: next },
                    None,
                    "Start with Windows",
                );
            }
            RowId::StopAsusOnStartup => {
                let next = !settings.stop_asus_services;
                self.commit(|s| s.stop_asus_services = next, Apply::None);
                self.toast(if next {
                    "ASUS services will be stopped on next daemon start"
                } else {
                    "ASUS services will be left alone on daemon start"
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
                self.hw_action(
                    HwAction::SetApuVram { gb: next },
                    Some("APU VRAM set — takes effect after a reboot".into()),
                    "APU VRAM",
                );
            }
            RowId::BootSound => {
                let next = !settings.boot_sound;
                self.commit(|s| s.boot_sound = next, Apply::None);
                self.hw_action(HwAction::SetBootSound { on: next }, None, "Boot sound");
            }
            RowId::StatusLed => {
                let next = !settings.status_led;
                self.commit(|s| s.status_led = next, Apply::None);
                self.hw_action(HwAction::SetStatusLed { on: next }, None, "Status LED");
            }
            RowId::Quit => {
                if adjust == Adjust::Confirm {
                    crate::log!("quit daemon + UI requested from System page");
                    // Synchronous (bounded by client timeout): exiting
                    // first could kill the request in flight. A dead
                    // daemon just means there's nothing to quit.
                    if let Err(e) = client::quit_daemon() {
                        crate::log!("quit_daemon failed (daemon already gone?): {e:#}");
                    }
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
                .map(|b| PickerOption { label: b.label() })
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
                .map(|a| PickerOption { label: a.label() })
                .collect(),
            values: options.into_iter().map(PickerValue::Oem).collect(),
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
            _ => {}
        }
    }

    // -- updates -------------------------------------------------------------

    fn start_self_update(&mut self, cx: &mut Context<Self>) {
        match &self.self_update {
            SelfUpdateState::Checking | SelfUpdateState::Downloading(_) => return,
            SelfUpdateState::Available(version) => {
                let version = version.clone();
                self.self_update = SelfUpdateState::Downloading(version.clone());
                let (tx, rx) = flume::bounded::<Result<(), String>>(1);
                std::thread::spawn(move || {
                    let result = crate::self_update::download_and_launch_installer(&version)
                        .map(|_| ())
                        .map_err(|e| format!("{e:#}"));
                    let _ = tx.send(result);
                });
                let task = cx.spawn(async move |this, cx| {
                    let result = rx.recv_async().await;
                    let _ = this.update(cx, |this, cx| {
                        match result {
                            Ok(Ok(())) => {
                                this.toast("Installer launched — ally-ally will restart");
                                // Installer stops daemon + UI and relaunches.
                                cx.quit();
                            }
                            Ok(Err(e)) => {
                                this.self_update = SelfUpdateState::Error(e.clone());
                                this.toast(format!("Self-update failed: {e}"));
                            }
                            Err(_) => {
                                this.self_update =
                                    SelfUpdateState::Error("download thread died".into());
                            }
                        }
                        cx.notify();
                    });
                });
                self._tasks.push(task);
            }
            _ => {
                self.self_update = SelfUpdateState::Checking;
                let (tx, rx) = flume::bounded::<Result<Option<String>, String>>(1);
                std::thread::spawn(move || {
                    let _ =
                        tx.send(crate::self_update::check_latest().map_err(|e| format!("{e:#}")));
                });
                let task = cx.spawn(async move |this, cx| {
                    let result = rx.recv_async().await;
                    let _ = this.update(cx, |this, cx| {
                        match result {
                            Ok(Ok(Some(version))) => {
                                this.toast(format!("ally-ally v{version} available"));
                                this.self_update = SelfUpdateState::Available(version);
                            }
                            Ok(Ok(None)) => {
                                this.self_update = SelfUpdateState::UpToDate;
                                this.toast("ally-ally is up to date");
                            }
                            Ok(Err(e)) => {
                                this.self_update = SelfUpdateState::Error(e.clone());
                                this.toast(format!("Update check failed: {e}"));
                            }
                            Err(_) => {
                                this.self_update =
                                    SelfUpdateState::Error("check thread died".into());
                            }
                        }
                        cx.notify();
                    });
                });
                self._tasks.push(task);
            }
        }
    }

    fn start_update_check(&mut self, cx: &mut Context<Self>) {
        if matches!(self.updates, UpdatesState::Checking) {
            return;
        }
        self.updates = UpdatesState::Checking;
        let model_code = self.system.model.asus_model_code().to_string();
        let bios_version = self.system.bios_version.clone();
        let (tx, rx) = flume::bounded::<Result<Vec<AssessedUpdate>, String>>(1);

        // Blocking HTTP on a plain thread; installed-driver inventory
        // comes from the daemon. Result returns over the channel into a
        // GPUI task.
        std::thread::spawn(move || {
            let result = (|| -> Result<Vec<AssessedUpdate>, String> {
                let catalogue =
                    updates::fetch_updates(&model_code).map_err(|e| format!("{e:#}"))?;
                let (installed, mcu) = client::get_drivers().unwrap_or_default();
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
    let current = match app.display.as_ref() {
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
        rows.push(
            Row::new(
                RowId::Binding(control),
                control.label(),
                Control::Picker(binding.label()),
            )
            .glyph(glyph_for_control(control)),
        );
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
        )
        .glyph(match button {
            OemButton::CommandCenter => Some(Glyph::CommandCenter),
            OemButton::ArmouryCrate => Some(Glyph::ArmoryCrate),
            OemButton::Paddle => None,
        });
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

fn updates_rows(app: &AllyApp) -> Vec<Row> {
    let checking = matches!(app.updates, UpdatesState::Checking);
    let (self_label, self_action) = match &app.self_update {
        SelfUpdateState::Idle => (
            format!("ally-ally v{}", crate::self_update::CURRENT_VERSION),
            "Check for app update".to_string(),
        ),
        SelfUpdateState::Checking => ("Checking GitHub…".into(), "Checking…".into()),
        SelfUpdateState::UpToDate => (
            format!(
                "ally-ally v{} is the latest",
                crate::self_update::CURRENT_VERSION
            ),
            "Check again".into(),
        ),
        SelfUpdateState::Available(v) => (
            format!("ally-ally v{v} available"),
            format!("Update to v{v}"),
        ),
        SelfUpdateState::Downloading(v) => (
            format!("Downloading installer v{v}…"),
            "Downloading…".into(),
        ),
        SelfUpdateState::Error(e) => (format!("Update failed: {e}"), "Retry".into()),
    };
    let mut rows = vec![
        Row::new(RowId::SelfUpdate, self_label, Control::Action(self_action))
            .section("ally-ally")
            .hint("Downloads the new installer, verifies its checksum, and runs it. The installer deletes itself afterwards."),
        Row::new(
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
                Control::InfoColoured(format!("Check failed: {e}"), theme().bad),
            ));
        }
        UpdatesState::Done(list) => {
            let newer = app.updates.newer_count();
            rows.push(Row::new(
                RowId::UpdatesSummary,
                "Status",
                if newer == 0 {
                    Control::InfoColoured("No updates available".into(), theme().good)
                } else {
                    Control::InfoColoured(format!("{newer} update(s) available"), theme().warn)
                },
            ));
            for (i, assessed) in list.iter().enumerate() {
                let installed = assessed.installed_version.as_deref().unwrap_or("unknown");
                let (status_text, colour) = match assessed.status {
                    UpdateStatus::Newer => ("Update", theme().warn),
                    UpdateStatus::UpToDate => ("Up to date", theme().good),
                    UpdateStatus::Unknown => ("Unknown", theme().muted),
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
            Control::Info(app.config_path.clone()),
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
            Control::Info("Overlay · AutoTDP · gyro".into()),
        ),
        Row::new(
            RowId::AboutCredits,
            "Button icons",
            Control::Info("Zacksly · CC BY 3.0 · zacksly.itch.io".into()),
        )
        .hint("Xbox Series Button Icons and Controls by Zacksly, licensed under CC BY 3.0. Monochrome glyphs are recolored to match your Windows theme."),
        Row::new(
            RowId::Quit,
            "Quit ally-ally + daemon",
            Control::Action("Quit".into()),
        )
        .hint("B closes only this UI; the daemon keeps OEM buttons and quick settings working. This stops both."),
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
        let stats = if layout.design_width() >= 1400. {
            format!(
                "{} · {} W   CPU {}   GPU {}   Battery {} ({})",
                settings.active_mode.label(),
                spl,
                fmt_temp(self.sensors.cpu_temp_c),
                fmt_temp(self.sensors.gpu_temp_c),
                battery,
                power,
            )
        } else if layout.design_width() >= 1050. {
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
            .h(layout.s(56.).max(layout.s(42.)))
            .flex()
            .flex_row()
            .items_center()
            .gap(layout.s(16.))
            .px(layout.s(24.))
            .overflow_hidden()
            .child(
                div()
                    .flex_shrink_0()
                    .text_size(layout.s(16.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .child("ally-ally"),
            )
            .when(!layout.narrow(), |this| {
                this.child(
                    div()
                        .flex_shrink_0()
                        .text_size(layout.s(16.))
                        .text_color(rgb(theme().muted))
                        .child(self.system.model.label()),
                )
            })
            .when(self.mock, |this| {
                this.child(
                    div()
                        .px(layout.s(8.))
                        .py(layout.s(4.))
                        .rounded_md()
                        .bg(rgb(theme().accent_soft))
                        .text_color(rgb(theme().warn))
                        .text_size(layout.s(14.))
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
                    .text_color(rgb(theme().muted))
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
                let selection_bar =
                    div()
                        .w(layout.s(4.))
                        .h(layout.s(28.))
                        .rounded_full()
                        .bg(if selected {
                            rgb(theme().accent)
                        } else {
                            rgb(theme().panel)
                        });
                div()
                    .id(gpui::ElementId::named_usize("page", page.index()))
                    .flex_shrink_0()
                    .min_h(layout.s(44.).max(layout.s(36.)))
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(layout.s(12.))
                    .px(layout.s(12.))
                    .py(layout.s(6.))
                    .rounded_md()
                    .cursor_pointer()
                    .when(selected, |this| this.bg(rgb(theme().card_selected)))
                    .hover(|this| this.bg(rgb(theme().card)))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.goto_page(page);
                        cx.notify();
                    }))
                    .child(selection_bar)
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.))
                            .whitespace_normal()
                            .text_size(layout.s(16.))
                            .when(selected, |this| this.font_weight(FontWeight::SEMIBOLD))
                            .text_color(if selected {
                                rgb(theme().text)
                            } else {
                                rgb(theme().muted)
                            })
                            .child(page.label()),
                    )
                    .when(page == Page::Updates && newer > 0, |this| {
                        this.child(
                            div()
                                .min_w(layout.s(26.))
                                .h(layout.s(26.))
                                .flex()
                                .items_center()
                                .justify_center()
                                .rounded_full()
                                .bg(rgb(theme().accent))
                                .text_size(layout.s(14.))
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
            .gap(layout.s(4.))
            .p(layout.s(12.))
            .children(items)
            .child(div().flex_1())
            .child(
                div()
                    .px(layout.s(12.))
                    .min_w(px(0.))
                    .whitespace_normal()
                    .text_size(layout.s(14.))
                    .text_color(rgb(theme().faint))
                    .child("LB / RB switch page"),
            )
    }

    fn render_control(&self, control: &Control, layout: Layout) -> gpui::AnyElement {
        match control {
            Control::Slider { fraction, text } => {
                // Bar shrinks with the window; the value stays readable.
                let bar_width = layout.s((layout.width * 0.15).clamp(84., 220.)).as_f32();
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .flex_shrink_0()
                    .gap(layout.s(12.))
                    .child(
                        div()
                            .relative()
                            .w(px(bar_width))
                            .h(layout.s(20.))
                            .flex()
                            .items_center()
                            .child(
                                div()
                                    .w_full()
                                    .h(layout.s(4.))
                                    .rounded_full()
                                    .bg(rgb(theme().border))
                                    .child(
                                        div()
                                            .w(px(bar_width * fraction))
                                            .h_full()
                                            .rounded_full()
                                            .bg(rgb(theme().accent)),
                                    ),
                            )
                            .child(
                                div()
                                    .absolute()
                                    .left(
                                        px((bar_width * fraction - layout.s(9.).as_f32()).max(0.)),
                                    )
                                    .size(layout.s(18.))
                                    .rounded_full()
                                    .bg(rgb(theme().accent))
                                    .border_2()
                                    .border_color(rgb(theme().card)),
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
                        .w(layout.s(44.))
                        .h(layout.s(24.))
                        .rounded_full()
                        .p(layout.s(3.))
                        .flex()
                        .border_1()
                        .when(*on, |this| {
                            this.justify_end()
                                .bg(rgb(theme().accent))
                                .border_color(rgb(theme().accent))
                        })
                        .when(!*on, |this| {
                            this.justify_start()
                                .bg(rgb(theme().card))
                                .border_color(rgb(theme().faint))
                        })
                        .child(div().size(layout.s(16.)).rounded_full().bg(if *on {
                            rgb(0xFFFFFF)
                        } else {
                            rgb(theme().muted)
                        })),
                )
                .child(
                    div()
                        .min_w(layout.s(40.))
                        .text_size(layout.s(16.))
                        .text_color(if *on {
                            rgb(theme().text)
                        } else {
                            rgb(theme().muted)
                        })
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
                .child(
                    div()
                        .flex_shrink_0()
                        .text_color(rgb(theme().faint))
                        .child("‹"),
                )
                .child(
                    div()
                        .min_w(layout.s((layout.width * 0.11).clamp(76., 150.)))
                        .max_w(layout.s((layout.width * 0.22).clamp(110., 240.)))
                        .whitespace_normal()
                        .text_center()
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(text.clone()),
                )
                .child(div().text_color(rgb(theme().faint)).child("›"))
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
                        .max_w(layout.s((layout.width * 0.24).clamp(120., 300.)))
                        .whitespace_normal()
                        .text_right()
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(text.clone()),
                )
                .child(div().text_color(rgb(theme().faint)).child("›"))
                .into_any_element(),
            Control::Action(text) => div()
                .flex_shrink_0()
                .max_w(layout.s((layout.width * 0.26).clamp(130., 320.)))
                .whitespace_normal()
                .text_center()
                .text_size(layout.s(16.))
                .px(layout.s(16.))
                .py(layout.s(8.))
                .rounded_md()
                .bg(rgb(theme().accent))
                .text_color(rgb(0xFFFFFF))
                .font_weight(FontWeight::SEMIBOLD)
                .child(text.clone())
                .into_any_element(),
            Control::Info(text) => div()
                .flex_shrink(1.)
                .min_w(px(0.))
                .max_w(layout.s((layout.width * 0.36).clamp(150., 560.)))
                .whitespace_normal()
                .overflow_hidden()
                .text_size(layout.s(16.))
                .text_right()
                .text_color(rgb(theme().muted))
                .child(text.clone())
                .into_any_element(),
            Control::InfoColoured(text, colour) => div()
                .flex_shrink(1.)
                .min_w(px(0.))
                .max_w(layout.s((layout.width * 0.36).clamp(150., 560.)))
                .whitespace_normal()
                .overflow_hidden()
                .text_size(layout.s(16.))
                .text_right()
                .text_color(rgb(*colour))
                .font_weight(FontWeight::SEMIBOLD)
                .child(text.clone())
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
                        .pt(layout.s(24.))
                        .pb(layout.s(8.))
                        .min_w(px(0.))
                        .whitespace_normal()
                        .text_size(layout.s(17.))
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(section.to_string())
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
                    .px(layout.s(16.))
                    .py(layout.s(14.))
                    .overflow_hidden()
                    .rounded_lg()
                    .border_1()
                    .cursor_pointer()
                    .when(is_selected, |this| {
                        this.bg(rgb(theme().card_selected))
                            .border_color(rgb(theme().accent))
                    })
                    .when(!is_selected, |this| {
                        this.bg(rgb(theme().card)).border_color(rgb(theme().border))
                    })
                    .hover(|this| this.bg(rgb(theme().card_selected)))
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
                            .w(layout.s(4.))
                            .flex_shrink_0()
                            .self_stretch()
                            .rounded_full()
                            .bg(if is_selected {
                                rgb(theme().accent)
                            } else {
                                rgb(theme().card)
                            }),
                    )
                    .when_some(row.glyph, |this, glyph| {
                        this.child(glyph.element(layout.s(36.).as_f32()))
                    })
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
                            .gap(layout.s(4.))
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
                                        .text_color(rgb(theme().muted))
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
            .px(layout.s(32.))
            .pb(layout.s(32.))
            .flex()
            .flex_col()
            .gap(layout.s(8.))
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
                let selection_bar =
                    div()
                        .w(layout.s(4.))
                        .h(layout.s(24.))
                        .rounded_full()
                        .bg(if is_selected {
                            rgb(theme().accent)
                        } else {
                            rgb(theme().panel)
                        });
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
                    .when(is_selected, |this| this.bg(rgb(theme().card_selected)))
                    .hover(|this| this.bg(rgb(theme().card_selected)))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        cx.stop_propagation();
                        if let Some(picker) = &mut this.picker {
                            picker.selected = i;
                        }
                        this.apply_picker_selection();
                        cx.notify();
                    }))
                    .child(selection_bar)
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
                        .w(layout
                            .s(560.)
                            .min(px(layout.width - layout.s(32.).as_f32())))
                        .max_h(
                            layout
                                .s(760.)
                                .min(px(layout.height - layout.s(32.).as_f32())),
                        )
                        .flex()
                        .flex_col()
                        .rounded_2xl()
                        .border_1()
                        .border_color(rgb(theme().border))
                        .bg(rgb(theme().panel))
                        .shadow_xl()
                        .occlude()
                        .child(
                            div()
                                .px(layout.s(20.))
                                .py(layout.s(16.))
                                .border_b_1()
                                .border_color(rgb(theme().border))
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
                                            .text_color(rgb(theme().muted))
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
                                .p(layout.s(12.))
                                .flex()
                                .flex_col()
                                .gap(layout.s(4.))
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
                        .max_w(layout.s(900.).min(px(layout.width * 0.92)))
                        .whitespace_normal()
                        .overflow_hidden()
                        .text_size(layout.s(16.))
                        .px(layout.s(20.))
                        .py(layout.s(12.))
                        .rounded_xl()
                        .border_1()
                        .border_color(rgb(theme().border))
                        .bg(rgb(theme().card_selected))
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
            .bg(rgb(theme().bg))
            .text_color(rgb(theme().text))
            .font_family("Segoe UI Variable Text")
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
                                    .px(layout.s(32.))
                                    .pt(layout.s(16.))
                                    .pb(layout.s(8.))
                                    .min_w(px(0.))
                                    .whitespace_normal()
                                    .text_size(layout.s(30.))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .child(self.page.label()),
                            )
                            .child(self.render_rows(&rows, layout, cx)),
                    ),
            )
            .child(
                div()
                    .h(layout.s(48.).max(layout.s(36.)))
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(layout.s(24.))
                    .px(layout.s(24.))
                    .overflow_hidden()
                    .text_size(layout.s(14.))
                    .text_color(rgb(theme().muted))
                    .child(hint([Glyph::DpadY], "Navigate", layout))
                    .child(hint([Glyph::A], "Select", layout))
                    .when(!layout.narrow(), |this| {
                        this.child(hint([Glyph::DpadX], "Adjust", layout))
                    })
                    .child(hint([Glyph::B], "Close", layout))
                    .when(layout.design_width() >= 900., |this| {
                        this.child(hint([Glyph::Lb, Glyph::Rb], "Page", layout))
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

pub fn run(state: UiState) {
    gpui_platform::application().run(move |cx| {
        cx.set_quit_mode(QuitMode::Explicit);
        let bounds = cx
            .primary_display()
            .map(|display| display.bounds())
            .unwrap_or_else(|| Bounds::centered(None, size(px(1920.), px(1080.)), cx));
        cx.open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Fullscreen(bounds)),
                // Title doubles as the single-instance focus target.
                titlebar: Some(gpui::TitlebarOptions {
                    title: Some("ally-ally".into()),
                    appears_transparent: true,
                    traffic_light_position: None,
                }),
                focus: true,
                show: true,
                ..Default::default()
            },
            move |window, cx| cx.new(|cx| AllyApp::new(state, window, cx)),
        )
        .detach_and_log_err(cx);
        cx.activate(true);
    });
}
