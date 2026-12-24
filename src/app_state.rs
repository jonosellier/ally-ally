//! Shared application state handed to the UI, plus the "apply settings to
//! hardware" logic used at startup, on resume/power change, and after edits.

use crate::asus::OemEvent;
use crate::hw::Hardware;
use crate::input::NavEvent;
use crate::model::{ControllerMode, Settings};
use std::sync::{Arc, Mutex};

pub struct AppState {
    pub settings: Arc<Mutex<Settings>>,
    pub hw: Arc<Mutex<dyn Hardware>>,
    pub nav_rx: flume::Receiver<NavEvent>,
    pub oem_rx: flume::Receiver<OemEvent>,
    /// "Open the full app" requests from the Game Bar widget (IPC).
    pub open_rx: flume::Receiver<()>,
    /// Toast messages from background work (startup apply, etc.).
    pub toast_rx: flume::Receiver<String>,
    pub start_hidden: bool,
    pub mock: bool,
    /// Non-fatal startup warnings to surface in the UI once.
    pub startup_warnings: Vec<String>,
}

/// Resolve the controller mode to actually write to firmware. `Auto` uses
/// the foreground-fullscreen heuristic; `Skip` passes through.
pub fn effective_controller_mode(
    hw: &Arc<Mutex<dyn Hardware>>,
    settings: &Settings,
) -> ControllerMode {
    match settings.controller_mode {
        ControllerMode::Auto => {
            let fullscreen = hw
                .lock()
                .map(|mut h| h.foreground_is_fullscreen_app())
                .unwrap_or(false);
            if fullscreen {
                ControllerMode::Gamepad
            } else {
                ControllerMode::Mouse
            }
        }
        other => other,
    }
}

/// Push everything in `settings` to the hardware. Returns human-readable
/// warnings for the parts that failed; one failure doesn't stop the rest
/// (e.g. ATKACPI missing shouldn't block controller bindings).
pub fn apply_all(hw: &Arc<Mutex<dyn Hardware>>, settings: &Settings) -> Vec<String> {
    let mut warnings = Vec::new();
    let profile = settings.profile(settings.active_mode);
    let effective = effective_controller_mode(hw, settings);
    let mut hw = match hw.lock() {
        Ok(h) => h,
        Err(_) => return vec!["hardware lock poisoned".into()],
    };
    // Each step is timed in the log: on real hardware some transports
    // (ATKACPI, HID) can stall, and the log should say which one.
    macro_rules! step {
        ($name:literal, $call:expr) => {{
            let started = std::time::Instant::now();
            crate::log!("apply_all: {} ...", $name);
            let result = $call;
            crate::log!("apply_all: {} done in {:?}", $name, started.elapsed());
            if let Err(e) = result {
                warnings.push(format!("{}: {e:#}", $name));
            }
        }};
    }
    step!(
        "Performance profile",
        hw.apply_profile(settings.active_mode, &profile)
    );
    step!(
        "Battery limit",
        hw.set_battery_limit(settings.battery_limit)
    );
    step!("Controller", hw.apply_controller(settings, effective));
    step!("RGB", hw.set_rgb(&settings.rgb));
    // Display: only touch it if it differs, to avoid a mode-set flicker on
    // every startup/resume.
    match hw.display_info() {
        Ok(info) => {
            let on_ac = hw.sensors().map(|s| s.on_ac).unwrap_or(true);
            let target_hz = settings
                .refresh
                .target_hz(on_ac)
                .min(info.max_refresh_hz.max(60));
            let (w, h) = settings.resolution.size();
            if info.width != w || info.height != h {
                if let Err(e) = hw.set_resolution(w, h, target_hz) {
                    warnings.push(format!("Resolution: {e:#}"));
                }
            } else if info.refresh_hz != target_hz {
                if let Err(e) = hw.set_refresh_hz(target_hz) {
                    warnings.push(format!("Refresh rate: {e:#}"));
                }
            }
        }
        Err(e) => warnings.push(format!("Display: {e:#}")),
    }
    warnings
}

/// Persist settings; returns a warning string on failure.
pub fn save_settings(settings: &Settings) -> Option<String> {
    crate::config::save(settings)
        .err()
        .map(|e| format!("Saving config: {e:#}"))
}
