//! Single-instance guards, one per process role.
//!
//! Daemon: a second daemon launch asks the running daemon to open the UI
//! (`open_app` over IPC) and exits, instead of two daemons fighting over
//! HID/IPC. UI: a second UI launch focuses the existing UI window and
//! exits, so `open_app` / OEM "Open ally-ally" never stacks windows.

/// Daemon guard. True = continue as the only daemon.
pub fn claim_daemon_or_signal_existing() -> bool {
    #[cfg(windows)]
    {
        windows_impl::claim_daemon()
    }
    #[cfg(not(windows))]
    {
        // Dev/mock: the Unix socket bind is the de-facto guard; a second
        // daemon would fail to bind and log it.
        true
    }
}

/// UI guard. True = continue as the only UI; false = an existing UI was
/// focused (or at least signalled) and this process should exit.
pub fn claim_ui_or_focus_existing() -> bool {
    #[cfg(windows)]
    {
        windows_impl::claim_ui()
    }
    #[cfg(not(windows))]
    {
        true
    }
}

#[cfg(windows)]
mod windows_impl {
    use std::io::Write;
    use windows::Win32::Foundation::{ERROR_ALREADY_EXISTS, GetLastError, HWND};
    use windows::Win32::System::Threading::CreateMutexW;
    use windows::Win32::UI::WindowsAndMessaging::{
        FindWindowW, SW_RESTORE, SW_SHOW, SetForegroundWindow, ShowWindow,
    };
    use windows::core::PCWSTR;

    /// Create a named mutex; returns Some(true) if it already existed.
    fn mutex_already_exists(name: PCWSTR) -> Option<bool> {
        // SAFETY: creating a named mutex with no security attributes; the
        // handle is intentionally leaked so the mutex lives as long as
        // the process does.
        let handle = unsafe { CreateMutexW(None, false, name) };
        match handle {
            Ok(handle) => {
                // SAFETY: GetLastError has no preconditions; read it
                // immediately after CreateMutexW.
                let already = unsafe { GetLastError() } == ERROR_ALREADY_EXISTS;
                let _ = handle; // leaked on purpose: mutex lives with process
                Some(already)
            }
            Err(e) => {
                crate::log!("single-instance mutex failed ({e}); continuing");
                None
            }
        }
    }

    pub fn claim_daemon() -> bool {
        match mutex_already_exists(windows::core::w!("Local\\ally-ally-daemon-singleton")) {
            Some(true) => {
                crate::log!("another ally-ally daemon is running; asking it to open the UI");
                signal_open_app();
                false
            }
            _ => true,
        }
    }

    pub fn claim_ui() -> bool {
        match mutex_already_exists(windows::core::w!("Local\\ally-ally-ui-singleton")) {
            Some(true) => {
                crate::log!("ally-ally UI already running; focusing it");
                focus_existing_ui();
                false
            }
            _ => true,
        }
    }

    fn focus_existing_ui() {
        // The UI window title is set in ui::run ("ally-ally").
        // SAFETY: FindWindowW with a static wide string; null class.
        let hwnd: HWND =
            unsafe { FindWindowW(PCWSTR(std::ptr::null()), windows::core::w!("ally-ally")) }
                .unwrap_or_default();
        if hwnd.is_invalid() {
            crate::log!("could not find existing UI window to focus");
            return;
        }
        // SAFETY: hwnd is a live top-level window from FindWindowW.
        unsafe {
            let _ = ShowWindow(hwnd, SW_RESTORE);
            let _ = ShowWindow(hwnd, SW_SHOW);
            let _ = SetForegroundWindow(hwnd);
        }
    }

    fn signal_open_app() {
        match std::fs::OpenOptions::new()
            .write(true)
            .open(crate::ipc::PIPE_NAME)
        {
            Ok(mut pipe) => {
                let _ = writeln!(pipe, "{{\"op\":\"open_app\"}}");
            }
            Err(e) => {
                crate::log!("could not reach running daemon over IPC pipe: {e}");
            }
        }
    }
}
