//! The resident daemon runtime: owns settings + hardware, OEM buttons,
//! sensor/power/resume loops, and the IPC server. No window — closing
//! the UI (or FSE closing it) never stops this process. Quit is only via
//! the `quit_daemon` IPC op (UI System page).

use crate::actions::{self, ActionOutcome};
use crate::app_state::{self, DaemonShared};
use crate::asus::OemEvent;
use crate::hw::Hardware;
use crate::model::{ControllerMode, OemAction, OemButton, SystemInfo};
use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// Spawn (or focus, via the UI's own single-instance guard) the sibling
/// UI exe. Used by the `open_app` IPC op and OEM actions bound to
/// "Open ally-ally".
pub fn spawn_ui(mock: bool) -> anyhow::Result<()> {
    let ui = crate::client::sibling_exe("ally-ally")?;
    let mut command = std::process::Command::new(&ui);
    if mock {
        command.arg("--mock");
    }
    command
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    let child = command
        .spawn()
        .map_err(|e| anyhow::anyhow!("spawning UI {}: {e}", ui.display()))?;
    crate::log!("spawned UI pid {} from {}", child.id(), ui.display());
    Ok(())
}

pub fn run() {
    #[cfg(windows)]
    if std::env::args().any(|a| a == "--check-updates" || a == "--help") {
        use windows::Win32::System::Console::{ATTACH_PARENT_PROCESS, AttachConsole};
        // SAFETY: no preconditions; fails harmlessly if no parent console.
        unsafe {
            let _ = AttachConsole(ATTACH_PARENT_PROCESS);
        }
    }
    crate::log::init_named("ally-ally-daemon");
    let args: Vec<String> = std::env::args().collect();
    let mock = args.iter().any(|a| a == "--mock") || !cfg!(windows);
    // --background is accepted as a no-op: the daemon is always
    // background. Kept so existing autostart entries keep working.
    let background = args.iter().any(|a| a == "--background");
    crate::log!("mock={mock} background={background} (background is a no-op)");

    // One daemon only: a second launch asks the running daemon to open
    // the UI and exits.
    if !args.iter().any(|a| a == "--check-updates")
        && !crate::single_instance::claim_daemon_or_signal_existing()
    {
        return;
    }

    let (mut settings, config_warning) = crate::config::load();
    crate::log!(
        "config loaded from {}",
        crate::config::config_path().display()
    );
    let hw = crate::hw::create_hardware(mock);
    crate::log!("hardware backend created");
    let info = hw.lock().unwrap().system_info();
    crate::log!(
        "system: {} ({}) BIOS {}",
        info.model.label(),
        info.model_string,
        info.bios_version
    );

    // First run (no config file yet): seed stock profiles for this model.
    if !crate::config::config_path().exists() {
        settings = crate::model::Settings::for_model(&info.model);
    }
    if let Err(e) = app_state::initialize_display_selection(&hw, &mut settings) {
        crate::log!("reading current display selection: {e:#}");
    }
    let settings = Arc::new(Mutex::new(settings));

    if args.iter().any(|a| a == "--check-updates") {
        check_updates_cli(&hw, &info);
        return;
    }

    let (quit_tx, quit_rx) = flume::unbounded::<()>();
    let shared = DaemonShared {
        settings,
        hw,
        warnings: Arc::new(Mutex::new(VecDeque::new())),
        quit_tx,
        mock,
    };

    if let Some(w) = config_warning {
        shared.queue_warning(w);
    }
    if !mock && matches!(info.model, crate::model::AllyModel::Unknown(_)) {
        shared.queue_warning(format!(
            "This doesn't look like a ROG Ally (model: {}); hardware controls may fail. Use --mock to explore the UI.",
            info.model_string
        ));
    }

    // Apply persisted state on a background thread: hardware transports
    // (ATKACPI, HID, SCM) can stall for seconds; IPC must answer
    // regardless. Warnings queue for the UI + log.
    {
        let shared = shared.clone();
        std::thread::Builder::new()
            .name("ally-ally-startup-apply".into())
            .spawn(move || {
                let s = shared.settings.lock().unwrap().clone();
                let mut warnings = Vec::new();
                if s.stop_asus_services {
                    crate::log!("stopping ASUS services");
                    if let Ok(mut h) = shared.hw.lock() {
                        if let Err(e) = h.set_asus_services_stopped(true) {
                            warnings.push(format!("Stopping ASUS services: {e:#}"));
                        }
                    }
                }
                crate::log!("applying persisted settings");
                warnings.extend(app_state::apply_all_at_startup(&shared.hw, &s));
                crate::log!("settings applied ({} warnings)", warnings.len());
                for w in warnings {
                    crate::log!("startup warning: {w}");
                    shared.queue_warning(w);
                }
            })
            .expect("spawning startup apply thread");
    }

    crate::log!("starting OEM listener");
    let (oem_tx, oem_rx) = flume::unbounded();
    if let Ok(mut h) = shared.hw.lock() {
        if let Err(e) = h.spawn_oem_listener(oem_tx) {
            shared.queue_warning(format!("OEM button listener: {e:#}"));
        }
    }
    spawn_oem_loop(shared.clone(), oem_rx);
    spawn_sensor_loop(shared.clone());

    crate::log!("starting IPC server");
    crate::ipc::spawn_ipc_server(shared);

    crate::log!("daemon running; waiting for quit_daemon");
    let _ = quit_rx.recv();
    // Let the quit response flush to the client before exiting.
    std::thread::sleep(Duration::from_millis(250));
    crate::log!("daemon exiting");
}

