//! Executing OEM-button actions. App-internal actions (open UI, cycle mode)
//! are handled here against shared state; OS actions go through
//! `hw::windows::os` on Windows and just log elsewhere.

use crate::app_state::{apply_all, effective_controller_mode, save_settings};
use crate::hw::Hardware;
use crate::model::{ControllerMode, OemAction, Settings};
use std::sync::{Arc, Mutex};

#[derive(Debug, Clone, PartialEq)]
pub enum ActionOutcome {
    None,
    /// Show (or toggle) the fullscreen UI.
    OpenApp,
    /// Something changed that the UI should reflect / toast.
    Message(String),
}

pub fn execute_oem_action(
    action: &OemAction,
    settings: &Arc<Mutex<Settings>>,
    hw: &Arc<Mutex<dyn Hardware>>,
) -> ActionOutcome {
    match action {
        OemAction::None => ActionOutcome::None,
        OemAction::OpenApp => ActionOutcome::OpenApp,
        OemAction::CyclePerfMode => {
            let (mode, warnings) = {
                let mut s = settings.lock().unwrap();
                s.active_mode = s.active_mode.next();
                if s.auto_switch_power {
                    // Keep the per-source memory in sync with the manual pick.
                    let on_ac = hw
                        .lock()
                        .map(|mut h| h.sensors().map(|x| x.on_ac).unwrap_or(true))
                        .unwrap_or(true);
                    if on_ac {
                        s.mode_on_ac = s.active_mode;
                    } else {
                        s.mode_on_battery = s.active_mode;
                    }
                }
                let mode = s.active_mode;
                let profile = s.profile(mode);
                let mut warnings = Vec::new();
                if let Ok(mut h) = hw.lock() {
                    if let Err(e) = h.apply_profile(mode, &profile) {
                        warnings.push(format!("{e:#}"));
                    }
                }
                if let Some(w) = save_settings(&s) {
                    warnings.push(w);
                }
                (mode, warnings)
            };
            let mut msg = format!("Performance: {}", mode.label());
            if !warnings.is_empty() {
                msg.push_str(&format!(" ({})", warnings.join("; ")));
            }
            ActionOutcome::Message(msg)
        }
        OemAction::ToggleControllerMode => {
            let (mode, warnings) = {
                let mut s = settings.lock().unwrap();
                s.controller_mode = match s.controller_mode {
                    ControllerMode::Gamepad => ControllerMode::Mouse,
                    _ => ControllerMode::Gamepad,
                };
                let mode = s.controller_mode;
                let effective = effective_controller_mode(hw, &s);
                let mut warnings = Vec::new();
                if let Ok(mut h) = hw.lock() {
                    if let Err(e) = h.apply_controller(&s, effective) {
                        warnings.push(format!("{e:#}"));
                    }
                }
                if let Some(w) = save_settings(&s) {
                    warnings.push(w);
                }
                (mode, warnings)
            };
            let mut msg = format!("Controller: {}", mode.label());
            if !warnings.is_empty() {
                msg.push_str(&format!(" ({})", warnings.join("; ")));
            }
            ActionOutcome::Message(msg)
        }
        OemAction::CycleFpsLimit => {
            let mut s = settings.lock().unwrap();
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
            let idx = STEPS.iter().position(|&v| v == s.fps_limit).unwrap_or(0);
            s.fps_limit = STEPS[(idx + 1) % STEPS.len()];
            let _ = save_settings(&s);
            // Applying the cap needs AMD ADL, not implemented yet — be honest
            // rather than pretending the setting took effect.
            ActionOutcome::Message(match s.fps_limit {
                Some(fps) => format!("FPS limit {fps} (stored; ADL apply not implemented yet)"),
                None => "FPS limit off".into(),
            })
        }
        OemAction::BrightnessUp => brightness(hw, true),
        OemAction::BrightnessDown => brightness(hw, false),
        // Everything below is an OS-level action.
        other => os_action(other),
    }
}

fn brightness(hw: &Arc<Mutex<dyn Hardware>>, up: bool) -> ActionOutcome {
    match hw.lock().map(|mut h| h.brightness_step(up)) {
        Ok(Ok(())) => ActionOutcome::None,
        Ok(Err(e)) => ActionOutcome::Message(format!("Brightness: {e:#}")),
        Err(_) => ActionOutcome::Message("Brightness: hardware lock poisoned".into()),
    }
}

#[cfg(windows)]
fn os_action(action: &OemAction) -> ActionOutcome {
    use crate::hw::windows::os;
    let result = match action {
        OemAction::Screenshot => os::send_key_chord(&["Win", "Shift", "S"]),
        OemAction::OpenGameBar => os::send_key_chord(&["Win", "G"]),
        OemAction::TaskView => os::send_key_chord(&["Win", "Tab"]),
        OemAction::ShowDesktop => os::send_key_chord(&["Win", "D"]),
        OemAction::OnScreenKeyboard => os::send_key_chord(&["Win", "Ctrl", "O"]),
        OemAction::VolumeUp => os::send_key_chord(&["VolumeUp"]),
        OemAction::VolumeDown => os::send_key_chord(&["VolumeDown"]),
        OemAction::VolumeMute => os::send_key_chord(&["VolumeMute"]),
        OemAction::MicMute => os::mic_mute(),
        OemAction::Lock => os::lock_workstation(),
        OemAction::ScreenOff => os::screen_off(),
        OemAction::CustomCommand(cmd) => os::launch_command(cmd),
        OemAction::KeyChord(keys) => {
            let refs: Vec<&str> = keys.iter().map(|k| k.as_str()).collect();
            os::send_key_chord(&refs)
        }
        _ => Ok(()),
    };
    match result {
        Ok(()) => ActionOutcome::None,
        Err(e) => ActionOutcome::Message(format!("{}: {e:#}", action.label())),
    }
}

#[cfg(not(windows))]
fn os_action(action: &OemAction) -> ActionOutcome {
    eprintln!("[mock] OEM action: {}", action.label());
    ActionOutcome::Message(format!("{} (mock)", action.label()))
}

/// Re-apply everything (resume from sleep, AC plug/unplug, controller
/// reconnect). Firmware forgets TDP/bindings across sleep, so this is the
/// daemon's main job besides OEM buttons.
pub fn reapply(settings: &Arc<Mutex<Settings>>, hw: &Arc<Mutex<dyn Hardware>>) -> Vec<String> {
    let s = settings.lock().unwrap().clone();
    apply_all(hw, &s)
}
