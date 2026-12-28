//! Release layout: where the zips come from and how they are verified.
//!
//! The installer is a bare bootstrapper exe. It downloads two zips and a
//! checksum file from the pinned GitHub release:
//!
//! ```text
//! https://github.com/jonosellier/ally-ally/releases/download/v{VERSION}/
//!     ally-ally-win-x64.zip          (ally-ally.exe + ally-ally-daemon.exe
//!                                     at zip root)
//!     ally-ally-gamebar-widget.zip   (Install.ps1 + .msix + .cer at root)
//!     SHA256SUMS.txt                 ("<sha256>  <filename>" per line)
//! ```
//!
//! Every zip's SHA-256 is verified against SHA256SUMS.txt before it is
//! extracted; a mismatch aborts the install loudly.
//!
//! Overrides for testing: `ALLY_ALLY_RELEASE_BASE_URL` replaces the base
//! URL; `--offline-dir <path>` reads the same three files from a local
//! directory instead of downloading.

use anyhow::{Context, Result, bail};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::io::Read;
use std::path::PathBuf;

/// Pinned release this installer installs. Bump with each release and
/// rebuild the installer; never silently install "latest".
pub const VERSION: &str = "0.0.9";

pub const APP_ZIP: &str = "ally-ally-win-x64.zip";
pub const WIDGET_ZIP: &str = "ally-ally-gamebar-widget.zip";
pub const SUMS_FILE: &str = "SHA256SUMS.txt";

pub const BASE_URL_ENV: &str = "ALLY_ALLY_RELEASE_BASE_URL";

pub fn default_base_url() -> String {
    format!("https://github.com/jonosellier/ally-ally/releases/download/v{VERSION}")
}

/// Where release assets come from.
#[derive(Debug, Clone)]
pub enum Source {
    /// Download from this base URL (no trailing slash).
    Url(String),
    /// Read from a local directory (`--offline-dir`).
    OfflineDir(PathBuf),
}

impl Source {
    pub fn from_env_and_args(offline_dir: Option<PathBuf>) -> Source {
        if let Some(dir) = offline_dir {
            return Source::OfflineDir(dir);
        }
        let base = std::env::var(BASE_URL_ENV)
            .ok()
            .filter(|v| !v.trim().is_empty())
            .unwrap_or_else(default_base_url);
        Source::Url(base.trim_end_matches('/').to_string())
    }

    pub fn describe(&self) -> String {
        match self {
            Source::Url(base) => base.clone(),
            Source::OfflineDir(dir) => format!("offline dir {}", dir.display()),
        }
    }

    /// Fetch one asset, reporting download progress as 0.0..=1.0 when the
    /// size is known.
    pub fn fetch(&self, name: &str, mut on_progress: impl FnMut(f32)) -> Result<Vec<u8>> {
        match self {
            Source::OfflineDir(dir) => {
                let path = dir.join(name);
                let bytes =
                    std::fs::read(&path).with_context(|| format!("reading {}", path.display()))?;
                on_progress(1.0);
                Ok(bytes)
            }
            Source::Url(base) => {
                let url = format!("{base}/{name}");
                crate::log!("downloading {url}");
                let response = ureq::get(&url)
                    .call()
                    .with_context(|| format!("downloading {url}"))?;
                let total: Option<u64> = response
                    .header("Content-Length")
                    .and_then(|v| v.parse().ok());
                let mut reader = response.into_reader();
                let mut bytes = Vec::new();
                let mut chunk = [0u8; 64 * 1024];
                loop {
                    let n = reader
                        .read(&mut chunk)
                        .with_context(|| format!("downloading {url}"))?;
                    if n == 0 {
                        break;
                    }
                    bytes.extend_from_slice(&chunk[..n]);
                    if let Some(total) = total.filter(|t| *t > 0) {
                        on_progress((bytes.len() as f32 / total as f32).min(1.0));
                    }
                }
                on_progress(1.0);
                Ok(bytes)
            }
        }
    }
}

/// Parse a `SHA256SUMS.txt` in the usual `sha256sum` format:
/// `<64 hex chars><space><space-or-*><filename>` per line. Blank lines
/// and `#` comments are ignored; anything else malformed is an error â€”
/// a checksum file we cannot parse must not be treated as "no checks".
pub fn parse_sha256sums(text: &str) -> Result<HashMap<String, String>> {
    let mut sums = HashMap::new();
    for (i, line) in text.lines().enumerate() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let mut parts = line.splitn(2, char::is_whitespace);
        let hash = parts.next().unwrap_or("");
        let name = parts
            .next()
            .map(|rest| rest.trim_start_matches([' ', '*']).trim())
            .unwrap_or("");
        if hash.len() != 64 || !hash.chars().all(|c| c.is_ascii_hexdigit()) || name.is_empty() {
            bail!("malformed line {} in {SUMS_FILE}: {line:?}", i + 1);
        }
        // Filenames may carry a path prefix in some tooling; key by the
        // bare file name, which is what we look up.
        let bare = name.rsplit(['/', '\\']).next().unwrap_or(name);
        sums.insert(bare.to_string(), hash.to_ascii_lowercase());
    }
    if sums.is_empty() {
        bail!("{SUMS_FILE} contained no checksums");
    }
    Ok(sums)
}

