# ally-ally installer

A bare-exe bootstrapper with controller support (D-pad + A/B, same feel
as the app; keyboard/mouse fallback). It is a standalone crate — **not**
a workspace member of the main app — and doubles as the uninstaller.

Flow: welcome + legal disclaimer (scrollable) → options (Game Bar
widget, default on; start with Windows, default off) → progress → done
(A launches ally-ally). The app installs per-user to
`%LOCALAPPDATA%\Programs\ally-ally` with a Start Menu shortcut and a
per-user uninstall entry (`HKCU\...\Uninstall\ally-ally`); no admin
rights are needed for the app itself. The widget step is the only
elevated part (certificate trust for the sideloaded MSIX); declining
the UAC prompt skips the widget, it does not fail the install.

ally-ally is two executables, and the installer treats them differently
on purpose:

- **`ally-ally.exe`** — the fullscreen UI client. The Start Menu
  shortcut and launch-after-install (A on the done page) point at it;
  opening it ensures/spawns the daemon itself.
- **`ally-ally-daemon.exe`** — the resident background daemon (no
  window; owns the OEM buttons, IPC, sensors and settings re-apply).
  The "start with Windows" option registers **the daemon** in the
  per-user Run key (`"<dir>\ally-ally-daemon.exe" --background`), so
  bindings and the Game Bar widget work from sign-in with no window.
  B / closing the UI exits the UI only; the daemon is quit from the
  UI's System page (Quit stops both).

Before overwriting an existing install, the installer force-stops both
`ally-ally.exe` and `ally-ally-daemon.exe` processes running from the
install dir (copies running from elsewhere are left alone), so neither
exe is locked mid-update.

The installer copies itself into the install dir as `uninstall.exe`
(`UninstallString = "<dir>\uninstall.exe --uninstall"`). Uninstall
stops both the UI and the daemon, then removes both exes (the whole
install dir), the shortcut, the startup (Run key) entry, the ARP
entry, and the widget package; it leaves settings
(`%APPDATA%\ally-ally`), logs, and the widget signing certificate, and
says so in the UI.

Logs: `%LOCALAPPDATA%\ally-ally\logs\installer-YYYY-MM-DD.log`.

## Release layout the installer expects

The installer pins a version (`VERSION` in `src/release.rs`, currently
`0.1.0`) and downloads from:

```
https://github.com/jonosellier/ally-ally/releases/download/v{VERSION}/
    ally-ally-win-x64.zip
    ally-ally-gamebar-widget.zip
    SHA256SUMS.txt
```

- **`ally-ally-win-x64.zip`** — **both** `ally-ally.exe` (UI) and
  `ally-ally-daemon.exe` (daemon) at the zip root (plus any future
  sibling files; they extract into the install dir as-is). The
  installer checks both exes are present after extraction and fails
  the install if either is missing — the two halves are versioned and
  shipped together, never mixed.
- **`ally-ally-gamebar-widget.zip`** — the widget artifact contents at
  the zip root: `Install.ps1`, `Uninstall.ps1`, the `.msix`/`.appx`,
  `ally-ally.cer`, and `Dependencies/` if present. The installer
  extracts it to a temp dir and runs `Install.ps1` elevated with
  `-NoElevate` (the script must not re-elevate; the installer already
  did, so it can see the UAC decline and the exit code).
- **`SHA256SUMS.txt`** — standard `sha256sum` format, one
  `<sha256>  <filename>` line per zip. Every zip is verified against
  it before extraction; a missing entry or mismatch aborts loudly.

Testing overrides: `ALLY_ALLY_RELEASE_BASE_URL=<url>` replaces the
download base; `--offline-dir <path>` reads the three files from a
local directory instead of downloading. Off Windows, installs are
mocked (simulated steps, no downloads) unless `--offline-dir` is
given, in which case fetch/verify/extract really run into a mock
install dir under `~/.local/share/ally-ally-installer-mock/`.

## CI jobs to add / update

The GitHub integration cannot push workflow files, so make these
changes to `.github/workflows/ci.yml` manually.

The main app is a library plus two binaries, so a plain
`cargo build --release` in the repo root builds the lib and **both**
bins (`ally-ally.exe` + `ally-ally-daemon.exe`). The existing
`windows` job's build step therefore needs no change, but its artifact
upload must include both exes:

```yaml
      - name: Build release (lib + UI + daemon)
        run: cargo build --release
      - name: Upload ally-ally.exe + ally-ally-daemon.exe
        uses: actions/upload-artifact@v4
        with:
          name: ally-ally-windows-x64
          path: |
            target/release/ally-ally.exe
            target/release/ally-ally-daemon.exe
```

And add this installer job alongside `windows`, `linux`,
`gamebar-widget`:

```yaml
  installer:
    name: Installer build + test
    runs-on: windows-latest
    steps:
      - uses: actions/checkout@v4
      - name: Install Rust (stable, MSVC)
        uses: dtolnay/rust-toolchain@stable
        with:
          components: clippy, rustfmt
      - name: Cache cargo
        uses: Swatinem/rust-cache@v2
        with:
          workspaces: installer
      - name: Test
        working-directory: installer
        run: cargo test
      - name: Build release
        working-directory: installer
        run: cargo build --release
      - name: Upload ally-ally-installer.exe
        uses: actions/upload-artifact@v4
        with:
          name: ally-ally-installer-windows-x64
          path: installer/target/release/ally-ally-installer.exe
```

## Release packaging

For a release `vX.Y.Z` (bump `VERSION` in `src/release.rs` and the
crate version first, rebuild the installer):

1. Build the app (`cargo build --release` — builds the lib and both
   bins) and zip **both exes at the root**: `ally-ally-win-x64.zip`
   containing `ally-ally.exe` and `ally-ally-daemon.exe`, e.g.

   ```powershell
   Compress-Archive -Path target\release\ally-ally.exe, target\release\ally-ally-daemon.exe `
     -DestinationPath ally-ally-win-x64.zip
   ```
2. Build the widget package (existing `gamebar-widget` CI job) and zip
   the staged artifact **contents** (not the folder) as
   `ally-ally-gamebar-widget.zip` — `Install.ps1` at the zip root.
3. Generate checksums over both zips:

   ```powershell
   Get-FileHash ally-ally-win-x64.zip, ally-ally-gamebar-widget.zip -Algorithm SHA256 |
     ForEach-Object { "$($_.Hash.ToLower())  $(Split-Path $_.Path -Leaf)" } |
     Set-Content SHA256SUMS.txt -Encoding ascii
   ```

4. Create the GitHub release `vX.Y.Z` and upload all three assets plus
   `ally-ally-installer.exe` (the bare bootstrapper users download).

Note: the installer is unsigned, so SmartScreen will warn on first run
until/unless a code-signing certificate is added.

## Updating an existing install

Running a newer installer over an existing install is the supported
update path: it stops both the UI and the daemon (when running from
the install dir) before replacing files, then re-applies the shortcut,
autostart and widget choices you pick.

For a manual update (replacing files yourself), stop **both**
processes first — a resident daemon locks `ally-ally-daemon.exe` and
keeps owning the OEM buttons with the old version — and replace both
exes together; never mix UI and daemon versions:

```powershell
# Either quit cleanly (UI System page → Quit stops UI + daemon), or:
Stop-Process -Name ally-ally, ally-ally-daemon -Force -ErrorAction SilentlyContinue
# …then replace ally-ally.exe AND ally-ally-daemon.exe, and relaunch
# the UI (it spawns the new daemon) or sign in again for autostart.
```
