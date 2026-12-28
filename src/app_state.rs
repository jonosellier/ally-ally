//! Shared daemon state plus the "apply settings to hardware" logic used at
//! startup, on resume/power change, and after edits (UI or widget).

use crate::hw::Hardware;
use crate::ipc::ApplyKind;
use crate::model::{ControllerMode, RefreshMode, Resolution, Settings};
use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

/// Everything the daemon owns and IPC handlers operate on. The UI client
/// never sees this; it talks to the daemon over the pipe.
#[derive(Clone)]
pub struct DaemonShared {
    pub settings: Arc<Mutex<Settings>>,
    pub hw: Arc<Mutex<dyn Hardware>>,
    /// Warnings queued for the UI (startup apply, OEM action messages,
    /// resume/power re-apply). Drained by `get_full_state`.
    pub warnings: Arc<Mutex<VecDeque<String>>>,
    /// `quit_daemon` IPC op signals here; daemon main exits.
    pub quit_tx: flume::Sender<()>,
    pub mock: bool,
}

impl DaemonShared {
    pub fn queue_warning(&self, message: impl Into<String>) {
        let message = message.into();
        crate::log!("warning queued for UI: {message}");
        if let Ok(mut queue) = self.warnings.lock() {
            // Cap so a daemon running for weeks without the UI opening
            // doesn't accumulate unbounded toasts.
            while queue.len() >= 32 {
                queue.pop_front();
            }
            queue.push_back(message);
        }
    }

