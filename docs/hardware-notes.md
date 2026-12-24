# ROG Ally / Ally X hardware notes

What the implementation rests on, and what still needs on-device
verification. Compiled Dec 2026 from G-Helper, Handheld Companion, hhd,
and the Linux `asus-wmi`/`hid-asus` drivers. Constants live in
`src/asus.rs`; this file is the provenance and the doubt.

## Verified from source

- **ATKACPI transport**: `\\.\ATKACPI`, IOCTL `0x0022240C`, buffer
  `[method u32][args_len u32][args]`, methods DEVS `0x53564544` /
  DSTS `0x53545344`. Scalar set success = first output i32 == 1. DSTS
  value = raw − `0x10000`; negative = unsupported (probe pattern).
- **ACPI device IDs**: perf mode `0x00120075` (0=Performance, 1=Turbo,
  2=Silent), SPL `0x001200A3`, sPPT `0x001200A0`, fPPT `0x001200C1`
  (watts), battery limit `0x00120057` (percent), fan curves
  `0x00110024/25` (16-byte payload: 8 temps + 8 percents), fan RPM
  `0x00110013/14` (low 16 bits × 100 RPM, >120 units invalid),
  APU VRAM `0x000600C1` (encoded table in `asus::apu_vram_value`).
- **Stock TDP**: Ally Silent/Performance/Turbo SPL 9/15/25 W (30 W Turbo
  on 65 W AC), boosts +5/+10 W. Ally X 13/17/25 W.
- **Controller HID**: VID `0x0B05`; Ally PID `0x1ABE`, Ally X `0x1B4C`.
  Config report `0x5A`, Aura `0x5D`. Wake = `[0x5A, "ASUS Tech.Inc."]`.
  Mode `[5A D1 01 01 mode]` (1=gamepad, 3=mouse). Bindings: 9 zones,
  50-byte report `[5A D1 02 zone 2C …]`, four 10-byte slots at offsets
  5/16/27/38 (L-primary, L-secondary, R-primary, R-secondary), slot
  layout `[type, gamepad, keyboard, media, mouse, chord_len, chord…]`.
  Zone 8 order is M2-then-M1. Deadzones `D1 04`/`D1 05`, vibration
  `D1 06`, turbo `D1 0F` (ms/50 per zone slot), flush `D1 0A 01`,
  Xbox-interface toggle `D1 0B`.
- **Binding code tables** (gamepad/keyboard/mouse/media/macro) and the
  per-mode defaults are G-Helper's `AllyControl.cs` tables. Keyboard
  codes are ASUS/PS2-like scan codes, not HID usages. F17=`0x28`,
  F18=`0x30` from Handheld Companion/hhd.
- **OEM button events** arrive as input reports `[0x5A, code]`:
  `0xA6` Command Center, `0x38` Armoury Crate click, `0xA7` Armoury
  hold, `0xA5` paddle (either), `0x00` release. Remapping them requires
  stopping the Armoury Crate services; ASUS says they aren't remappable
  in Armoury Crate SE itself.
- **ASUS services** to stop (G-Helper's Ally list) are in
  `asus::ASUS_SERVICES_*`. Keep the System Control Interface driver.
- **Update API**: `rog.asus.com/support/webapi/product/GetPDBIOS` and
  `GetPDDrivers` with `model=cpu=RC71L|RC72LA`, `osid=52`,
  `systemCode=rog`; retry with `&tag=` on empty. Response parsing and
  installed-version matching (BIOS integer, MCU registry, driver
  hardware-ID match) mirror G-Helper's `Updates.cs`.
- **Model detection**: DMI `ROG Ally RC71L_RC71L` / `ROG Ally X
  RC72LA_RC72LA`; BIOS `RC71L.<int>` / `RC72LA.<int>`.
- **Battery limit** resets to 100% on restart → re-apply at logon.
  Controller config is volatile and unreadable → track desired state,
  re-apply on boot/resume/reconnect.

## Inferred / conflicting — verify on hardware

1. HID transport for config writes: feature report (kernel, Handheld
   Companion) vs output report (G-Helper's HidSharp `WriteInput`).
   We try feature first, fall back to output. Report lengths/collections
   on Windows unverified.
2. Deadzone scale: G-Helper writes 0–100; Linux/hhd use ~0–64 (Ally) /
   0–96 (Ally X). We follow G-Helper.
3. CPU/GPU temp ACPI endpoints (`0x00120094/97`) scaling on Ally.
4. Battery-limit values other than 80/100 (UI allows 40–100, warns).
5. Perf mode 4 (Manual), panel overdrive `0x00050019`, boot sound
   `0x00130022`, status LED `0x000600C2` on Ally firmware — all
   probe-gated in code.
6. RGB speed byte mapping; Ally X gamepad report `0x0B` exact length
   and trigger order; rumble magnitude scale.
7. Whether Ally X presents an XInput pad with the ASUS driver installed
   (our nav poller is XInput + keyboard; HID nav parser exists in
   `input.rs` if needed).
8. Unelevated ATKACPI access (G-Helper runs mostly unelevated; service
   stopping and some registry writes need admin regardless).
9. Windows power overlay GUIDs and CPU-boost policy values.
10. `0xA5` paddle event semantics (press vs release pairing) and
    Command Center long-press (firmware emits Ctrl+Alt+Delete).
11. APU VRAM change reboot requirement (assumed yes).
12. Fan range endpoints (`0x00110022/23`) interaction with full curves.

## Deliberately out of scope

ASUS laptops, mice/keyboards, dGPU tuning (except via XG Mobile, also
out), ROG Xbox Ally (RC73) specifics, gyro (no G-Helper implementation
exists to mirror), GameVisual, per-game profiles.
