# ally-ally architecture

A G-Helper-style control app for exactly two machines — the ASUS ROG Ally
(RC71L) and ROG Ally X (RC72LA) on Windows 11 — with a fullscreen,
controller-first UI instead of a tray popup. Rust + [GPUI](https://gpui.rs)
0.3.0 (pinned exactly; GPUI types are source-specific).

## Two executables: daemon + UI client

ally-ally ships as two executables from one crate (a shared library
plus two binaries; `cargo build --release` builds all three). They are
versioned, zipped and updated together — never mix versions.

```
ally-ally-daemon.exe   resident background daemon, no window
├── OEM button listener (HID input reports: Command Center,
│   Armoury Crate, back paddles) → user-bound actions (unbound by
│   default; the buttons keep their ASUS/Game Bar behaviour until
│   the user customises them)
├── re-apply TDP / fan curves / controller config / battery limit
│   after sleep, AC plug/unplug, and at startup
├── controller Auto mode (gamepad in fullscreen apps, desktop otherwise)
├── sensor polling (temps, fans, battery) for UI + widget state
└── local IPC server (named pipe \\.\pipe\LOCAL\ally-ally,
    newline JSON; see src/ipc.rs) serving both clients below

ally-ally.exe          fullscreen GPUI settings UI (client)
├── opened on launch (Start Menu / library / installer), not from a
│   hardware button; ensures the daemon is running, spawning
│   ally-ally-daemon.exe from its own folder if it isn't
├── polls the daemon for state and sends setting changes through it;
│   owns no hardware, OEM buttons or re-apply loops itself
├── B or closing the window exits the UI only — the daemon, bindings
│   and widget keep working
├── System → Quit stops the daemon and the UI (the only full quit)
└── D-pad/stick + A/B/LB/RB navigation, keyboard + mouse fallback

Xbox Game Bar widget   companion package, gamebar-widget/
└── quick settings in Game Bar: performance mode/TDP, refresh rate,
    controller mode, battery limit — C# classic UWP XAML (the only
    thing Game Bar hosts), talking to the daemon over the same named
    pipe, with the protocol unchanged by the split. Self-signed MSIX,
    sideloaded; installer can claim the FSE OEM-widget registry slot
    (backing up ASUS's value).
```

This shape is forced by the hardware: OEM-button bindings and TDP
settings are volatile (firmware forgets them across sleep/reboot), so
something has to stay resident to own the buttons and re-apply state.
G-Helper solves it with a tray app. ally-ally originally solved it with
a hidden fullscreen app; splitting the resident half into
`ally-ally-daemon.exe` means the UI can exit completely (B / close)
without taking bindings, re-apply or the widget down with it, and the
daemon can autostart with no window ever opening.

### Startup, autostart, quit

- **Autostart registers the daemon**: the per-user Run key points at
  `ally-ally-daemon.exe --background` (`--background` is accepted as a
  no-op; the daemon has no window to hide). The Start Menu shortcut
  points at the UI, which spawns the daemon on open if autostart is
  off or the daemon was quit.
- **FSE startup hint**: in Xbox Full Screen Experience, Windows may
  defer Run-key startup apps until the desktop is visited. If the
  daemon doesn't come up at sign-in under FSE, also set ally-ally to
  "Start at log in" in Windows Settings > Apps > Startup. (The UI's
  System page carries the same hint next to the autostart toggle.)
- **Quit semantics**: B / window close = UI exits, daemon keeps
  running. System → Quit = daemon stops, then the UI exits. There is
  no tray icon and no hidden window to resurrect.
- **Updating**: stop both processes before replacing either exe (a
  running daemon locks its exe and would keep serving the old
  version). The installer does this automatically for copies running
  from the install dir; see `installer/README.md`.

### Flags

- UI (`ally-ally.exe`): `--mock` — simulated Ally X, full UI on any
  machine (also the default off Windows); spawns the daemon with
  `--mock` so both halves simulate the same device.
- Daemon (`ally-ally-daemon.exe`): `--mock` (simulated Ally X),
  `--check-updates` (print update assessment and exit),
  `--background` (no-op, kept for the autostart entry).

### Logs

| Component | Log |
|---|---|
| UI | `%LOCALAPPDATA%\ally-ally\logs\ally-ally-YYYY-MM-DD.log` |
| Daemon | `%LOCALAPPDATA%\ally-ally\logs\ally-ally-daemon-YYYY-MM-DD.log` |
| Game Bar widget | `widget.log` in the widget package's LocalState folder |
| Installer | `%LOCALAPPDATA%\ally-ally\logs\installer-YYYY-MM-DD.log` |

## Transports

There is no single ASUS API. Four transports, all owned by the daemon
(the UI reaches hardware only through it), mirrored in the code layout:

| Concern | Transport | Code |
|---|---|---|
| Perf mode, TDP (SPL/sPPT/fPPT), fan curves, battery limit, APU VRAM, temps/fans | ASUS ATKACPI driver (`\\.\ATKACPI`, IOCTL `0x0022240C`, DEVS/DSTS) | `asus.rs` constants/builders, `hw/windows.rs` |
| Controller mode, button bindings (primary + paddle-secondary), deadzones, vibration, turbo, stick-ring RGB, OEM button events | USB HID feature/input reports to the controller MCU (VID `0x0B05`, PID `0x1ABE` Ally / `0x1B4C` Ally X, reports `0x5A`/`0x5D`) | `asus.rs` report builders, `hw/windows.rs` |
| Refresh rate, resolution | Win32 display APIs (`EnumDisplaySettingsEx`/`ChangeDisplaySettingsEx`); selectors use the enumerated mode list | `hw/windows.rs` |
| Driver/BIOS update catalogue | ASUS public support API (`rog.asus.com/support/webapi`) + local driver inventory (SetupAPI) | `updates.rs`, `hw/windows.rs` |

Armoury Crate is not required, but the **ASUS System Control Interface
driver must stay installed** — it provides ATKACPI. To own the OEM buttons,
the Armoury Crate services must be stopped (System page; needs admin);
ally-ally mirrors G-Helper's service list.

## Code layout

One crate: a shared library plus two thin binary entry points.

```
src/ (library)
├── model.rs      settings, profiles, bindings, OEM actions (serde config)
├── config.rs     %APPDATA%\ally-ally\config.json load/save
├── asus.rs       ACPI IDs, HID report builders, binding tables (pure, tested)
├── updates.rs    ASUS catalogue fetch/parse, version compare, assessment
├── input.rs      NavEvent, key-repeat tracker, Ally X report parser
├── actions.rs    OEM action execution (internal + OS)
├── app_state.rs  shared state, apply-all, auto controller resolution
├── ipc.rs        named-pipe protocol: daemon server, UI/widget clients
├── log.rs        per-component daily log files (see Logs above)
├── hw/
│   ├── mod.rs    Hardware trait
│   ├── mock.rs   simulated Ally X for dev (`--mock`, non-Windows)
│   └── windows.rs ATKACPI + HID + Win32 + XInput poller + OS actions
└── ui.rs         GPUI fullscreen UI (client; polls the daemon)

binaries
├── ally-ally.exe         UI entry point: flags, ensure/spawn daemon,
│                         run the GPUI client
└── ally-ally-daemon.exe  daemon entry point: flags
                          (--mock/--check-updates/--background),
                          startup apply, OEM/IPC/sensor/re-apply loops
```

Everything protocol-shaped is pure byte construction in `asus.rs` /
`updates.rs` / `input.rs` with unit tests, so the risky-to-get-wrong
parts are verifiable off-device. The Windows backend is the only place
that touches OS APIs; the mock backend implements the same trait so
the full UI + daemon pair runs on any dev machine (`ally-ally.exe
--mock` spawns `ally-ally-daemon.exe --mock`).

## Design choices worth knowing

- **The daemon is the only hardware owner.** OEM listener, IPC server,
  sensor polling and re-apply loops live in `ally-ally-daemon.exe`;
  the UI is a polling client and the widget protocol is unchanged, so
  closing the UI (B / window close) cannot drop bindings or widget
  state. Only System → Quit stops the daemon.
- **Startup preserves the current display mode.** The daemon does not apply
  saved resolution or refresh settings during initial startup. Explicit
  display edits still apply immediately, and configured modes are re-applied
  after resume or power-source changes. The selectors start from the active
  Windows mode and offer only enumerated resolutions and refresh rates, plus
  the Auto refresh policy.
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
