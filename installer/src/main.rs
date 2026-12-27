#![cfg_attr(windows, windows_subsystem = "windows")]

//! ally-ally installer: a bare bootstrapper exe with controller support.
//!
//! Downloads the pinned release zips from GitHub Releases, verifies their
//! SHA-256 checksums, installs the app per-user to
//! `%LOCALAPPDATA%\Programs\ally-ally`, optionally installs the Xbox Game
//! Bar widget (elevated, for certificate trust), and opens the app.
//!
//! The same exe is the uninstaller: the installer copies itself into the
//! install dir as `uninstall.exe`, and `--uninstall` runs the removal
//! flow. See installer/README.md for the release layout it expects.
//!
//! Flags:
//!   --uninstall          run the uninstall flow
//!   --offline-dir <path> read release assets from a local directory
//!                        instead of downloading (testing)
//! Env:
//!   ALLY_ALLY_RELEASE_BASE_URL  override the download base URL (testing)

mod input;
mod install;
mod log;
mod release;
mod state;
mod ui;

use std::path::PathBuf;

fn main() {
    log::init();

    let args: Vec<String> = std::env::args().skip(1).collect();
    let uninstall = args.iter().any(|a| a == "--uninstall");
    let offline_dir = args
        .iter()
        .position(|a| a == "--offline-dir")
        .and_then(|i| args.get(i + 1))
        .map(PathBuf::from);

    if args.iter().any(|a| a == "--help" || a == "-h") {
        println!(
            "ally-ally-installer {}\n\n\
             Usage: ally-ally-installer [--uninstall] [--offline-dir <path>]\n\n\
             Installs ally-ally {} per-user to %LOCALAPPDATA%\\Programs\\ally-ally.\n\
             Downloads are verified against SHA256SUMS.txt from the GitHub release.\n\
             ALLY_ALLY_RELEASE_BASE_URL overrides the download base URL.",
            env!("CARGO_PKG_VERSION"),
            release::VERSION
        );
        return;
    }

    let delete_after = args.iter().any(|a| a == "--delete-after");
    crate::log!("mode: {}", if uninstall { "uninstall" } else { "install" });
    ui::run(uninstall, offline_dir);
    if delete_after {
        delete_self_after_exit();
    }
}

/// Self-update downloads the installer to a temp dir and passes
/// --delete-after: once the installer window closes, remove our own
/// exe (and its temp dir) via a detached helper that waits for this
/// process to exit.
fn delete_self_after_exit() {
    let Ok(exe) = std::env::current_exe() else {
        return;
    };
    crate::log!("delete-after: scheduling removal of {}", exe.display());
    let script = format!(
        "Start-Sleep -Seconds 2; Remove-Item -LiteralPath '{}' -Force -ErrorAction SilentlyContinue; \
         Remove-Item -LiteralPath '{}' -Force -ErrorAction SilentlyContinue",
        exe.display(),
        exe.parent().map(|p| p.display().to_string()).unwrap_or_default()
    );
    let mut cmd = std::process::Command::new("powershell.exe");
    cmd.args(["-NoProfile", "-WindowStyle", "Hidden", "-Command", &script]);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    let _ = cmd.spawn();
}
