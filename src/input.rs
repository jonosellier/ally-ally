//! Controller navigation input.
//!
//! GPUI has no gamepad support, so navigation is our own: a polling thread
//! (XInput on Windows) edge-detects buttons, synthesises key repeat, and
//! sends semantic [`NavEvent`]s over a channel to the UI. Keyboard fallback
//! (arrows/Enter/Esc — which is also what the controller emits in
//! desktop/mouse mode) is handled in the UI itself.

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
    Menu,     // Menu / Start
    View,     // View / Back
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NavEvent {
    Press(NavButton),
}

/// Turns a stream of "currently pressed" snapshots into press events with
/// initial-delay + repeat for held directions. Pure logic, unit-tested;
/// the platform poller feeds it snapshots at ~125 Hz.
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
        // Releases.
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

/// Parse an Ally X HID gamepad report (report ID 0x0B) into pressed nav
/// buttons. Layout from the Linux hid-asus patch: six u16 axes
/// (x, y, rx, ry, z, rz), then buttons — byte0: A B X Y LB RB View Menu,
/// byte1: L3 R3 Mode, byte2: hat 0–8. Exact length/trigger order conflict
/// between sources; this only reads the button/hat bytes, which agree.
pub fn parse_allyx_gamepad_report(report: &[u8]) -> Option<HashSet<NavButton>> {
    if report.len() < 16 || report[0] != 0x0B {
        return None;
    }
    let buttons = &report[13..];
    let mut pressed = HashSet::new();
    let b0 = buttons[0];
    if b0 & 0x01 != 0 {
        pressed.insert(NavButton::Confirm);
    }
    if b0 & 0x02 != 0 {
        pressed.insert(NavButton::Back);
    }
    if b0 & 0x10 != 0 {
        pressed.insert(NavButton::PrevPage);
    }
    if b0 & 0x20 != 0 {
        pressed.insert(NavButton::NextPage);
    }
    if b0 & 0x40 != 0 {
        pressed.insert(NavButton::View);
    }
    if b0 & 0x80 != 0 {
        pressed.insert(NavButton::Menu);
    }
    if buttons.len() > 2 {
        match buttons[2] {
            0 => {
                pressed.insert(NavButton::Up);
            }
            1 => {
                pressed.insert(NavButton::Up);
                pressed.insert(NavButton::Right);
            }
            2 => {
                pressed.insert(NavButton::Right);
            }
            3 => {
                pressed.insert(NavButton::Down);
                pressed.insert(NavButton::Right);
            }
            4 => {
                pressed.insert(NavButton::Down);
            }
            5 => {
                pressed.insert(NavButton::Down);
                pressed.insert(NavButton::Left);
            }
            6 => {
                pressed.insert(NavButton::Left);
            }
            7 => {
                pressed.insert(NavButton::Up);
                pressed.insert(NavButton::Left);
            }
            _ => {}
        }
    }
    // Left stick as d-pad fallback (axes are u16, centre ~32768).
    let axis = |i: usize| u16::from_le_bytes([report[1 + i * 2], report[2 + i * 2]]) as i32;
    let (x, y) = (axis(0) - 32768, axis(1) - 32768);
    if x < -16000 {
        pressed.insert(NavButton::Left);
    } else if x > 16000 {
        pressed.insert(NavButton::Right);
    }
    if y < -16000 {
        pressed.insert(NavButton::Up);
    } else if y > 16000 {
        pressed.insert(NavButton::Down);
    }
    Some(pressed)
}

/// Start the platform gamepad poller. On non-Windows this is a no-op and
/// the UI is keyboard-driven (dev/mock mode).
pub fn spawn_gamepad_poller(tx: flume::Sender<NavEvent>) {
    #[cfg(windows)]
    crate::hw::windows::spawn_xinput_poller(tx);
    #[cfg(not(windows))]
    let _ = tx;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn repeat_tracker_edges_and_repeat() {
        let mut tracker = RepeatTracker::default();
        let t0 = Instant::now();
        let down: HashSet<_> = [NavButton::Down].into_iter().collect();
        assert_eq!(tracker.update(&down, t0).len(), 1);
        // Held but before initial delay: nothing.
        assert!(
            tracker
                .update(&down, t0 + Duration::from_millis(200))
                .is_empty()
        );
        // After delay + interval: repeat.
        assert_eq!(
            tracker.update(&down, t0 + Duration::from_millis(500)).len(),
            1
        );
        // Confirm does not repeat.
        let confirm: HashSet<_> = [NavButton::Confirm].into_iter().collect();
        assert_eq!(tracker.update(&confirm, t0).len(), 1);
        assert!(
            tracker
                .update(&confirm, t0 + Duration::from_millis(2000))
                .is_empty()
        );
        // Release then press again fires again.
        assert!(tracker.update(&HashSet::new(), t0).is_empty());
        assert_eq!(tracker.update(&confirm, t0).len(), 1);
    }

    #[test]
    fn allyx_report_parse() {
        let mut report = [0u8; 17];
        report[0] = 0x0B;
        // Centre sticks.
        for i in 0..6 {
            report[1 + i * 2..3 + i * 2].copy_from_slice(&32768u16.to_le_bytes());
        }
        report[13] = 0x01 | 0x20; // A + RB
        report[15] = 2; // hat right
        let pressed = parse_allyx_gamepad_report(&report).unwrap();
        assert!(pressed.contains(&NavButton::Confirm));
        assert!(pressed.contains(&NavButton::NextPage));
        assert!(pressed.contains(&NavButton::Right));
        assert!(!pressed.contains(&NavButton::Back));
    }
}
