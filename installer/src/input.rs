//! Controller navigation input, duplicated minimally from the main app
//! (it is a binary crate, so the installer cannot import it).
//!
//! GPUI has no gamepad support: a polling thread (XInput on Windows)
//! edge-detects buttons, synthesises key repeat, and sends semantic
//! [`NavEvent`]s over a channel to the UI. Keyboard fallback is handled
//! in the UI itself.

use std::collections::HashSet;
use std::time::{Duration, Instant};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum NavButton {
    Up,
    Down,
    Left,
    Right,
    Confirm,  // A
    Back,     // B
    PrevPage, // LB
    NextPage, // RB
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NavEvent {
    Press(NavButton),
}

/// Pressed-snapshot -> press events with initial-delay + repeat for held
/// directions. Pure logic, unit-tested in the main crate; same timings.
pub struct RepeatTracker {
    held_since: std::collections::HashMap<NavButton, Instant>,
    last_fired: std::collections::HashMap<NavButton, Instant>,
    pub initial_delay: Duration,
    pub repeat_interval: Duration,
}

impl Default for RepeatTracker {
    fn default() -> Self {
        RepeatTracker {
            held_since: Default::default(),
            last_fired: Default::default(),
            initial_delay: Duration::from_millis(400),
            repeat_interval: Duration::from_millis(90),
        }
    }
}

impl RepeatTracker {
    fn repeats(button: NavButton) -> bool {
        matches!(
            button,
            NavButton::Up | NavButton::Down | NavButton::Left | NavButton::Right
        )
    }

    pub fn update(&mut self, pressed: &HashSet<NavButton>, now: Instant) -> Vec<NavEvent> {
        let mut events = Vec::new();
        self.held_since.retain(|b, _| pressed.contains(b));
        self.last_fired.retain(|b, _| pressed.contains(b));
        for &button in pressed {
            match self.held_since.get(&button) {
                None => {
                    self.held_since.insert(button, now);
                    self.last_fired.insert(button, now);
                    events.push(NavEvent::Press(button));
                }
                Some(&since) => {
                    if Self::repeats(button)
                        && now.duration_since(since) >= self.initial_delay
                        && now.duration_since(self.last_fired[&button]) >= self.repeat_interval
                    {
                        self.last_fired.insert(button, now);
                        events.push(NavEvent::Press(button));
                    }
                }
            }
        }
        events
    }
}

/// Start the platform gamepad poller. Windows: XInput. Elsewhere: no-op
/// (keyboard/mouse only; the mock install flow is for development).
pub fn spawn_poller(tx: flume::Sender<NavEvent>) {
    #[cfg(windows)]
    windows_poller::spawn(tx);
    #[cfg(not(windows))]
    {
        let _ = tx;
    }
}

#[cfg(windows)]
mod windows_poller {
    use super::{NavButton, NavEvent, RepeatTracker};
    use std::collections::HashSet;
    use std::time::{Duration, Instant};
    use windows::Win32::UI::Input::XboxController::{
        XINPUT_GAMEPAD_A, XINPUT_GAMEPAD_B, XINPUT_GAMEPAD_DPAD_DOWN, XINPUT_GAMEPAD_DPAD_LEFT,
        XINPUT_GAMEPAD_DPAD_RIGHT, XINPUT_GAMEPAD_DPAD_UP, XINPUT_GAMEPAD_LEFT_SHOULDER,
        XINPUT_GAMEPAD_RIGHT_SHOULDER, XINPUT_STATE, XInputGetState,
    };

    /// Left-stick deflection (of 32767) that counts as a direction; same
    /// threshold as the main app so the feel matches.
    const STICK_THRESHOLD: i32 = 16_000;

    pub fn spawn(tx: flume::Sender<NavEvent>) {
        std::thread::Builder::new()
            .name("ally-ally-installer-xinput".into())
            .spawn(move || poll_loop(tx))
            .expect("spawning XInput poller thread");
    }

    fn poll_loop(tx: flume::Sender<NavEvent>) {
        let mut tracker = RepeatTracker::default();
        loop {
            let mut pressed: HashSet<NavButton> = HashSet::new();
            for pad in 0..4u32 {
                let mut state = XINPUT_STATE::default();
                // SAFETY: `state` is a valid out-param. Non-zero return is
                // ERROR_DEVICE_NOT_CONNECTED for an empty slot.
                let rc = unsafe { XInputGetState(pad, &mut state) };
                if rc != 0 {
                    continue;
                }
                let buttons = state.Gamepad.wButtons.0;
                let mut map = |flag: u16, nav: NavButton| {
                    if buttons & flag != 0 {
                        pressed.insert(nav);
                    }
                };
                map(XINPUT_GAMEPAD_DPAD_UP.0, NavButton::Up);
                map(XINPUT_GAMEPAD_DPAD_DOWN.0, NavButton::Down);
                map(XINPUT_GAMEPAD_DPAD_LEFT.0, NavButton::Left);
                map(XINPUT_GAMEPAD_DPAD_RIGHT.0, NavButton::Right);
                map(XINPUT_GAMEPAD_A.0, NavButton::Confirm);
                map(XINPUT_GAMEPAD_B.0, NavButton::Back);
                map(XINPUT_GAMEPAD_LEFT_SHOULDER.0, NavButton::PrevPage);
                map(XINPUT_GAMEPAD_RIGHT_SHOULDER.0, NavButton::NextPage);

                let x = state.Gamepad.sThumbLX as i32;
                let y = state.Gamepad.sThumbLY as i32;
                if x < -STICK_THRESHOLD {
                    pressed.insert(NavButton::Left);
                } else if x > STICK_THRESHOLD {
                    pressed.insert(NavButton::Right);
                }
                if y > STICK_THRESHOLD {
                    pressed.insert(NavButton::Up);
                } else if y < -STICK_THRESHOLD {
                    pressed.insert(NavButton::Down);
                }
            }

            for event in tracker.update(&pressed, Instant::now()) {
                if tx.send(event).is_err() {
                    return; // UI gone.
                }
            }
            std::thread::sleep(Duration::from_millis(8));
        }
    }
}
