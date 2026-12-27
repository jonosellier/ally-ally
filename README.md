# ally-ally

A fullscreen, controller-first [G-Helper](https://github.com/seerge/g-helper)-style
control app for the **ASUS ROG Ally and ROG Ally X** — and nothing else.
No ASUS laptops, no mice, no Armoury Crate. Rust + [GPUI](https://gpui.rs).

G-Helper is a tray popup you drive with a mouse. ally-ally is a settings
app you drive with the Ally's own controller: D-pad to navigate, A to
select, ←/→ to adjust, LB/RB to switch pages, B to close it. Quick
settings (performance mode/TDP, refresh rate, controller mode, …) live
in an **Xbox Game Bar widget**; the fullscreen app is for everything
else.

ally-ally is **two executables**:

- **`ally-ally.exe`** — the fullscreen GPUI settings UI. This is what
  you launch (Start Menu, library); it ensures the daemon is running,
  spawning it if needed, and polls it for state. B or closing the
  window exits the UI only.
- **`ally-ally-daemon.exe`** — the resident background daemon, with no
  window. It owns the OEM buttons, the IPC the UI and Game Bar widget
  talk to, sensor polling, and re-applying settings after sleep/power
  changes, so your OEM-button bindings keep working with the UI
  closed. Quit it from the UI's System page (Quit stops daemon + UI).

It doesn't claim the Armoury Crate button: OEM buttons are fully
customisable and unbound by default.

## What it does

- **Performance** — Silent / Performance / Turbo modes, each with its own
  profile: custom TDP (SPL / sPPT / fPPT sliders), fan presets and full
  8-point custom fan curves for both fans, Windows power mode, CPU boost,
  auto-switch mode on AC vs battery.
- **Display** — 60/120 Hz (or auto by power source), 1080p/900p/720p
  resolution, brightness.
- **Battery** — charge limit (80%/100%, or fine-grained), charge-to-full
  once, live battery state. Re-applied at startup (firmware forgets it).
- **Controller** — gamepad / desktop-mouse / auto / don't-touch modes,
  full firmware button remapping for every control, primary *and*
  paddle-held secondary layer, turbo (auto-fire) intervals, stick and
  trigger deadzones, vibration strength.
- **OEM buttons** — customise what the **Command Center** button,
  **Armoury Crate** button, and **back paddles** do: cycle performance
  mode, toggle controller mode, screenshot, Task View, volume/brightness,
  lock, custom command, key chord, open ally-ally, and more. Unbound by
  default (ASUS/Game Bar keep them); bound actions work with the UI
  closed (the daemon handles them).
- **Game Bar quick settings** — an Xbox Game Bar widget entry for the
  things you tweak mid-game, talking to the ally-ally daemon
  (`ally-ally-daemon.exe`).
- **Lighting** — stick-ring RGB mode, colours, brightness, speed.
- **Updates** — checks ASUS's support catalogue for BIOS, MCU/controller
  firmware and drivers for your exact model, compares against what's
  installed, and links the official downloads. Check-and-link only; no
  silent installs.
- **System** — stop/restore the Armoury Crate services (so ally-ally owns
  the OEM buttons), autostart, APU VRAM allocation, boot sound, status LED.

Settings persist in `%APPDATA%\ally-ally\config.json` (hand-editable;
custom OEM commands/key chords live there for now) and are re-applied
by the daemon after sleep and power changes, because the firmware
forgets them.

**Autostart** registers the daemon, not the UI
(`ally-ally-daemon.exe --background` in the per-user Run key), so
bindings and the widget work from sign-in with no window opening; open
the UI whenever you want settings. In Xbox Full Screen Experience,
also set ally-ally to "Start at log in" in Windows Settings > Apps >
Startup, or Windows defers the daemon until you visit the desktop.

**Logs** (one file per day where dated):

| Component | Log |
|---|---|
| UI (`ally-ally.exe`) | `%LOCALAPPDATA%\ally-ally\logs\ally-ally-YYYY-MM-DD.log` |
| Daemon (`ally-ally-daemon.exe`) | `%LOCALAPPDATA%\ally-ally\logs\ally-ally-daemon-YYYY-MM-DD.log` |
| Game Bar widget | `widget.log` in the widget package's LocalState folder |
| Installer | `%LOCALAPPDATA%\ally-ally\logs\installer-YYYY-MM-DD.log` |

### Planned

In-game overlay, AutoTDP + FPS-limit apply (AMD ADL), gyro settings,
per-game profiles. See `docs/architecture.md`.

## Requirements

- ROG Ally (RC71L) or ROG Ally X (RC72LA), Windows 11.
- **ASUS System Control Interface driver installed** (it ships with the
  Ally and provides the ATKACPI interface ally-ally talks to). Armoury
  Crate itself is not needed.
- Admin rights for stopping ASUS services and a few system settings.
  Day-to-day TDP/controller control should work unelevated.

> **TDP warning:** sliders go to 50 W to mirror G-Helper. The Ally's
> cooling and power delivery are built around 25–30 W sustained. Firmware
> clamps some of this, but treat anything past stock Turbo as at your own
> risk.

## Build

Needs Rust stable ≥ 1.100 (edition 2024) with the MSVC toolchain and
Windows SDK (GPUI release builds compile shaders with `fxc.exe`):

```powershell
cargo build --release
.\target\release\ally-ally.exe
```

`cargo build --release` builds the shared library and **both**
binaries; keep `ally-ally.exe` and `ally-ally-daemon.exe` side by side
(the UI spawns the daemon from its own folder) and always update them
together — stop both processes before replacing either (the installer
does this for you; see `installer/README.md`).

Flags:

- UI (`ally-ally.exe`): `--mock` (simulated Ally X — full UI on any
  machine, also the default off Windows; spawns the daemon with
  `--mock` too).
- Daemon (`ally-ally-daemon.exe`): `--mock` (simulated Ally X),
  `--check-updates` (print update assessment and exit),
  `--background` (accepted for the autostart entry; a no-op — the
  daemon never opens a window).

CI builds both exes on `windows-latest` and uploads them as an
artifact; the mock backend is tested on Linux.

## How it works

The daemon owns four transports: ASUS ATKACPI (TDP/fans/battery), HID
feature reports to the controller MCU (modes/bindings/RGB/OEM events),
Win32 display APIs, and the ASUS support API for updates. The UI is a
client that polls the daemon; the Game Bar widget talks to the daemon
over the same named-pipe protocol as before. Details, provenance, and
the list of things still needing on-device verification:
[`docs/architecture.md`](docs/architecture.md) ·
[`docs/hardware-notes.md`](docs/hardware-notes.md).

Protocol knowledge is from the excellent
[G-Helper](https://github.com/seerge/g-helper),
[Handheld Companion](https://github.com/Valkirie/HandheldCompanion), and
[hhd](https://github.com/hhd-dev/hhd) projects. ally-ally is not
affiliated with ASUS. ROG and Armoury Crate are ASUS trademarks.

## Credits

Button Icons and Controls were created by Zacksly (Licensed under
CC BY 3.0 - https://zacksly.itch.io). Source:
https://zacksly.itch.io/xbox-series-button-icons-and-controls.
Monochrome glyphs are recolored at runtime to match the Windows
theme; see `assets/buttons/ATTRIBUTION.md`.

## License

MIT
