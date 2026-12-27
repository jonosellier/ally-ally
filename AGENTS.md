# Agent Guide

## Project scope

ally-ally is a controller-first Windows 11 control app for the ASUS ROG Ally
(RC71L) and ROG Ally X (RC72LA). Do not broaden hardware support to other ASUS
devices without an explicit request and verified device-specific evidence.

Read [README.md](README.md) for the product and build overview,
[docs/architecture.md](docs/architecture.md) for component boundaries, and
[docs/hardware-notes.md](docs/hardware-notes.md) before changing hardware
protocols. The latter distinguishes source-backed facts from assumptions that
still need on-device verification.

## Components and boundaries

- The root Rust crate builds a shared library and two binaries:
  - `ally-ally.exe` is the GPUI UI client.
  - `ally-ally-daemon.exe` is the resident process and the sole owner of
    hardware access, OEM-button handling, sensors, and settings re-application.
- The UI and daemon communicate through the local IPC protocol in `src/ipc.rs`.
  Keep request/response changes consistent with `src/client.rs` and the C#
  client in `gamebar-widget/DaemonClient.cs`.
- Implement hardware behavior through the `Hardware` trait in `src/hw/mod.rs`.
  Keep the mock backend in sync with the Windows backend so UI and daemon
  behavior can be exercised without an Ally.
- `installer/` is a standalone Rust crate, not a Cargo workspace member. Its
  release/version and package expectations are documented in
  [installer/README.md](installer/README.md).
- `gamebar-widget/` is a classic C# UWP package hosted by Xbox Game Bar. It
  cannot be built on Linux; see [docs/gamebar-widget.md](docs/gamebar-widget.md)
  for build, IPC, and installation details. Do not alter the manifest's
  documented proxy/stub interface identifiers without a verified reason.

## Change guidance

- Preserve the daemon/UI lifecycle: closing the UI must not stop the daemon;
  the System-page Quit action is the explicit full shutdown.
- Keep settings serialization, config loading/saving, IPC, and both clients
  consistent when changing persisted settings or protocol behavior.
- Hardware report layouts, ACPI values, and OS interactions are device- and
  firmware-specific. Prefer existing builders/helpers and tests; do not infer
  undocumented values or treat unverified notes as established behavior.
- Keep changes focused. Update the directly related documentation when
  behavior, commands, or supported workflows change.
- Do not commit signing certificates, private keys, or credentials. The widget
  package uses a self-signed certificate; build/install instructions are in
  `docs/gamebar-widget.md`.

## Build and test

Use the stable Rust toolchain from `rust-toolchain.toml` (edition 2024). GPUI is
pinned exactly in `Cargo.toml`; do not casually change that pin.

- Main app tests: `cargo test` from the repository root.
- Installer tests: `cargo test` from `installer/`.
- Main app release build: `cargo build --release` from the repository root.
  Windows release builds require the MSVC toolchain and Windows SDK.
- Format changed Rust code with `cargo fmt --all`; the installer is a separate
  crate, so format it from `installer/` with `cargo fmt`.
- The CI workflow is `.github/workflows/ci.yaml`. It covers main-app tests on
  Windows and Linux, installer tests/build, and the Windows Game Bar package.

Run the smallest relevant test/build command for a change, and report any
platform-specific validation that could not be performed.
