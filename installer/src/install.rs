//! Install / uninstall engine. Runs on a background thread and reports
//! progress to the UI over a channel; the UI never blocks on IO.
//!
//! ally-ally ships as two executables in one zip: `ally-ally.exe` (the
//! fullscreen UI client; the Start Menu shortcut and launch-after-install
//! point at it, and it spawns the daemon itself if needed) and
//! `ally-ally-daemon.exe` (the resident background daemon with no window;
//! the autostart Run key points at it). Install/uninstall therefore stop
//! *both* processes when they are running from the install dir.
//!
//! Windows does the real thing. Off Windows it is a mock: steps are
//! simulated with delays and nothing is downloaded — unless
//! `--offline-dir` is given, in which case the real fetch/verify/extract
//! path runs against the local files into the mock install dir, so the
//! checksum and zip handling can be exercised in development and CI.

use crate::release::{self, Source};
use crate::state::WidgetOutcome;
use anyhow::{Context, Result, bail};
use std::io::Cursor;
use std::path::{Path, PathBuf};
use std::time::Duration;

#[derive(Debug, Clone)]
pub enum ProgressEvent {
    StepStarted(String),
    /// Overall 0.0..=1.0.
    Progress(f32),
    Finished {
        widget: WidgetOutcome,
    },
    Failed(String),
    UninstallFinished,
}

#[derive(Debug, Clone)]
pub struct InstallOptions {
    pub install_widget: bool,
    pub claim_oem_widget: bool,
    pub start_with_windows: bool,
    pub source: Source,
}

/// The fullscreen UI client. Start Menu shortcut + launch-after-install
/// target this; it ensures/spawns the daemon itself on launch.
pub const UI_EXE: &str = "ally-ally.exe";
/// The resident background daemon (no window). The autostart Run key
/// targets this; quitting it lives on the UI's System page.
pub const DAEMON_EXE: &str = "ally-ally-daemon.exe";

pub fn ui_exe_path(install_dir: &Path) -> PathBuf {
    install_dir.join(UI_EXE)
}

pub fn daemon_exe_path(install_dir: &Path) -> PathBuf {
    install_dir.join(DAEMON_EXE)
}

/// Both exes must be present at the install-dir root after extraction;
/// a zip missing either half is a broken release, not a partial install.
fn ensure_app_exes(install_dir: &Path) -> Result<()> {
    for exe in [UI_EXE, DAEMON_EXE] {
        if !install_dir.join(exe).exists() {
            bail!("{} did not contain {exe} at its root", release::APP_ZIP);
        }
    }
    Ok(())
}

/// Autostart command line for the Run key: the daemon, never the UI.
/// `--background` is accepted by the daemon as a no-op (it has no window
/// to hide); it is kept so the entry reads as a background start.
fn autostart_command(daemon_exe: &Path) -> String {
    format!("\"{}\" --background", daemon_exe.display())
}

/// PowerShell that force-stops the UI and daemon processes, but only
/// when they are running from our install dir; copies elsewhere are the
/// user's business. Pure string building so it is unit-testable off
/// Windows.
#[cfg_attr(not(windows), allow(dead_code))]
fn stop_processes_script(install_dir: &Path) -> String {
    let paths = [ui_exe_path(install_dir), daemon_exe_path(install_dir)]
        .iter()
        .map(|p| format!("'{}'", p.display().to_string().replace('\'', "''")))
        .collect::<Vec<_>>()
        .join(", ");
    // NOTE: Get-Process with no match sets PowerShell's exit code to 1
    // even with -ErrorAction SilentlyContinue, so the script must end
    // with an explicit exit code based on whether anything is *still*
    // running after the stop attempt — never on Get-Process itself.
    format!(
        "$paths = @({paths}); \
         $p = Get-Process -Name ally-ally, ally-ally-daemon -ErrorAction SilentlyContinue | \
         Where-Object {{ $paths -contains $_.Path }}; \
         if ($p) {{ $p | Stop-Process -Force -ErrorAction SilentlyContinue; \
         Start-Sleep -Milliseconds 500 }}; \
         $still = Get-Process -Name ally-ally, ally-ally-daemon -ErrorAction SilentlyContinue | \
         Where-Object {{ $paths -contains $_.Path }}; \
         if ($still) {{ exit 1 }}; exit 0"
    )
}

