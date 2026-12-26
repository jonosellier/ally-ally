//! Hardware abstraction. The UI and daemon only ever talk to the
//! [`Hardware`] trait; the real implementation is Windows-only
//! (`hw::windows`: ATKACPI + HID + Win32), and [`mock::MockHardware`]
//! backs dev mode (`--mock`, and any non-Windows build) with simulated
//! state so the whole UI is exercisable off-device.

pub mod mock;
#[cfg(windows)]
pub mod windows;

use crate::asus::OemEvent;
use crate::model::{
    ControllerMode, DisplayInfo, ModeProfile, PerfMode, RgbSettings, Sensors, Settings, SystemInfo,
};
use crate::updates::InstalledDriver;
use anyhow::Result;
use std::sync::{Arc, Mutex};

#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct ServiceState {
    pub name: String,
    pub installed: bool,
    pub running: bool,
    pub start_type: String,
}

pub trait Hardware: Send {
    fn system_info(&self) -> SystemInfo;
    fn sensors(&mut self) -> Result<Sensors>;

    /// Set BIOS operating mode, then (per profile) fan curves and power
    /// limits, mirroring G-Helper's apply order.
    fn apply_profile(&mut self, mode: PerfMode, profile: &ModeProfile) -> Result<()>;
    fn set_battery_limit(&mut self, percent: u8) -> Result<()>;

    fn display_info(&mut self) -> Result<DisplayInfo>;
    fn set_refresh_hz(&mut self, hz: u32) -> Result<()>;
    fn set_resolution(&mut self, width: u32, height: u32, hz: u32) -> Result<()>;

    /// Push controller mode + bindings + deadzones + vibration to the MCU.
    /// `effective_mode` is the resolved firmware mode (Auto already decided
    /// by the caller); `Skip` means do nothing.
    fn apply_controller(
        &mut self,
        settings: &Settings,
        effective_mode: ControllerMode,
    ) -> Result<()>;
    fn set_rgb(&mut self, rgb: &RgbSettings) -> Result<()>;

    fn asus_services(&mut self) -> Result<Vec<ServiceState>>;
    /// Stop (and disable/manual-ise) or restore the ASUS services.
    /// Needs admin on Windows.
    fn set_asus_services_stopped(&mut self, stopped: bool) -> Result<()>;

    fn installed_drivers(&mut self) -> Result<Vec<InstalledDriver>>;
    fn mcu_version(&mut self) -> Option<String>;

    /// Brightness step (ACPI hotkey endpoint on Windows).
    fn brightness_step(&mut self, _up: bool) -> Result<()> {
        anyhow::bail!("brightness control not supported on this backend")
    }

    fn set_apu_vram(&mut self, gb: Option<u8>) -> Result<()>;
    fn set_boot_sound(&mut self, on: bool) -> Result<()>;
    fn set_status_led(&mut self, on: bool) -> Result<()>;

    fn set_autostart(&mut self, on: bool, background: bool) -> Result<()>;
    fn autostart_enabled(&mut self) -> bool;

    /// Heuristic for controller Auto mode: is a fullscreen app (game) in
    /// the foreground?
    fn foreground_is_fullscreen_app(&mut self) -> bool {
        false
    }

    /// Start listening for OEM button events (Command Center / Armoury
    /// Crate / paddles). Events are sent on `tx` for the life of the process.
    fn spawn_oem_listener(&mut self, tx: flume::Sender<OemEvent>) -> Result<()>;
}

/// Create the hardware backend: real on Windows (unless `force_mock`),
/// mock everywhere else.
pub fn create_hardware(force_mock: bool) -> Arc<Mutex<dyn Hardware>> {
    #[cfg(windows)]
    {
        if !force_mock {
            return Arc::new(Mutex::new(windows::WindowsHardware::new()));
        }
    }
    let _ = force_mock;
    Arc::new(Mutex::new(mock::MockHardware::new()))
}
