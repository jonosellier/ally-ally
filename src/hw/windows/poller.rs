//! XInput gamepad poller: turns the built-in controller (which presents as
//! an Xbox pad in gamepad mode) into semantic [`NavEvent`]s for the UI.
//!
//! Polls all four XInput slots so an external pad works too, unions the
//! pressed buttons, and feeds snapshots through [`RepeatTracker`] for
//! edge detection + held-direction repeat. Runs for the life of the process;
//! exits when the receiving end of the channel is gone.

use crate::input::{NavButton, NavEvent, RepeatTracker};
use std::collections::HashSet;
use std::time::{Duration, Instant};
use windows::Win32::UI::Input::XboxController::{
    XINPUT_GAMEPAD_A, XINPUT_GAMEPAD_B, XINPUT_GAMEPAD_BACK, XINPUT_GAMEPAD_DPAD_DOWN,
    XINPUT_GAMEPAD_DPAD_LEFT, XINPUT_GAMEPAD_DPAD_RIGHT, XINPUT_GAMEPAD_DPAD_UP,
    XINPUT_GAMEPAD_LEFT_SHOULDER, XINPUT_GAMEPAD_RIGHT_SHOULDER, XINPUT_GAMEPAD_START,
    XINPUT_STATE, XInputGetState,
};

/// Left-stick deflection (of 32767) that counts as a direction. Well above
/// the XInput deadzone (7849) so stick drift doesn't scroll the UI, and
/// matching the threshold in `input::parse_allyx_gamepad_report`.
const STICK_THRESHOLD: i32 = 16_000;

pub fn spawn_xinput_poller(tx: flume::Sender<NavEvent>) {
    std::thread::Builder::new()
        .name("ally-ally-xinput".into())
        .spawn(move || poll_loop(tx))
        .expect("spawning XInput poller thread");
}

fn poll_loop(tx: flume::Sender<NavEvent>) {
    let mut tracker = RepeatTracker::default();
    loop {
        let mut pressed: HashSet<NavButton> = HashSet::new();
        for pad in 0..4u32 {
            let mut state = XINPUT_STATE::default();
            // SAFETY: `state` is a valid out-param. A non-zero return is
            // ERROR_DEVICE_NOT_CONNECTED for an empty slot, which we treat
            // as "no buttons" rather than an error.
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
            map(XINPUT_GAMEPAD_START.0, NavButton::Menu);
            map(XINPUT_GAMEPAD_BACK.0, NavButton::View);

            let x = state.Gamepad.sThumbLX as i32;
            let y = state.Gamepad.sThumbLY as i32;
            if x < -STICK_THRESHOLD {
                pressed.insert(NavButton::Left);
            } else if x > STICK_THRESHOLD {
                pressed.insert(NavButton::Right);
            }
            // XInput Y is positive up.
            if y > STICK_THRESHOLD {
                pressed.insert(NavButton::Up);
            } else if y < -STICK_THRESHOLD {
                pressed.insert(NavButton::Down);
            }
        }

        for event in tracker.update(&pressed, Instant::now()) {
            if tx.send(event).is_err() {
                return; // UI gone; nothing left to feed.
            }
        }
        std::thread::sleep(Duration::from_millis(8));
    }
}
