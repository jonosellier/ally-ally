//! OS-level actions bound to OEM buttons: synthetic key chords, launching
//! commands/URLs, mic mute, lock, screen off. Called from `actions.rs`.

use anyhow::{Context, Result, bail};
use windows::Win32::Foundation::{LPARAM, WPARAM};
use windows::Win32::Media::Audio::Endpoints::IAudioEndpointVolume;
use windows::Win32::Media::Audio::{IMMDeviceEnumerator, MMDeviceEnumerator, eCapture, eConsole};
use windows::Win32::System::Com::{
    CLSCTX_ALL, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx, CoUninitialize,
};
use windows::Win32::System::Shutdown::LockWorkStation;
use windows::Win32::System::Threading::{
    CREATE_NO_WINDOW, CreateProcessW, PROCESS_INFORMATION, STARTUPINFOW,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    INPUT, INPUT_0, INPUT_KEYBOARD, KEYBD_EVENT_FLAGS, KEYBDINPUT, KEYEVENTF_EXTENDEDKEY,
    KEYEVENTF_KEYUP, SendInput, VIRTUAL_KEY,
};
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::{
    HWND_BROADCAST, SC_MONITORPOWER, SW_SHOWNORMAL, SendMessageW, WM_SYSCOMMAND,
};
use windows::core::{PCWSTR, PWSTR};

use super::wide;

/// Map a key name (as used in config `KeyChord`s and `actions.rs`) to a
/// virtual-key code, plus whether it is an "extended" key for `SendInput`.
/// Names are matched case-insensitively, ignoring spaces/underscores/hyphens.
fn vk_for(name: &str) -> Option<(u16, bool)> {
    let norm: String = name
        .chars()
        .filter(|c| !matches!(c, ' ' | '_' | '-'))
        .flat_map(|c| c.to_lowercase())
        .collect();
    // (vk, extended)
    let simple = |vk: u16| Some((vk, false));
    let ext = |vk: u16| Some((vk, true));
    match norm.as_str() {
        "win" | "windows" | "meta" | "super" | "lwin" => ext(0x5B), // VK_LWIN
        "rwin" => ext(0x5C),
        "ctrl" | "control" | "lctrl" | "lcontrol" => simple(0x11), // VK_CONTROL
        "rctrl" | "rcontrol" => ext(0xA3),
        "shift" | "lshift" => simple(0x10), // VK_SHIFT
        "rshift" => simple(0xA1),
        "alt" | "menu" | "lalt" => simple(0x12), // VK_MENU
        "ralt" | "altgr" => ext(0xA5),
        "tab" => simple(0x09),
        "esc" | "escape" => simple(0x1B),
        "space" | "spacebar" => simple(0x20),
        "enter" | "return" => simple(0x0D),
        "backspace" | "back" => simple(0x08),
        "capslock" | "caps" => simple(0x14),
        "numlock" => ext(0x90),
        "scrolllock" => simple(0x91),
        "pause" | "break" => simple(0x13),
        "printscreen" | "prtsc" | "snapshot" => ext(0x2C),
        "insert" | "ins" => ext(0x2D),
        "delete" | "del" => ext(0x2E),
        "home" => ext(0x24),
        "end" => ext(0x23),
        "pgup" | "pageup" | "prior" => ext(0x21),
        "pgdn" | "pagedown" | "next" => ext(0x22),
        "up" | "arrowup" => ext(0x26),
        "down" | "arrowdown" => ext(0x28),
        "left" | "arrowleft" => ext(0x25),
        "right" | "arrowright" => ext(0x27),
        "volumeup" | "volup" => simple(0xAF),
        "volumedown" | "voldown" => simple(0xAE),
        "volumemute" | "mute" => simple(0xAD),
        "medianext" | "nexttrack" => simple(0xB0),
        "mediaprev" | "mediaprevious" | "prevtrack" => simple(0xB1),
        "mediastop" => simple(0xB2),
        "mediaplaypause" | "playpause" => simple(0xB3),
        "browserback" => simple(0xA6),
        "browserforward" => simple(0xA7),
        // OEM punctuation (US layout positions).
        ";" | "semicolon" => simple(0xBA),
        "=" | "equals" => simple(0xBB),
        "," | "comma" => simple(0xBC),
        "-" | "minus" => simple(0xBD),
        "." | "period" | "dot" => simple(0xBE),
        "/" | "slash" => simple(0xBF),
        "`" | "backtick" | "grave" => simple(0xC0),
        "[" | "lbracket" => simple(0xDB),
        "\\" | "backslash" => simple(0xDC),
        "]" | "rbracket" => simple(0xDD),
        "'" | "quote" | "apostrophe" => simple(0xDE),
        _ => {
            // F1..=F24
            if let Some(rest) = norm.strip_prefix('f') {
                if let Ok(n) = rest.parse::<u16>() {
                    if (1..=24).contains(&n) {
                        return simple(0x70 + n - 1);
                    }
                }
            }
            // Single letter or digit: VK code is the uppercase ASCII value.
            let mut chars = norm.chars();
            if let (Some(c), None) = (chars.next(), chars.next()) {
                if c.is_ascii_alphabetic() {
                    return simple(c.to_ascii_uppercase() as u16);
                }
                if c.is_ascii_digit() {
                    return simple(c as u16);
                }
            }
            None
        }
    }
}