pub fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    digest.iter().map(|b| format!("{b:02x}")).collect()
}

/// Verify `bytes` for asset `name` against the parsed sums. Missing entry
/// and mismatch are both hard failures.
pub fn verify_checksum(name: &str, bytes: &[u8], sums: &HashMap<String, String>) -> Result<()> {
    let expected = sums
        .get(name)
        .with_context(|| format!("{SUMS_FILE} has no entry for {name}; refusing to install it"))?;
    let actual = sha256_hex(bytes);
    if &actual != expected {
        bail!(
            "SHA-256 mismatch for {name}:\n  expected {expected}\n  actual   {actual}\n\
             The download is corrupt or tampered with; nothing was installed from it."
        );
    }
    crate::log!("checksum ok: {name} ({actual})");
    Ok(())
}

/// Per-user install directory: `%LOCALAPPDATA%\Programs\ally-ally` on
/// Windows. Off Windows (mock installs for development) it is a directory
/// under the local state dir; nothing there is a real install.
pub fn install_dir() -> PathBuf {
    if let Ok(local) = std::env::var("LOCALAPPDATA") {
        return PathBuf::from(local).join("Programs").join("ally-ally");
    }
    if let Ok(home) = std::env::var("HOME") {
        return PathBuf::from(home)
            .join(".local")
            .join("share")
            .join("ally-ally-installer-mock")
            .join("Programs")
            .join("ally-ally");
    }
    PathBuf::from("ally-ally")
}

/// The UI exe (`ally-ally.exe`) in the install dir â€” shortcut and
/// launch-after-install target. The daemon exe sits beside it; see
/// `install::daemon_exe_path`.
pub fn app_exe_path() -> PathBuf {
    install_dir().join("ally-ally.exe")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_sums_standard_format() {
        let text = "\
# ally-ally v0.1.0
aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa  ally-ally-win-x64.zip
BBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBB *ally-ally-gamebar-widget.zip

cccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccc  ./SHA256SUMS.txt
";
        let sums = parse_sha256sums(text).unwrap();
        assert_eq!(sums.len(), 3);
        assert_eq!(
            sums[APP_ZIP],
            "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"
        );
        // Uppercase hashes normalise; binary-mode '*' marker stripped.
        assert_eq!(
            sums[WIDGET_ZIP],
            "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb"
        );
        assert!(sums.contains_key(SUMS_FILE));
    }

    #[test]
    fn parse_sums_rejects_malformed() {
        assert!(parse_sha256sums("").is_err());
        assert!(parse_sha256sums("not-a-hash  file.zip").is_err());
        assert!(parse_sha256sums("abcd  file.zip").is_err());
        assert!(
            parse_sha256sums("aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa")
                .is_err()
        );
    }

    #[test]
    fn verify_checksum_ok_mismatch_missing() {
        let bytes = b"hello ally";
        let mut sums = HashMap::new();
        sums.insert(APP_ZIP.to_string(), sha256_hex(bytes));
        assert!(verify_checksum(APP_ZIP, bytes, &sums).is_ok());
        assert!(verify_checksum(APP_ZIP, b"tampered", &sums).is_err());
        assert!(verify_checksum(WIDGET_ZIP, bytes, &sums).is_err());
    }

    #[test]
    fn sha256_known_vector() {
        // SHA-256("") â€” well-known test vector.
        assert_eq!(
            sha256_hex(b""),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
    }

    #[test]
    fn install_dir_is_per_user_programs() {
        // Whatever the platform, the leaf is Programs/ally-ally and the
        // exe sits directly inside it.
        let dir = install_dir();
        assert!(dir.ends_with("Programs/ally-ally") || dir.ends_with(r"Programs\ally-ally"));
        assert_eq!(app_exe_path(), dir.join("ally-ally.exe"));
    }

    #[test]
    fn base_url_pins_version() {
        assert_eq!(
            default_base_url(),
            format!(
                "https://github.com/jonosellier/ally-ally/releases/download/v{VERSION}"
            )
        );
        let source = Source::from_env_and_args(Some(PathBuf::from("/tmp/x")));
        assert!(matches!(source, Source::OfflineDir(_)));
    }
}
