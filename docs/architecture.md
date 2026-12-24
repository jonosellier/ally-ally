# ally-ally architecture

A G-Helper-style control app for exactly two machines — the ASUS ROG Ally
(RC71L) and ROG Ally X (RC72LA) on Windows 11 — with a fullscreen,
controller-first UI instead of a tray popup. Rust + [GPUI](https://gpui.rs)
0.3.0 (pinned exactly; GPUI types are source-specific).

## One process, two jobs

```
ally-ally.exe
├── background daemon (always resident once started)
│   ├── OEM button listener (HID input reports: Command Center,
│   │   Armoury Crate, back paddles) → user-bound actions (unbound by
│   │   default; the buttons keep their ASUS/Game Bar behaviour until
│   │   the user customises them)
│   ├── re-apply TDP / fan curves / controller config / battery limit
│   │   after sleep, AC plug/unplug, and at startup
│   ├── controller Auto mode (gamepad in fullscreen apps, desktop otherwise)
│   └── local IPC server for the Game Bar quick-settings widget
├── Xbox Game Bar widget (companion package, gamebar-widget/)
│   └── quick settings in Game Bar: performance mode/TDP, refresh rate,
│       controller mode, battery limit — C# classic UWP XAML (the only
│       thing Game Bar hosts), talking to the daemon over a named pipe
│       (\\.\pipe\LOCAL\ally-ally, newline JSON; see src/ipc.rs).
│       Self-signed MSIX, sideloaded; installer can claim the FSE
│       OEM-widget registry slot (backing up ASUS's value).
└── fullscreen GPUI settings UI
    ├── opened on launch (library/desktop), not from a hardware button
    ├── B hides it (minimise); it never exits except via System → Quit
    └── D-pad/stick + A/B/LB/RB navigation, keyboard + mouse fallback
```

This shape is forced by the hardware: OEM-button bindings and TDP settings
are volatile (firmware forgets them across sleep/reboot), so something has
to stay resident to own the buttons and re-apply state. G-Helper solves it
with a tray app; ally-ally solves it with a hidden fullscreen app.

## Transports

There is no single ASUS API. Four transports, mirrored in the code layout:

| Concern | Transport | Code |
|---|---|---|
| Perf mode, TDP (SPL/sPPT/fPPT), fan curves, battery limit, APU VRAM, temps/fans | ASUS ATKACPI driver (`\\.\ATKACPI`, IOCTL `0x0022240C`, DEVS/DSTS) | `asus.rs` constants/builders, `hw/windows.rs` |
| Controller mode, button bindings (primary + paddle-secondary), deadzones, vibration, turbo, stick-ring RGB, OEM button events | USB HID feature/input reports to the controller MCU (VID `0x0B05`, PID `0x1ABE` Ally / `0x1B4C` Ally X, reports `0x5A`/`0x5D`) | `asus.rs` report builders, `hw/windows.rs` |
| Refresh rate, resolution | Win32 display APIs (`EnumDisplaySettingsEx`/`ChangeDisplaySettingsEx`) | `hw/windows.rs` |
| Driver/BIOS update catalogue | ASUS public support API (`rog.asus.com/support/webapi`) + local driver inventory (SetupAPI) | `updates.rs`, `hw/windows.rs` |

Armoury Crate is not required, but the **ASUS System Control Interface
driver must stay installed** — it provides ATKACPI. To own the OEM buttons,
the Armoury Crate services must be stopped (System page; needs admin);
ally-ally mirrors G-Helper's service list.

## Code layout

```
src/
├── main.rs       flags (--background/--mock/--check-updates), startup apply
├── model.rs      settings, profiles, bindings, OEM actions (serde config)
├── config.rs     %APPDATA%\ally-ally\config.json load/save
├── asus.rs       ACPI IDs, HID report builders, binding tables (pure, tested)
├── updates.rs    ASUS catalogue fetch/parse, version compare, assessment
├── input.rs      NavEvent, key-repeat tracker, Ally X report parser
├── actions.rs    OEM action execution (internal + OS)
├── app_state.rs  shared state, apply-all, auto controller resolution
├── hw/
│   ├── mod.rs    Hardware trait
│   ├── mock.rs   simulated Ally X for dev (`--mock`, non-Windows)
│   └── windows.rs ATKACPI + HID + Win32 + XInput poller + OS actions
└── ui.rs         GPUI fullscreen UI + daemon loops
```

Everything protocol-shaped is pure byte construction in `asus.rs` /
`updates.rs` / `input.rs` with unit tests, so the risky-to-get-wrong parts
are verifiable off-device. The Windows backend is the only place that
touches OS APIs; the mock backend implements the same trait so the full UI
runs on any dev machine.

## Design choices worth knowing

- **Bindings are written to controller firmware**, exactly like G-Helper /
  Armoury Crate. They persist in the MCU until reboot/reconnect, which is
  why the daemon re-applies them. The paddles-as-buttons (M1/M2) are
  firmware bindings; the paddle *event* (either paddle, indistinguishable)
  is a separate OEM-button action.
- **Per-mode profiles**: each of Silent/Performance/Turbo carries its own
  power limits, fan preset/curves, Windows power mode and CPU-boost flag,
  like G-Helper.
- **Probe-gated endpoints**: ACPI reads carry a presence bit; unsupported
  endpoints (overdrive, boot sound, …) error cleanly instead of writing
  blind.
- **Update checking is check-and-link**: we show installed vs latest and
  open the official ASUS download. No silent installs.
- **GPUI has no gamepad support**, so navigation is ours: an XInput polling
  thread edge-detects + synthesises repeat and sends semantic `NavEvent`s
  to the UI over a channel. Keyboard fallback doubles as navigation in
  desktop/mouse controller mode, where the pad emits keys.

## Not yet implemented (planned)

- In-game overlay (FPS/temps) — needs ETW present tracing.
- AutoTDP + FPS limit apply — needs AMD ADL (`atiadlxx.dll`) integration;
  the FPS limit setting is stored and cycled, but not yet applied.
- Gyro settings/calibration (Armoury Crate-only today; Bosch IMU via
  Windows sensor stack).
- GameVisual colour modes (shells out to `AsusSplendid.exe`; fragile).
- XG Mobile (original Ally only), per-game profiles, custom modes beyond
  the three BIOS modes, text entry in the UI (custom commands/key chords
  are config-file only for now).