fn key_input(vk: u16, extended: bool, up: bool) -> INPUT {
    let mut flags = KEYBD_EVENT_FLAGS(0);
    if extended {
        flags |= KEYEVENTF_EXTENDEDKEY;
    }
    if up {
        flags |= KEYEVENTF_KEYUP;
    }
    INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: VIRTUAL_KEY(vk),
                wScan: 0,
                dwFlags: flags,
                time: 0,
                dwExtraInfo: 0,
            },
        },
    }
}

/// Press all keys in order, then release them in reverse order, in a single
/// `SendInput` batch so the chord is atomic from the target app's view.
pub fn send_key_chord(keys: &[&str]) -> Result<()> {
    if keys.is_empty() {
        bail!("empty key chord");
    }
    let mut resolved = Vec::with_capacity(keys.len());
    for key in keys {
        let (vk, extended) = vk_for(key)
            .with_context(|| format!("unknown key name {key:?} in chord {}", keys.join("+")))?;
        resolved.push((vk, extended));
    }
    let mut inputs: Vec<INPUT> = resolved
        .iter()
        .map(|&(vk, ext)| key_input(vk, ext, false))
        .collect();
    inputs.extend(
        resolved
            .iter()
            .rev()
            .map(|&(vk, ext)| key_input(vk, ext, true)),
    );
    // SAFETY: `inputs` is a valid slice of INPUT for the duration of the call
    // and cbSize is the size of one INPUT, as SendInput requires.
    let sent = unsafe { SendInput(&inputs, std::mem::size_of::<INPUT>() as i32) };
    if sent as usize != inputs.len() {
        bail!(
            "SendInput sent {sent} of {} key events for {} ({}); a higher-integrity \
             (admin) window may be in the foreground",
            inputs.len(),
            keys.join("+"),
            std::io::Error::last_os_error()
        );
    }
    Ok(())
}

/// Run an arbitrary command line through `cmd /C`, without a console window
/// flashing up. GUI programs launched this way still show their own window.
/// We do not wait for the child.
pub fn launch_command(cmd: &str) -> Result<()> {
    let cmd = cmd.trim();
    if cmd.is_empty() {
        bail!("empty command");
    }
    let mut command_line = wide(&format!("cmd.exe /C {cmd}"));
    let mut startup = STARTUPINFOW {
        cb: std::mem::size_of::<STARTUPINFOW>() as u32,
        ..Default::default()
    };
    let mut process = PROCESS_INFORMATION::default();
    // SAFETY: command_line is a NUL-terminated mutable buffer that outlives
    // the call (CreateProcessW may write into it); startup/process are valid
    // out-params. No handles are inherited.
    unsafe {
        CreateProcessW(
            PCWSTR::null(),
            Some(PWSTR(command_line.as_mut_ptr())),
            None,
            None,
            false,
            CREATE_NO_WINDOW,
            None,
            PCWSTR::null(),
            &mut startup,
            &mut process,
        )
    }
    .with_context(|| format!("launching command {cmd:?}"))?;
    // We don't track the child; close our handles so nothing leaks. The
    // process keeps running independently.
    // SAFETY: both handles came from the successful CreateProcessW above and
    // are closed exactly once here.
    unsafe {
        let _ = windows::Win32::Foundation::CloseHandle(process.hThread);
        let _ = windows::Win32::Foundation::CloseHandle(process.hProcess);
    }
    Ok(())
}

