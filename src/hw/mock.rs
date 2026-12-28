//! Simulated hardware for dev mode: plausible Ally X identity, sensors that
//! drift with the active TDP, and an update inventory with a couple of
//! out-of-date drivers so the Updates page has something to show.

use super::{Hardware, ServiceState};
use crate::asus::OemEvent;
use crate::model::{
    AllyModel, ControllerMode, DisplayInfo, DisplayMode, ModeProfile, PerfMode, RgbSettings,
    Sensors, Settings, SystemInfo,
};
use crate::updates::InstalledDriver;
use anyhow::Result;

pub struct MockHardware {
    mode: PerfMode,
    spl_w: u8,
    battery: f32,
    refresh_hz: u32,
    resolution: (u32, u32),
    services_stopped: bool,
    autostart: bool,
    tick: u64,
}

impl MockHardware {
    pub fn new() -> Self {
        MockHardware {
            mode: PerfMode::Performance,
            spl_w: 17,
            battery: 82.0,
            refresh_hz: 120,
            resolution: (1920, 1080),
            services_stopped: false,
            autostart: false,
            tick: 0,
        }
    }

    fn supports_mode(&self, width: u32, height: u32, hz: u32) -> bool {
        [(1920, 1080), (1600, 900), (1280, 720)]
            .iter()
            .any(|size| *size == (width, height))
            && [60, 120].contains(&hz)
    }
}

impl Default for MockHardware {
    fn default() -> Self {
        Self::new()
    }
}

impl Hardware for MockHardware {
    fn system_info(&self) -> SystemInfo {
        SystemInfo {
            model: AllyModel::AllyX,
            model_string: "ROG Ally X RC72LA_RC72LA (mock)".into(),
            bios_version: "RC72LA.310".into(),
            cpu_name: "AMD Ryzen Z1 Extreme".into(),
        }
    }

    fn sensors(&mut self) -> Result<Sensors> {
        self.tick += 1;
        let wobble = ((self.tick % 7) as f32) - 3.0;
        let cpu_temp = 45.0 + self.spl_w as f32 * 1.1 + wobble;
        Ok(Sensors {
            cpu_temp_c: Some(cpu_temp),
            gpu_temp_c: Some(cpu_temp - 4.0),
            cpu_fan_rpm: Some((1800.0 + self.spl_w as f32 * 90.0) as u32),
            gpu_fan_rpm: Some((1700.0 + self.spl_w as f32 * 85.0) as u32),
            battery_percent: Some(self.battery as u8),
            on_ac: true,
            charging: self.battery < 100.0,
            battery_w: Some(-18.0),
        })
    }

    fn apply_profile(&mut self, mode: PerfMode, profile: &ModeProfile) -> Result<()> {
        self.mode = mode;
        self.spl_w = if profile.apply_power_limits {
            profile.limits.spl
        } else {
            mode.stock_spl_w(&AllyModel::AllyX)
        };
        eprintln!(
            "[mock] apply_profile mode={} spl={}W limits={:?}",
            mode.label(),
            self.spl_w,
            profile.limits
        );
        Ok(())
    }

    fn set_battery_limit(&mut self, percent: u8) -> Result<()> {
        eprintln!("[mock] battery limit {percent}%");
        Ok(())
    }

    fn display_info(&mut self) -> Result<DisplayInfo> {
        Ok(DisplayInfo {
            width: self.resolution.0,
            height: self.resolution.1,
            refresh_hz: self.refresh_hz,
            max_refresh_hz: 120,
            modes: [1920, 1600, 1280]
                .into_iter()
                .flat_map(|width| {
                    let height = match width {
                        1920 => 1080,
                        1600 => 900,
                        _ => 720,
                    };
                    [60, 120].map(move |refresh_hz| DisplayMode {
                        width,
                        height,
                        refresh_hz,
                    })
                })
                .collect(),
        })
    }

    fn set_refresh_hz(&mut self, hz: u32) -> Result<()> {
        if !self.supports_mode(self.resolution.0, self.resolution.1, hz) {
            anyhow::bail!(
                "{hz} Hz is not available at {}x{}",
                self.resolution.0,
                self.resolution.1
            );
        }
        self.refresh_hz = hz;
        Ok(())
    }

    fn set_resolution(&mut self, width: u32, height: u32, hz: u32) -> Result<()> {
        if !self.supports_mode(width, height, hz) {
            anyhow::bail!("{width}x{height} @ {hz} Hz is not available");
        }
        self.resolution = (width, height);
        self.refresh_hz = hz;
        Ok(())
    }

    fn apply_controller(
        &mut self,
        settings: &Settings,
        effective_mode: ControllerMode,
    ) -> Result<()> {
        eprintln!(
            "[mock] apply_controller mode={} custom_bindings={}",
            effective_mode.label(),
            !settings.bindings.is_all_default()
        );
        Ok(())
    }

    fn set_rgb(&mut self, rgb: &RgbSettings) -> Result<()> {
        eprintln!("[mock] rgb {:?}", rgb.mode);
        Ok(())
    }

    fn asus_services(&mut self) -> Result<Vec<ServiceState>> {
        let names = [
            "ArmouryCrateService",
            "ArmouryCrateSEService",
            "ArmouryCrateControlInterface",
            "ASUSOptimization",
            "AsHidService",
            "LightingService",
        ];
        Ok(names
            .iter()
            .map(|name| ServiceState {
                name: name.to_string(),
                installed: true,
                running: !self.services_stopped,
                start_type: if self.services_stopped {
                    "Manual".into()
                } else {
                    "Automatic".into()
                },
            })
            .collect())
    }

    fn set_asus_services_stopped(&mut self, stopped: bool) -> Result<()> {
        self.services_stopped = stopped;
        Ok(())
    }

    fn installed_drivers(&mut self) -> Result<Vec<InstalledDriver>> {
        Ok(vec![
            InstalledDriver {
                name: "AMD Radeon Graphics".into(),
                version: "31.0.24002.92".into(),
                hardware_ids: vec![r"PCI\VEN_1002&DEV_15BF".into()],
            },
            InstalledDriver {
                name: "MediaTek Wi-Fi 6E MT7922".into(),
                version: "3.3.2.884".into(),
                hardware_ids: vec![r"PCI\VEN_14C3&DEV_0616".into()],
            },
            InstalledDriver {
                name: "Realtek High Definition Audio".into(),
                version: "6.0.9597.1".into(),
                hardware_ids: vec![r"HDAUDIO\FUNC_01&VEN_10EC".into()],
            },
        ])
    }

    fn mcu_version(&mut self) -> Option<String> {
        Some("1.0.0.312".into())
    }

    fn set_apu_vram(&mut self, gb: Option<u8>) -> Result<()> {
        eprintln!("[mock] apu vram {gb:?}");
        Ok(())
    }

    fn set_boot_sound(&mut self, on: bool) -> Result<()> {
        eprintln!("[mock] boot sound {on}");
        Ok(())
    }

    fn set_status_led(&mut self, on: bool) -> Result<()> {
        eprintln!("[mock] status led {on}");
        Ok(())
    }

    fn set_autostart(&mut self, on: bool, _background: bool) -> Result<()> {
        self.autostart = on;
        Ok(())
    }

    fn autostart_enabled(&mut self) -> bool {
        self.autostart
    }

    fn spawn_oem_listener(&mut self, _tx: flume::Sender<OemEvent>) -> Result<()> {
        eprintln!("[mock] OEM listener not available in mock mode");
        Ok(())
    }
}