pub fn spawn_install(options: InstallOptions, tx: flume::Sender<ProgressEvent>) {
    std::thread::Builder::new()
        .name("ally-ally-installer-engine".into())
        .spawn(move || {
            let result = run_install(&options, &tx);
            match result {
                Ok(widget) => {
                    let _ = tx.send(ProgressEvent::Finished { widget });
                }
                Err(e) => {
                    crate::log!("install failed: {e:#}");
                    let _ = tx.send(ProgressEvent::Failed(format!("{e:#}")));
                }
            }
        })
        .expect("spawning install engine thread");
}

pub fn spawn_uninstall(tx: flume::Sender<ProgressEvent>) {
    std::thread::Builder::new()
        .name("ally-ally-uninstaller-engine".into())
        .spawn(move || {
            if let Err(e) = run_uninstall() {
                // Uninstall is best-effort per step; surface the failure
                // in the log and still show the done page, which notes
                // what is left behind.
                crate::log!("uninstall problem: {e:#}");
            }
            let _ = tx.send(ProgressEvent::UninstallFinished);
        })
        .expect("spawning uninstall engine thread");
}

fn step(tx: &flume::Sender<ProgressEvent>, label: &str, progress: f32) {
    crate::log!("step: {label}");
    let _ = tx.send(ProgressEvent::StepStarted(label.to_string()));
    let _ = tx.send(ProgressEvent::Progress(progress));
}

fn run_install(
    options: &InstallOptions,
    tx: &flume::Sender<ProgressEvent>,
) -> Result<WidgetOutcome> {
    crate::log!(
        "installing ally-ally {} from {} (widget={}, autostart={})",
        release::VERSION,
        options.source.describe(),
        options.install_widget,
        options.start_with_windows
    );

    #[cfg(not(windows))]
    {
        if matches!(options.source, Source::Url(_)) {
            return mock_install(options, tx);
        }
        // Offline dir off Windows: real verify/extract into the mock
        // install dir, widget step simulated (no MSIX off Windows).
    }

    // -- Checksums first: nothing is extracted unverified. ----------------
    step(tx, "Fetching checksums…", 0.02);
    let sums_bytes = options
        .source
        .fetch(release::SUMS_FILE, |_| {})
        .context("fetching SHA256SUMS.txt")?;
    let sums = release::parse_sha256sums(&String::from_utf8_lossy(&sums_bytes))?;

    // -- App zip -----------------------------------------------------------
    step(tx, "Downloading ally-ally…", 0.05);
    let app_zip = options.source.fetch(release::APP_ZIP, |f| {
        let _ = tx.send(ProgressEvent::Progress(0.05 + 0.35 * f));
    })?;
    release::verify_checksum(release::APP_ZIP, &app_zip, &sums)?;

    let install_dir = release::install_dir();
    // Both halves must be stopped before overwriting: a running daemon
    // locks ally-ally-daemon.exe just as a running UI locks ally-ally.exe.
    step(tx, "Stopping ally-ally and its daemon…", 0.42);
    stop_running_apps(&install_dir)?;

    step(
        tx,
        &format!("Installing to {}…", install_dir.display()),
        0.45,
    );
    extract_zip(&app_zip, &install_dir).context("extracting ally-ally")?;
    ensure_app_exes(&install_dir)?;
    let ui_exe = ui_exe_path(&install_dir);
    let daemon_exe = daemon_exe_path(&install_dir);

    // -- Uninstaller copy + shortcut + ARP entry --------------------------
    // The shortcut launches the UI (which spawns the daemon if needed).
    step(tx, "Creating shortcut and uninstall entry…", 0.55);
    copy_self_as_uninstaller(&install_dir)?;
    create_start_menu_shortcut(&ui_exe)?;
    register_uninstall_entry(&install_dir)?;

    // -- Start with Windows -------------------------------------------------
    // Autostart registers the daemon, not the UI: bindings and the Game
    // Bar widget work from sign-in without a window opening.
    step(tx, "Applying startup option…", 0.60);
    set_autostart(options.start_with_windows, &daemon_exe)?;

    // -- Game Bar widget (optional, elevated, non-fatal) -------------------
    let widget = if options.install_widget {
        step(tx, "Downloading Game Bar widget…", 0.65);
        match install_widget(options, &sums, tx) {
            Ok(outcome) => outcome,
            Err(e) => {
                crate::log!("widget install failed (non-fatal): {e:#}");
                WidgetOutcome::Failed
            }
        }
    } else {
        WidgetOutcome::NotRequested
    };

    step(tx, "Finishing up…", 0.98);
    crate::log!("install complete (widget: {widget:?})");
    Ok(widget)
}

