//! ally-ally: fullscreen, controller-first GPUI settings client.
//!
//! Talks to ally-ally-daemon over the local IPC pipe, spawning it first
//! if it isn't running. Closing this UI (B, FSE task-view close, Alt+F4)
//! never stops the daemon — OEM bindings and quick settings keep working.
//! System page -> Quit stops the daemon too.
//!
//! Logs: %LOCALAPPDATA%\ally-ally\logs\ally-ally-YYYY-MM-DD.log
//!
//! Flags:
//!   --mock           simulated hardware (spawns daemon with --mock;
//!                    also the default off Windows)
#![cfg_attr(windows, windows_subsystem = "windows")]

fn main() {
    ally_ally::log::init_named("ally-ally");
    let args: Vec<String> = std::env::args().collect();
    let mock = args.iter().any(|a| a == "--mock") || !cfg!(windows);
    ally_ally::log!("UI starting (mock={mock})");

    if !ally_ally::single_instance::claim_ui_or_focus_existing() {
        return;
    }

    // Daemon first: the UI renders from daemon state. If ensure fails we
    // still open the UI, which shows defaults + a toast and keeps
    // retrying on its 1 s poll.
    let mut startup_warnings = Vec::new();
    match ally_ally::client::ensure_daemon(mock) {
        Ok(()) => ally_ally::log!("daemon ready"),
        Err(e) => {
            ally_ally::log!("ensure_daemon failed: {e:#}");
            startup_warnings.push(format!("Daemon not reachable: {e:#}"));
        }
    }
    let initial_state = match ally_ally::client::get_full_state() {
        Ok(state) => {
            ally_ally::log!(
                "initial state fetched (model {}, {} warnings)",
                state.system.model.label(),
                state.warnings.len()
            );
            Some(state)
        }
        Err(e) => {
            ally_ally::log!("initial state fetch failed: {e:#}");
            startup_warnings.push(format!("Could not fetch daemon state: {e:#}"));
            None
        }
    };

    let (nav_tx, nav_rx) = flume::unbounded();
    ally_ally::input::spawn_gamepad_poller(nav_tx);

    ally_ally::ui::run(ally_ally::ui::UiState {
        nav_rx,
        mock,
        initial_state,
        startup_warnings,
    });
    ally_ally::log!("UI exited");
}