fn spawn_oem_loop(shared: DaemonShared, oem_rx: flume::Receiver<OemEvent>) {
    std::thread::Builder::new()
        .name("ally-ally-oem-actions".into())
        .spawn(move || {
            while let Ok(event) = oem_rx.recv() {
                handle_oem(&shared, event);
            }
        })
        .expect("spawning OEM action thread");
}

fn handle_oem(shared: &DaemonShared, event: OemEvent) {
    let button = match event {
        OemEvent::Pressed(button) => button,
        OemEvent::ArmouryHeld => {
            // Long-press of the ROG button: only acts if the user has
            // explicitly bound that button to OpenApp (nothing is bound
            // by default).
            let action = shared
                .settings
                .lock()
                .unwrap()
                .oem_action(OemButton::ArmouryCrate);
            if action == OemAction::OpenApp {
                crate::log!("OEM Armoury held -> open UI (user-bound)");
                if let Err(e) = spawn_ui(shared.mock) {
                    shared.queue_warning(format!("Opening ally-ally: {e:#}"));
                }
            }
            return;
        }
        OemEvent::Released | OemEvent::Other(_) => return,
    };
    let action = shared.settings.lock().unwrap().oem_action(button);
    if action != OemAction::None {
        crate::log!("OEM {button:?} -> {}", action.label());
    }
    match actions::execute_oem_action(&action, &shared.settings, &shared.hw) {
        ActionOutcome::None => {}
        ActionOutcome::OpenApp => {
            if let Err(e) = spawn_ui(shared.mock) {
                shared.queue_warning(format!("Opening ally-ally: {e:#}"));
            }
        }
        // Queued for the UI as a toast; never pops the UI over a game.
        ActionOutcome::Message(message) => shared.queue_warning(message),
    }
}