    pub fn drain_warnings(&self) -> Vec<String> {
        match self.warnings.lock() {
            Ok(mut queue) => queue.drain(..).collect(),
            Err(poisoned) => poisoned.into_inner().drain(..).collect(),
        }
    }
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

/// Seed the display selectors from the mode Windows is currently using.
/// Auto remains a policy choice; an explicit rate follows the active mode.
pub fn initialize_display_selection(
    hw: &Arc<Mutex<dyn Hardware>>,
    settings: &mut Settings,
) -> anyhow::Result<()> {
    let display = hw
        .lock()
        .map_err(|_| anyhow::anyhow!("hardware lock poisoned"))?
        .display_info()?;
    settings.resolution = Resolution::from_size(display.width, display.height);
    if settings.refresh != RefreshMode::Auto {
        settings.refresh = RefreshMode::from_hz(display.refresh_hz);
    }
    Ok(())
}

/// Apply one aspect of `settings` after an edit, mirroring what the UI's
/// per-row apply used to do in-process. Returns warning strings.
pub fn apply_kind(
    hw: &Arc<Mutex<dyn Hardware>>,
    settings: &Settings,
    apply: ApplyKind,
) -> Vec<String> {
    let mut warnings = Vec::new();
    let mut hw = match hw.lock() {
        Ok(h) => h,
        Err(_) => return vec!["hardware lock poisoned".into()],
    };
    let result = match apply {
        ApplyKind::None => Ok(()),
        ApplyKind::Profile => {
            let profile = settings.profile(settings.active_mode);
            hw.apply_profile(settings.active_mode, &profile)
        }
        ApplyKind::Controller => {
            // Effective mode needs the foreground heuristic, which needs
            // the hw lock we already hold — resolve inline.
            let effective = match settings.controller_mode {
                ControllerMode::Auto => {
                    if hw.foreground_is_fullscreen_app() {
                        ControllerMode::Gamepad
                    } else {
                        ControllerMode::Mouse
                    }
                }
                other => other,
            };
            hw.apply_controller(settings, effective)
        }
        ApplyKind::Rgb => hw.set_rgb(&settings.rgb),
        ApplyKind::BatteryLimit => hw.set_battery_limit(settings.battery_limit),
        ApplyKind::Refresh | ApplyKind::Resolution => {
            let on_ac = hw.sensors().map(|s| s.on_ac).unwrap_or(true);
            let requested_hz = settings.refresh.target_hz(on_ac);
            match hw.display_info() {
                Ok(display) => {
                    let target_hz = display.best_refresh_rate(settings.resolution, requested_hz);
                    if apply == ApplyKind::Resolution {
                        let (w, h) = settings.resolution.size();
                        hw.set_resolution(w, h, target_hz)
                    } else {
                        hw.set_refresh_hz(target_hz)
                    }
                }
                Err(e) => Err(e),
            }
        }
    };
    if let Err(e) = result {
        let label = match apply {
            ApplyKind::Profile => "Performance profile",
            ApplyKind::Controller => "Controller",
            ApplyKind::Rgb => "Lighting",
            ApplyKind::BatteryLimit => "Battery limit",
            ApplyKind::Refresh | ApplyKind::Resolution => "Display",
            ApplyKind::None => "Apply",
        };
        warnings.push(format!("{label}: {e:#}"));
    }
    warnings
}

/// Push everything in `settings` to the hardware. Returns human-readable
/// warnings for the parts that failed; one failure doesn't stop the rest
/// (e.g. ATKACPI missing shouldn't block controller bindings).
pub fn apply_all(hw: &Arc<Mutex<dyn Hardware>>, settings: &Settings) -> Vec<String> {
    apply_all_inner(hw, settings, true)
}

/// Apply startup settings without overriding the display mode selected in
/// Windows. Display changes remain available through explicit UI edits.
pub fn apply_all_at_startup(hw: &Arc<Mutex<dyn Hardware>>, settings: &Settings) -> Vec<String> {
    apply_all_inner(hw, settings, false)
}

fn apply_all_inner(
    hw: &Arc<Mutex<dyn Hardware>>,
    settings: &Settings,
    apply_display: bool,
) -> Vec<String> {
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
    if apply_display {
        // Reapply the configured mode after resume or a power change, but
        // avoid mode-set flicker when it already matches.
        match hw.display_info() {
            Ok(info) => {
                let on_ac = hw.sensors().map(|s| s.on_ac).unwrap_or(true);
                let requested_hz = settings.refresh.target_hz(on_ac);
                let target_hz = info.best_refresh_rate(settings.resolution, requested_hz);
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
    }
    warnings
}

/// Persist settings; returns a warning string on failure.
pub fn save_settings(settings: &Settings) -> Option<String> {
    crate::config::save(settings)
        .err()
        .map(|e| format!("Saving config: {e:#}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hw::mock::MockHardware;
    use crate::model::{RefreshMode, Resolution};

    fn mock_hardware() -> Arc<Mutex<dyn Hardware>> {
        Arc::new(Mutex::new(MockHardware::new()))
    }

    #[test]
    fn startup_does_not_override_display_settings() {
        let hw = mock_hardware();
        let original = hw.lock().unwrap().display_info().unwrap();
        let mut settings = Settings::default();
        settings.refresh = RefreshMode::Hz60;
        settings.resolution = Resolution::P900;

        apply_all_at_startup(&hw, &settings);

        assert_eq!(hw.lock().unwrap().display_info().unwrap(), original);
    }

    #[test]
    fn reapply_still_applies_display_settings() {
        let hw = mock_hardware();
        let mut settings = Settings::default();
        settings.refresh = RefreshMode::Hz60;
        settings.resolution = Resolution::P900;

        apply_all(&hw, &settings);

        let display = hw.lock().unwrap().display_info().unwrap();
        assert_eq!(
            (display.width, display.height, display.refresh_hz),
            (1600, 900, 60)
        );
    }

    #[test]
    fn display_selection_starts_at_live_mode_and_preserves_auto() {
        let hw = mock_hardware();
        let mut settings = Settings::default();
        settings.resolution = Resolution::P900;

        initialize_display_selection(&hw, &mut settings).unwrap();

        assert_eq!(settings.resolution, Resolution::Native1080p);
        assert_eq!(settings.refresh, RefreshMode::Auto);
    }

    #[test]
    fn explicit_refresh_selection_tracks_live_mode_at_startup() {
        let hw = mock_hardware();
        let mut settings = Settings::default();
        settings.resolution = Resolution::P900;
        settings.refresh = RefreshMode::Hz60;

        initialize_display_selection(&hw, &mut settings).unwrap();

        assert_eq!(settings.resolution, Resolution::Native1080p);
        assert_eq!(settings.refresh, RefreshMode::Hz120);
    }
}