/// Open a URL (or file) with the shell's default handler.
pub fn open_url(url: &str) -> Result<()> {
    let operation = wide("open");
    let target = wide(url);
    // SAFETY: both wide strings are NUL-terminated and outlive the call.
    let result = unsafe {
        ShellExecuteW(
            None,
            PCWSTR(operation.as_ptr()),
            PCWSTR(target.as_ptr()),
            PCWSTR::null(),
            PCWSTR::null(),
            SW_SHOWNORMAL,
        )
    };
    // ShellExecuteW returns an HINSTANCE > 32 on success; <= 32 is an error code.
    let code = result.0 as isize;
    if code <= 32 {
        bail!("opening {url:?} failed (ShellExecute error {code})");
    }
    Ok(())
}

/// Toggle mute on the default capture device via Core Audio
/// (`IAudioEndpointVolume` on the default `eCapture`/`eConsole` endpoint).
pub fn mic_mute() -> Result<()> {
    // COM apartment for this call. If the calling thread already initialised
    // COM with a different model, RPC_E_CHANGED_MODE means we can still use
    // COM but must not call CoUninitialize.
    // SAFETY: pvReserved must be NULL; the apartment model is a valid flag.
    let hr = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
    const RPC_E_CHANGED_MODE: i32 = 0x8001_0106u32 as i32;
    if hr.is_err() && hr.0 != RPC_E_CHANGED_MODE {
        bail!("initialising COM for mic mute failed: {hr:?}");
    }
    let must_uninit = hr.is_ok();
    let result = mic_mute_inner();
    if must_uninit {
        // SAFETY: balances the successful CoInitializeEx above, on the same
        // thread, after all COM objects from mic_mute_inner have been dropped.
        unsafe { CoUninitialize() };
    }
    result
}

fn mic_mute_inner() -> Result<()> {
    // SAFETY: MMDeviceEnumerator is the documented CLSID for the device
    // enumerator; the returned interface is type-checked by CoCreateInstance.
    let enumerator: IMMDeviceEnumerator =
        unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL) }
            .context("creating the audio device enumerator")?;
    // SAFETY: `enumerator` is a live COM interface; eCapture/eConsole select
    // the default microphone.
    let device = unsafe { enumerator.GetDefaultAudioEndpoint(eCapture, eConsole) }
        .context("no default microphone found")?;
    // SAFETY: `device` is a live COM interface; Activate returns the
    // requested interface type or an error.
    let volume: IAudioEndpointVolume = unsafe { device.Activate(CLSCTX_ALL, None) }
        .context("opening the microphone volume control")?;
    // SAFETY: `volume` is a live COM interface.
    let muted = unsafe { volume.GetMute() }.context("reading microphone mute state")?;
    // SAFETY: `volume` is a live COM interface; NULL event-context GUID is
    // documented as acceptable.
    unsafe { volume.SetMute(!muted.as_bool(), std::ptr::null()) }
        .context("toggling microphone mute")?;
    Ok(())
}

pub fn lock_workstation() -> Result<()> {
    // SAFETY: no arguments; fails only if the workstation cannot be locked.
    unsafe { LockWorkStation() }.context("locking the workstation")
}

/// Turn the display off (it wakes on input). Broadcast `WM_SYSCOMMAND` /
/// `SC_MONITORPOWER` with lParam 2 = power off.
pub fn screen_off() -> Result<()> {
    // SAFETY: HWND_BROADCAST is the documented broadcast target; WPARAM and
    // LPARAM carry the documented SC_MONITORPOWER values.
    unsafe {
        SendMessageW(
            HWND_BROADCAST,
            WM_SYSCOMMAND,
            Some(WPARAM(SC_MONITORPOWER as usize)),
            Some(LPARAM(2)),
        );
    }
    // SendMessageW to HWND_BROADCAST has no meaningful failure return.
    Ok(())
}
