//! Single-instance guard. ally-ally is a resident daemon that can start
//! hidden; launching the exe again must show the running copy's UI instead
//! of starting a second daemon fighting over HID/IPC. The second launch
//! sends `open_app` over the IPC pipe and exits.

/// Returns true if this process should continue as the (only) instance.
/// If another instance is already running, asks it to show its UI and
/// returns false.
pub fn claim_or_signal_existing() -> bool {
    #[cfg(windows)]
    {
        windows_impl::claim_or_signal_existing()
    }
    #[cfg(not(windows))]
    {
        true
    }
}

#[cfg(windows)]
mod windows_impl {
    use std::io::Write;
    use windows::Win32::Foundation::{ERROR_ALREADY_EXISTS, GetLastError};
    use windows::Win32::System::Threading::CreateMutexW;

    pub fn claim_or_signal_existing() -> bool {
        // SAFETY: creating a named mutex with no security attributes; the
        // handle is intentionally leaked so the mutex lives as long as the
        // process does.
        let handle =
            unsafe { CreateMutexW(None, false, windows::core::w!("Local\\ally-ally-singleton")) };
        match handle {
            Ok(handle) => {
                // SAFETY: GetLastError has no preconditions; read it
                // immediately after CreateMutexW.
                let already = unsafe { GetLastError() } == ERROR_ALREADY_EXISTS;
                std::mem::forget(handle);
                if already {
                    crate::log!("another ally-ally instance is running; asking it to show");
                    signal_open_app();
                    false
                } else {
                    true
                }
            }
            Err(e) => {
                // If we can't create the mutex, run anyway rather than
                // refusing to start.
                crate::log!("single-instance mutex failed ({e}); continuing");
                true
            }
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
                crate::log!("could not reach running instance over IPC pipe: {e}");
            }
        }
    }
}
