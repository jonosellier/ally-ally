//! ally-ally shared library: domain model, hardware backends, IPC
//! protocol/client, daemon runtime, and the GPUI client UI.
//!
//! Two binaries link this:
//! - `ally-ally-daemon` — resident background daemon (OEM buttons, TDP /
//!   controller re-apply, Game Bar + UI IPC). No window.
//! - `ally-ally` — fullscreen GPUI settings client. Closing it never
//!   stops the daemon.

pub mod actions;
pub mod app_state;
// Protocol constants/builders are consumed by the Windows backend; on
// other platforms only the tests and mock use them.
#[cfg_attr(not(windows), allow(dead_code))]
pub mod asus;
pub mod client;
pub mod config;
pub mod daemon;
pub mod hw;
#[cfg_attr(not(windows), allow(dead_code))]
pub mod input;
#[cfg_attr(not(windows), allow(dead_code))]
pub mod ipc;
pub mod log;
#[cfg_attr(not(windows), allow(dead_code))]
pub mod model;
pub mod self_update;
pub mod single_instance;
pub mod ui;
pub mod updates;