fn install_widget(
    options: &InstallOptions,
    sums: &std::collections::HashMap<String, String>,
    tx: &flume::Sender<ProgressEvent>,
) -> Result<WidgetOutcome> {
    let widget_zip = options.source.fetch(release::WIDGET_ZIP, |f| {
        let _ = tx.send(ProgressEvent::Progress(0.65 + 0.15 * f));
    })?;
    release::verify_checksum(release::WIDGET_ZIP, &widget_zip, sums)?;

    let temp = std::env::temp_dir().join(format!("ally-ally-widget-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&temp);
    extract_zip(&widget_zip, &temp).context("extracting Game Bar widget")?;
    let script = temp.join("Install.ps1");
    if !script.exists() {
        bail!(
            "{} did not contain Install.ps1 at its root",
            release::WIDGET_ZIP
        );
    }

    step(
        tx,
        "Installing Game Bar widget (administrator approval needed)…",
        0.85,
    );
    let outcome = run_widget_install_script(&script, options.claim_oem_widget);
    let _ = std::fs::remove_dir_all(&temp);
    outcome
}

/// Extract a zip into `dest`, refusing entries that would escape it.
fn extract_zip(bytes: &[u8], dest: &Path) -> Result<()> {
    std::fs::create_dir_all(dest).with_context(|| format!("creating {}", dest.display()))?;
    let mut archive = zip::ZipArchive::new(Cursor::new(bytes)).context("opening zip")?;
    for i in 0..archive.len() {
        let mut entry = archive.by_index(i).context("reading zip entry")?;
        let Some(relative) = entry.enclosed_name() else {
            bail!(
                "zip entry {:?} would escape the install directory",
                entry.name()
            );
        };
        let target = dest.join(&relative);
        if entry.is_dir() {
            std::fs::create_dir_all(&target)?;
            continue;
        }
        if let Some(parent) = target.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let mut file = std::fs::File::create(&target)
            .with_context(|| format!("writing {}", target.display()))?;
        std::io::copy(&mut entry, &mut file)
            .with_context(|| format!("writing {}", target.display()))?;
    }
    Ok(())
}

fn copy_self_as_uninstaller(install_dir: &Path) -> Result<()> {
    let self_exe = std::env::current_exe().context("locating installer exe")?;
    let dest = install_dir.join("uninstall.exe");
    // Re-running the installer from inside the install dir (or the
    // uninstaller itself) must not try to copy over itself.
    let same = std::fs::canonicalize(&self_exe)
        .ok()
        .zip(std::fs::canonicalize(&dest).ok())
        .is_some_and(|(a, b)| a == b);
    if !same {
        std::fs::copy(&self_exe, &dest)
            .with_context(|| format!("copying uninstaller to {}", dest.display()))?;
    }
    Ok(())
}

/// Launch the installed UI (`ally-ally.exe`), unelevated, detached. The
/// UI ensures/spawns the daemon itself; the installer never launches
/// the daemon directly.
pub fn launch_app() -> Result<()> {
    // release::app_exe_path() is the UI exe in the install dir.
    let exe = release::app_exe_path();
    crate::log!("launching {}", exe.display());
    #[cfg(windows)]
    {
        std::process::Command::new(&exe)
            .current_dir(release::install_dir())
            .spawn()
            .with_context(|| format!("launching {}", exe.display()))?;
    }
    #[cfg(not(windows))]
    {
        crate::log!("mock launch of {} (not on Windows)", exe.display());
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Platform operations. Windows: real. Elsewhere: log-only no-ops so the
// offline-dir flow can run end to end in development.
// ---------------------------------------------------------------------------

#[cfg(windows)]
fn stop_running_apps(install_dir: &Path) -> Result<()> {
    // Stop both the UI and the daemon, but only copies running from our
    // install dir. PowerShell is the pragmatic way to match by path
    // without a process-enumeration dance.
    let script = stop_processes_script(install_dir);
    let output = std::process::Command::new("powershell.exe")
        .args([
            "-NoProfile",
            "-ExecutionPolicy",
            "Bypass",
            "-Command",
            &script,
        ])
        .output()
        .context("checking for a running ally-ally UI or daemon")?;
    if !output.status.success() {
        crate::log!(
            "stop-running-apps script failed ({}): {}",
            output.status,
            String::from_utf8_lossy(&output.stderr).trim()
        );
        bail!(
            "Could not stop the running ally-ally. Quit it (System page → Quit, \
             which stops both the UI and the daemon) and run the installer again."
        );
    }
    Ok(())
}

#[cfg(not(windows))]
fn stop_running_apps(_install_dir: &Path) -> Result<()> {
    Ok(())
}

/// Start Menu shortcut → the UI exe (never the daemon; the UI spawns
/// the daemon itself when opened).
#[cfg(windows)]
fn create_start_menu_shortcut(ui_exe: &Path) -> Result<()> {
    use windows::Win32::System::Com::{
        CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx,
        CoUninitialize, IPersistFile,
    };
    use windows::Win32::UI::Shell::{IShellLinkW, ShellLink};
    use windows::core::{Interface, PCWSTR};

    let appdata = std::env::var("APPDATA").context("APPDATA not set")?;
    let programs = PathBuf::from(appdata)
        .join("Microsoft")
        .join("Windows")
        .join("Start Menu")
        .join("Programs");
    std::fs::create_dir_all(&programs)?;
    let link_path = programs.join("ally-ally.lnk");

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    // SAFETY: COM apartment init on this thread, balanced by
    // CoUninitialize; all strings are NUL-terminated wide buffers that
    // outlive the calls.
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let result = (|| -> Result<()> {
            let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER)
                .context("creating ShellLink")?;
            let exe_w = wide(&ui_exe.display().to_string());
            link.SetPath(PCWSTR(exe_w.as_ptr()))
                .context("setting shortcut target")?;
            if let Some(dir) = ui_exe.parent() {
                let dir_w = wide(&dir.display().to_string());
                let _ = link.SetWorkingDirectory(PCWSTR(dir_w.as_ptr()));
            }
            // Shortcut icon = the UI exe's embedded icon.
            let _ = link.SetIconLocation(PCWSTR(exe_w.as_ptr()), 0);
            let desc_w = wide("ally-ally — ROG Ally control app");
            let _ = link.SetDescription(PCWSTR(desc_w.as_ptr()));
            let persist: IPersistFile = link.cast().context("IPersistFile")?;
            let link_w = wide(&link_path.display().to_string());
            persist
                .Save(PCWSTR(link_w.as_ptr()), true)
                .context("saving shortcut")?;
            Ok(())
        })();
        CoUninitialize();
        result?;
    }
    crate::log!("shortcut created: {}", link_path.display());
    Ok(())
}

#[cfg(not(windows))]
fn create_start_menu_shortcut(ui_exe: &Path) -> Result<()> {
    crate::log!("mock shortcut for {}", ui_exe.display());
    Ok(())
}

#[cfg(windows)]
mod registry {
    use anyhow::{Context, Result};
    use windows::Win32::Foundation::ERROR_SUCCESS;
    use windows::Win32::System::Registry::{
        HKEY, HKEY_CURRENT_USER, KEY_WRITE, REG_DWORD, REG_SZ, RegCloseKey, RegCreateKeyExW,
        RegDeleteKeyW, RegDeleteValueW, RegSetValueExW,
    };
    use windows::core::PCWSTR;

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    pub fn set_string(key_path: &str, name: &str, value: &str) -> Result<()> {
        // SAFETY: NUL-terminated wide strings; handle closed on all paths.
        unsafe {
            let mut key = HKEY::default();
            let key_w = wide(key_path);
            let rc = RegCreateKeyExW(
                HKEY_CURRENT_USER,
                PCWSTR(key_w.as_ptr()),
                None,
                PCWSTR::null(),
                Default::default(),
                KEY_WRITE,
                None,
                &mut key,
                None,
            );
            if rc != ERROR_SUCCESS {
                anyhow::bail!("RegCreateKeyExW({key_path}) failed: {rc:?}");
            }
            let name_w = wide(name);
            let value_w = wide(value);
            let bytes: &[u8] =
                std::slice::from_raw_parts(value_w.as_ptr() as *const u8, value_w.len() * 2);
            let rc = RegSetValueExW(key, PCWSTR(name_w.as_ptr()), None, REG_SZ, Some(bytes));
            let _ = RegCloseKey(key);
            if rc != ERROR_SUCCESS {
                anyhow::bail!("RegSetValueExW({key_path}\\{name}) failed: {rc:?}");
            }
        }
        Ok(())
    }

    pub fn set_dword(key_path: &str, name: &str, value: u32) -> Result<()> {
        // SAFETY: as set_string.
        unsafe {
            let mut key = HKEY::default();
            let key_w = wide(key_path);
            let rc = RegCreateKeyExW(
                HKEY_CURRENT_USER,
                PCWSTR(key_w.as_ptr()),
                None,
                PCWSTR::null(),
                Default::default(),
                KEY_WRITE,
                None,
                &mut key,
                None,
            );
            if rc != ERROR_SUCCESS {
                anyhow::bail!("RegCreateKeyExW({key_path}) failed: {rc:?}");
            }
            let name_w = wide(name);
            let rc = RegSetValueExW(
                key,
                PCWSTR(name_w.as_ptr()),
                None,
                REG_DWORD,
                Some(&value.to_le_bytes()),
            );
            let _ = RegCloseKey(key);
            if rc != ERROR_SUCCESS {
                anyhow::bail!("RegSetValueExW({key_path}\\{name}) failed: {rc:?}");
            }
        }
        Ok(())
    }

    pub fn delete_value(key_path: &str, name: &str) -> Result<()> {
        // SAFETY: NUL-terminated wide strings; missing key/value is fine.
        unsafe {
            let mut key = HKEY::default();
            let key_w = wide(key_path);
            let rc = RegCreateKeyExW(
                HKEY_CURRENT_USER,
                PCWSTR(key_w.as_ptr()),
                None,
                PCWSTR::null(),
                Default::default(),
                KEY_WRITE,
                None,
                &mut key,
                None,
            );
            if rc != ERROR_SUCCESS {
                return Ok(());
            }
            let name_w = wide(name);
            let _ = RegDeleteValueW(key, PCWSTR(name_w.as_ptr()));
            let _ = RegCloseKey(key);
        }
        Ok(())
    }

    pub fn delete_key(key_path: &str) -> Result<()> {
        // SAFETY: NUL-terminated wide string; missing key is fine.
        unsafe {
            let key_w = wide(key_path);
            let _ = RegDeleteKeyW(HKEY_CURRENT_USER, PCWSTR(key_w.as_ptr()));
        }
        Ok(())
    }

    pub fn set_string_ctx(key_path: &str, name: &str, value: &str) -> Result<()> {
        set_string(key_path, name, value)
            .with_context(|| format!("writing registry {key_path}\\{name}"))
    }
}

#[cfg_attr(not(windows), allow(dead_code))]
const UNINSTALL_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Uninstall\ally-ally";
#[cfg_attr(not(windows), allow(dead_code))]
const RUN_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";

#[cfg(windows)]
fn register_uninstall_entry(install_dir: &Path) -> Result<()> {
    let uninstaller = install_dir.join("uninstall.exe");
    registry::set_string_ctx(UNINSTALL_KEY, "DisplayName", "ally-ally")?;
    registry::set_string_ctx(UNINSTALL_KEY, "DisplayVersion", release::VERSION)?;
    registry::set_string_ctx(UNINSTALL_KEY, "Publisher", "Jonathan Sellier")?;
    registry::set_string_ctx(
        UNINSTALL_KEY,
        "InstallLocation",
        &install_dir.display().to_string(),
    )?;
    registry::set_string_ctx(
        UNINSTALL_KEY,
        "UninstallString",
        &format!("\"{}\" --uninstall", uninstaller.display()),
    )?;
    registry::set_string_ctx(
        UNINSTALL_KEY,
        "DisplayIcon",
        &ui_exe_path(install_dir).display().to_string(),
    )?;
    registry::set_dword(UNINSTALL_KEY, "NoModify", 1)?;
    registry::set_dword(UNINSTALL_KEY, "NoRepair", 1)?;
    crate::log!("uninstall entry registered (HKCU\\{UNINSTALL_KEY})");
    Ok(())
}

#[cfg(not(windows))]
fn register_uninstall_entry(install_dir: &Path) -> Result<()> {
    crate::log!("mock uninstall entry for {}", install_dir.display());
    Ok(())
}

/// Autostart Run key → the daemon (`ally-ally-daemon.exe --background`),
/// never the UI. Disabling removes the value, including one left by a
/// prior install.
#[cfg(windows)]
fn set_autostart(enabled: bool, daemon_exe: &Path) -> Result<()> {
    if enabled {
        registry::set_string_ctx(RUN_KEY, "ally-ally", &autostart_command(daemon_exe))?;
        crate::log!("autostart enabled: {}", autostart_command(daemon_exe));
    } else {
        // Remove a value left by a prior install; absent is fine.
        registry::delete_value(RUN_KEY, "ally-ally")?;
        crate::log!("autostart disabled");
    }
    Ok(())
}

#[cfg(not(windows))]
fn set_autostart(enabled: bool, daemon_exe: &Path) -> Result<()> {
    crate::log!(
        "mock autostart = {enabled} ({})",
        autostart_command(daemon_exe)
    );
    Ok(())
}

/// Run the widget's Install.ps1 elevated and wait. UAC decline is
/// `Skipped`, not an error: the base app is already installed.
#[cfg(windows)]
fn run_widget_install_script(script: &Path, claim_oem_widget: bool) -> Result<WidgetOutcome> {
    use windows::Win32::Foundation::{CloseHandle, ERROR_CANCELLED, GetLastError};
    use windows::Win32::System::Threading::{GetExitCodeProcess, INFINITE, WaitForSingleObject};
    use windows::Win32::UI::Shell::{SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW, ShellExecuteExW};
    use windows::Win32::UI::WindowsAndMessaging::SW_HIDE;
    use windows::core::PCWSTR;

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    let verb = wide("runas");
    let file = wide("powershell.exe");
    let params = wide(&format!(
        "-NoProfile -ExecutionPolicy Bypass -File \"{}\" -NoElevate{}",
        script.display(),
        if claim_oem_widget {
            " -ClaimOemWidget"
        } else {
            ""
        }
    ));

    let mut info = SHELLEXECUTEINFOW {
        cbSize: std::mem::size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_NOCLOSEPROCESS,
        lpVerb: PCWSTR(verb.as_ptr()),
        lpFile: PCWSTR(file.as_ptr()),
        lpParameters: PCWSTR(params.as_ptr()),
        nShow: SW_HIDE.0,
        ..Default::default()
    };

    // SAFETY: info and its strings are valid for the call; the process
    // handle (if any) is waited on and closed here.
    unsafe {
        if ShellExecuteExW(&mut info).is_err() {
            let err = GetLastError();
            if err == ERROR_CANCELLED {
                crate::log!("widget install: UAC declined");
                return Ok(WidgetOutcome::Skipped);
            }
            bail!("could not start elevated widget install: {err:?}");
        }
        let process = info.hProcess;
        if process.is_invalid() {
            bail!("elevated widget install returned no process handle");
        }
        WaitForSingleObject(process, INFINITE);
        let mut code = 0u32;
        let _ = GetExitCodeProcess(process, &mut code);
        let _ = CloseHandle(process);
        crate::log!("widget Install.ps1 exit code {code}");
        if code == 0 {
            Ok(WidgetOutcome::Installed)
        } else {
            Ok(WidgetOutcome::Failed)
        }
    }
}

#[cfg(not(windows))]
fn run_widget_install_script(script: &Path, claim_oem_widget: bool) -> Result<WidgetOutcome> {
    crate::log!(
        "mock widget install via {} (claim_oem_widget={claim_oem_widget})",
        script.display()
    );
    std::thread::sleep(Duration::from_millis(400));
    Ok(WidgetOutcome::Installed)
}

// ---------------------------------------------------------------------------
// Uninstall
// ---------------------------------------------------------------------------

fn run_uninstall() -> Result<()> {
    let install_dir = release::install_dir();
    crate::log!("uninstalling ally-ally from {}", install_dir.display());

    // Stop both halves first: a resident daemon would otherwise keep
    // ally-ally-daemon.exe locked (and keep owning the OEM buttons)
    // after its files are deleted.
    stop_running_apps(&install_dir)?;

    // Widget package (unelevated; per-user removal). Cert and any OEM
    // slot claim are left: both need admin, noted on the done page.
    remove_widget_package();

    // Start Menu shortcut (UI), autostart Run value (daemon), ARP entry.
    #[cfg(windows)]
    {
        if let Ok(appdata) = std::env::var("APPDATA") {
            let link = PathBuf::from(appdata)
                .join("Microsoft")
                .join("Windows")
                .join("Start Menu")
                .join("Programs")
                .join("ally-ally.lnk");
            let _ = std::fs::remove_file(&link);
        }
        registry::delete_value(RUN_KEY, "ally-ally")?;
        registry::delete_key(UNINSTALL_KEY)?;
    }

    // Install dir (both ally-ally.exe and ally-ally-daemon.exe, plus
    // anything else extracted there): we are (usually) running from
    // inside it as uninstall.exe, so delete what we can now and schedule
    // the rest via a detached cmd that waits for us to exit.
    remove_install_dir(&install_dir)?;

    crate::log!("uninstall complete; config (%APPDATA%\\ally-ally) and logs left in place");
    Ok(())
}

#[cfg(windows)]
fn remove_widget_package() {
    let script = "Get-AppxPackage -Name AllyAlly.GameBarWidget | Remove-AppxPackage";
    match std::process::Command::new("powershell.exe")
        .args([
            "-NoProfile",
            "-ExecutionPolicy",
            "Bypass",
            "-Command",
            script,
        ])
        .status()
    {
        Ok(status) => crate::log!("widget package removal exit: {status}"),
        Err(e) => crate::log!("widget package removal failed to start: {e}"),
    }
}

#[cfg(not(windows))]
fn remove_widget_package() {
    crate::log!("mock widget package removal");
}

fn remove_install_dir(install_dir: &Path) -> Result<()> {
    if !install_dir.exists() {
        return Ok(());
    }
    // Delete everything (UI exe, daemon exe, …) except a
    // possibly-running uninstall.exe first.
    if let Ok(entries) = std::fs::read_dir(install_dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            if path
                .file_name()
                .is_some_and(|n| n.eq_ignore_ascii_case("uninstall.exe"))
            {
                continue;
            }
            if path.is_dir() {
                let _ = std::fs::remove_dir_all(&path);
            } else {
                let _ = std::fs::remove_file(&path);
            }
        }
    }

    #[cfg(windows)]
    {
        // Detached cmd: wait for this process to exit, then remove the
        // directory (including uninstall.exe itself).
        let command = format!(
            "timeout /t 2 /nobreak >nul & rmdir /s /q \"{}\"",
            install_dir.display()
        );
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        std::process::Command::new("cmd.exe")
            .args(["/C", &command])
            .creation_flags(CREATE_NO_WINDOW)
            .spawn()
            .context("scheduling install-dir removal")?;
    }
    #[cfg(not(windows))]
    {
        let _ = std::fs::remove_dir_all(install_dir);
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Mock install (non-Windows, no offline dir)
// ---------------------------------------------------------------------------

#[cfg(not(windows))]
fn mock_install(
    options: &InstallOptions,
    tx: &flume::Sender<ProgressEvent>,
) -> Result<WidgetOutcome> {
    crate::log!("mock install (not on Windows; no downloads)");
    let steps: &[(&str, f32)] = &[
        ("Fetching checksums…", 0.05),
        ("Downloading ally-ally…", 0.35),
        ("Verifying checksum…", 0.42),
        ("Installing (mock)…", 0.55),
        ("Creating shortcut and uninstall entry…", 0.62),
        ("Applying startup option…", 0.68),
    ];
    for (label, progress) in steps {
        step(tx, label, *progress);
        std::thread::sleep(Duration::from_millis(350));
    }
    let widget = if options.install_widget {
        step(
            tx,
            "Installing Game Bar widget (administrator approval needed)…",
            0.9,
        );
        std::thread::sleep(Duration::from_millis(600));
        WidgetOutcome::Installed
    } else {
        WidgetOutcome::NotRequested
    };
    step(tx, "Finishing up…", 0.98);
    std::thread::sleep(Duration::from_millis(200));
    Ok(widget)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn make_zip(entries: &[(&str, &[u8])]) -> Vec<u8> {
        let mut writer = zip::ZipWriter::new(Cursor::new(Vec::new()));
        for (name, data) in entries {
            writer
                .start_file(*name, zip::write::SimpleFileOptions::default())
                .unwrap();
            writer.write_all(data).unwrap();
        }
        writer.finish().unwrap().into_inner()
    }

    #[test]
    fn extract_zip_writes_files() {
        let dir = std::env::temp_dir().join(format!("ally-installer-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let bytes = make_zip(&[
            ("ally-ally.exe", b"MZ"),
            ("ally-ally-daemon.exe", b"MZ"),
            ("sub/file.txt", b"hi"),
        ]);
        extract_zip(&bytes, &dir).unwrap();
        assert_eq!(std::fs::read(dir.join("ally-ally.exe")).unwrap(), b"MZ");
        assert_eq!(
            std::fs::read(dir.join("ally-ally-daemon.exe")).unwrap(),
            b"MZ"
        );
        assert_eq!(std::fs::read(dir.join("sub/file.txt")).unwrap(), b"hi");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn ensure_app_exes_requires_both_exes() {
        let dir =
            std::env::temp_dir().join(format!("ally-installer-test-exes-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        // Neither, then UI only: both are broken releases.
        assert!(ensure_app_exes(&dir).is_err());
        std::fs::write(dir.join(UI_EXE), b"MZ").unwrap();
        let err = ensure_app_exes(&dir).unwrap_err().to_string();
        assert!(err.contains(DAEMON_EXE), "{err}");
        std::fs::write(dir.join(DAEMON_EXE), b"MZ").unwrap();
        assert!(ensure_app_exes(&dir).is_ok());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Join path components with the platform separator, matching how
    /// `Path::display` renders a PathBuf built from the same components
    /// (so these tests pass on Linux and Windows alike).
    fn joined(parts: &[&str]) -> String {
        parts.join(&std::path::MAIN_SEPARATOR.to_string())
    }

    #[test]
    fn autostart_targets_daemon_not_ui() {
        let dir: PathBuf = ["Users", "ally", "Programs", "ally-ally"].iter().collect();
        let expected = format!(
            "\"{}\" --background",
            joined(&["Users", "ally", "Programs", "ally-ally", DAEMON_EXE])
        );
        assert_eq!(autostart_command(&daemon_exe_path(&dir)), expected);
        // Shortcut/launch target stays the UI exe.
        assert_eq!(ui_exe_path(&dir).file_name().unwrap(), UI_EXE);
        assert_eq!(daemon_exe_path(&dir).file_name().unwrap(), DAEMON_EXE);
    }

    #[test]
    fn stop_script_covers_both_processes_from_install_dir() {
        // Apostrophe in the path must be PowerShell-escaped (doubled).
        let dir: PathBuf = ["Users", "o'brien", "Programs", "ally-ally"]
            .iter()
            .collect();
        let script = stop_processes_script(&dir);
        assert!(
            script.contains("Get-Process -Name ally-ally, ally-ally-daemon"),
            "{script}"
        );
        for exe in [UI_EXE, DAEMON_EXE] {
            let path = joined(&["Users", "o''brien", "Programs", "ally-ally", exe]);
            assert!(script.contains(&format!("'{path}'")), "{script}");
        }
        assert!(script.contains("$paths -contains $_.Path"), "{script}");
        assert!(script.contains("Stop-Process -Force"), "{script}");
        // No-match Get-Process must not fail the install: explicit
        // exit 0 when nothing is still running.
        assert!(script.trim_end().ends_with("exit 0"), "{script}");
    }

    #[test]
    fn extract_zip_rejects_traversal() {
        let dir = std::env::temp_dir().join(format!("ally-installer-test2-{}", std::process::id()));
        let bytes = make_zip(&[("../evil.exe", b"MZ")]);
        assert!(extract_zip(&bytes, &dir).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
