//! ally-ally-daemon: resident background daemon (OEM buttons, TDP /
//! controller re-apply after sleep and power changes, Game Bar + UI IPC).
//! No window; GUI subsystem so autostart opens no console.
//!
//! Logs: %LOCALAPPDATA%\ally-ally\logs\ally-ally-daemon-YYYY-MM-DD.log
//!
//! Flags:
//!   --background     accepted as a no-op (daemon is always background;
//!                    kept for existing autostart entries)
//!   --mock           simulated hardware (dev on any machine)
//!   --check-updates  print the ASUS update catalogue assessment and exit
#![cfg_attr(windows, windows_subsystem = "windows")]

fn main() {
    ally_ally::daemon::run();
}