/// 1 s loop: resume-gap re-apply, AC-change auto-switch + re-apply,
/// controller Auto re-evaluation. Formerly the UI's tick().
fn spawn_sensor_loop(shared: DaemonShared) {
    std::thread::Builder::new()
        .name("ally-ally-sensors".into())
        .spawn(move || {
            let mut last_tick = Instant::now();
            let mut last_ac: Option<bool> = None;
            let mut last_auto_check = Instant::now();
            let mut last_effective_mode: Option<ControllerMode> = None;
            loop {
                std::thread::sleep(Duration::from_secs(1));
                let now = Instant::now();
                let gap = now.duration_since(last_tick);
                last_tick = now;

                // Resume from sleep: firmware forgets TDP/bindings/etc.
                if gap > Duration::from_secs(5) {
                    crate::log!("resume gap {gap:?}; re-applying settings");
                    let warnings = actions::reapply(&shared.settings, &shared.hw);
                    if !warnings.is_empty() {
                        shared.queue_warning(format!("After resume: {}", warnings.join("; ")));
                    }
                    last_ac = None; // re-evaluate power source below
                }

                let sensors = shared.hw.lock().ok().and_then(|mut h| h.sensors().ok());
                if let Some(sensors) = sensors {
                    let ac_changed = last_ac.is_some_and(|prev| prev != sensors.on_ac);
                    if ac_changed {
                        on_power_source_changed(&shared, sensors.on_ac);
                    }
                    last_ac = Some(sensors.on_ac);
                }

                // Controller Auto: flip gamepad/desktop as fullscreen
                // apps come and go. Checked every ~2 s; only writes on
                // an actual flip.
                if now.duration_since(last_auto_check) >= Duration::from_secs(2) {
                    last_auto_check = now;
                    let settings = shared.settings.lock().unwrap().clone();
                    if settings.controller_mode == ControllerMode::Auto {
                        let effective = app_state::effective_controller_mode(&shared.hw, &settings);
                        if last_effective_mode != Some(effective) {
                            last_effective_mode = Some(effective);
                            let result = shared
                                .hw
                                .lock()
                                .map_err(|_| "hardware lock poisoned".to_string())
                                .and_then(|mut h| {
                                    h.apply_controller(&settings, effective)
                                        .map_err(|e| format!("{e:#}"))
                                });
                            if let Err(e) = result {
                                shared.queue_warning(format!("Controller: {e}"));
                            }
                        }
                    }
                }
            }
        })
        .expect("spawning sensor loop thread");
}

fn on_power_source_changed(shared: &DaemonShared, on_ac: bool) {
    crate::log!("power source changed: on_ac={on_ac}");
    let settings = shared.settings.lock().unwrap().clone();
    if settings.auto_switch_power {
        let target = if on_ac {
            settings.mode_on_ac
        } else {
            settings.mode_on_battery
        };
        if target != settings.active_mode {
            let snapshot = {
                let mut guard = shared.settings.lock().unwrap();
                guard.active_mode = target;
                guard.clone()
            };
            if let Some(w) = app_state::save_settings(&snapshot) {
                shared.queue_warning(w);
            }
            let warnings =
                app_state::apply_kind(&shared.hw, &snapshot, crate::ipc::ApplyKind::Profile);
            for w in warnings {
                shared.queue_warning(w);
            }
            shared.queue_warning(format!(
                "{} — performance: {}",
                if on_ac { "Plugged in" } else { "On battery" },
                target.label()
            ));
        }
    }
    // Refresh Auto (120 on AC / 60 on battery) and anything else the
    // firmware resets on a power transition.
    let warnings = app_state::apply_all(&shared.hw, &shared.settings.lock().unwrap().clone());
    if !warnings.is_empty() {
        shared.queue_warning(warnings.join("; "));
    }
}

fn check_updates_cli(hw: &Arc<Mutex<dyn Hardware>>, info: &SystemInfo) {
    println!("{} — BIOS {}", info.model.label(), info.bios_version);
    match crate::updates::fetch_updates(info.model.asus_model_code()) {
        Ok(catalogue) => {
            let (installed, mcu) = {
                let mut h = hw.lock().unwrap();
                (h.installed_drivers().unwrap_or_default(), h.mcu_version())
            };
            for assessed in
                crate::updates::assess(catalogue, &info.bios_version, mcu.as_deref(), &installed)
            {
                let status = match assessed.status {
                    crate::updates::UpdateStatus::Newer => "UPDATE",
                    crate::updates::UpdateStatus::UpToDate => "ok    ",
                    crate::updates::UpdateStatus::Unknown => "?     ",
                };
                println!(
                    "[{status}] {} {} (installed: {}) {}",
                    assessed.update.title,
                    assessed.update.version,
                    assessed.installed_version.as_deref().unwrap_or("unknown"),
                    assessed.update.download_url
                );
            }
        }
        Err(e) => eprintln!("Update check failed: {e:#}"),
    }
}
