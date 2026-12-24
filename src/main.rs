//! ally-ally: a fullscreen, controller-first G-Helper-style control app
//! for the ASUS ROG Ally / ROG Ally X.
//!
//! One process does both jobs:
//! - resident background daemon (OEM button bindings, re-applying TDP /
//!   controller config after sleep and power changes), and
//! - fullscreen GPUI settings UI, opened on launch or via the Armoury
//!   Crate / Command Center button, hidden (not exited) with B.
//!
//! Flags:
//!   --background   start hidden (autostart)
//!   --mock         simulated hardware (dev on any machine)
//!   --check-updates  print the ASUS update catalogue assessment and exit

mod actions;
mod app_state;
// Protocol constants/builders are consumed by the Windows backend; on
// other platforms only the tests and mock use them.
#[cfg_attr(not(windows), allow(dead_code))]
mod asus;
mod config;
mod hw;
#[cfg_attr(not(windows), allow(dead_code))]
mod input;
#[cfg_attr(not(windows), allow(dead_code))]
mod ipc;
#[cfg_attr(not(windows), allow(dead_code))]
mod model;
mod ui;
mod updates;

use app_state::AppState;
use std::sync::{Arc, Mutex};

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let mock = args.iter().any(|a| a == "--mock") || !cfg!(windows);
    let background = args.iter().any(|a| a == "--background");

    let (mut settings, config_warning) = config::load();
    let hw = hw::create_hardware(mock);
    let info = hw.lock().unwrap().system_info();

    // First run (no config file yet): seed stock profiles for this model.
    if !config::config_path().exists() {
        settings = model::Settings::for_model(&info.model);
    }
    let settings = Arc::new(Mutex::new(settings));

    if args.iter().any(|a| a == "--check-updates") {
        check_updates_cli(&hw, &info);
        return;
    }

    let mut startup_warnings = Vec::new();
    if let Some(w) = config_warning {
        startup_warnings.push(w);
    }
    if !mock && matches!(info.model, model::AllyModel::Unknown(_)) {
        startup_warnings.push(format!(
            "This doesn't look like a ROG Ally (model: {}); hardware controls may fail. Use --mock to explore the UI.",
            info.model_string
        ));
    }

    // Apply persisted state before the UI opens, so --background autostart
    // restores TDP/bindings/battery limit without user interaction.
    {
        let s = settings.lock().unwrap().clone();
        if s.stop_asus_services {
            if let Ok(mut h) = hw.lock() {
                if let Err(e) = h.set_asus_services_stopped(true) {
                    startup_warnings.push(format!("Stopping ASUS services: {e:#}"));
                }
            }
        }
        startup_warnings.extend(app_state::apply_all(&hw, &s));
    }

    let (nav_tx, nav_rx) = flume::unbounded();
    input::spawn_gamepad_poller(nav_tx);
    let (oem_tx, oem_rx) = flume::unbounded();
    if let Ok(mut h) = hw.lock() {
        if let Err(e) = h.spawn_oem_listener(oem_tx) {
            startup_warnings.push(format!("OEM button listener: {e:#}"));
        }
    }

    // Game Bar widget IPC: quick settings talk to the daemon over a named
    // pipe; "open_app" requests surface to the UI via open_rx.
    let (open_tx, open_rx) = flume::unbounded();
    ipc::spawn_ipc_server(settings.clone(), hw.clone(), open_tx);

    let start_hidden = background || settings.lock().unwrap().start_in_background;
    ui::run(AppState {
        settings,
        hw,
        nav_rx,
        oem_rx,
        open_rx,
        start_hidden,
        mock,
        startup_warnings,
    });
}

fn check_updates_cli(hw: &Arc<Mutex<dyn hw::Hardware>>, info: &model::SystemInfo) {
    println!("{} — BIOS {}", info.model.label(), info.bios_version);
    match updates::fetch_updates(info.model.asus_model_code()) {
        Ok(catalogue) => {
            let (installed, mcu) = {
                let mut h = hw.lock().unwrap();
                (h.installed_drivers().unwrap_or_default(), h.mcu_version())
            };
            for assessed in
                updates::assess(catalogue, &info.bios_version, mcu.as_deref(), &installed)
            {
                let status = match assessed.status {
                    updates::UpdateStatus::Newer => "UPDATE",
                    updates::UpdateStatus::UpToDate => "ok    ",
                    updates::UpdateStatus::Unknown => "?     ",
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
