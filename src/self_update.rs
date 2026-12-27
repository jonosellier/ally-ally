//! ally-ally self-update: check GitHub for a newer release, download
//! its installer, verify it against the release SHA256SUMS, launch it
//! with --delete-after (installer removes its own exe when done), and
//! let the installer stop/replace/restart us as usual.

use anyhow::{Context, Result, bail};
use sha2::{Digest, Sha256};
use std::io::Read;
use std::path::PathBuf;

pub const CURRENT_VERSION: &str = env!("CARGO_PKG_VERSION");
const LATEST_API: &str =
    "https://api.github.com/repos/jonosellier/ally-ally/releases/latest";
const DOWNLOAD_BASE: &str = "https://github.com/jonosellier/ally-ally/releases/download";

fn parse_version(v: &str) -> Option<Vec<u64>> {
    v.trim()
        .trim_start_matches('v')
        .split('.')
        .map(|p| p.parse().ok())
        .collect()
}

pub fn is_newer(candidate: &str, current: &str) -> bool {
    match (parse_version(candidate), parse_version(current)) {
        (Some(a), Some(b)) => a > b,
        _ => false,
    }
}

/// Latest release version (without the v prefix), if newer than ours.
pub fn check_latest() -> Result<Option<String>> {
    let response: serde_json::Value = ureq::get(LATEST_API)
        .set("User-Agent", "ally-ally")
        .call()
        .context("checking GitHub for the latest ally-ally release")?
        .into_json()
        .context("parsing GitHub release response")?;
    let tag = response["tag_name"]
        .as_str()
        .context("release has no tag_name")?;
    let version = tag.trim_start_matches('v').to_string();
    Ok(is_newer(&version, CURRENT_VERSION).then_some(version))
}

fn download(url: &str) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    ureq::get(url)
        .set("User-Agent", "ally-ally")
        .call()
        .with_context(|| format!("downloading {url}"))?
        .into_reader()
        .read_to_end(&mut bytes)
        .with_context(|| format!("reading {url}"))?;
    Ok(bytes)
}

/// Download + verify the installer for `version`, launch it with
/// --delete-after, return its path. Caller should quit the UI; the
/// installer stops the daemon and relaunches the app when done.
pub fn download_and_launch_installer(version: &str) -> Result<PathBuf> {
    let base = format!("{DOWNLOAD_BASE}/v{version}");
    let sums = String::from_utf8(download(&format!("{base}/SHA256SUMS.txt"))?)
        .context("SHA256SUMS.txt is not UTF-8")?;
    let expected = sums
        .lines()
        .find_map(|line| {
            let mut parts = line.split_whitespace();
            let hash = parts.next()?;
            let name = parts.next()?;
            (name == "ally-ally-installer.exe").then(|| hash.to_lowercase())
        })
        .context("SHA256SUMS.txt has no ally-ally-installer.exe entry")?;

    let installer = download(&format!("{base}/ally-ally-installer.exe"))?;
    let actual = format!("{:x}", Sha256::digest(&installer));
    if actual != expected {
        bail!("installer checksum mismatch (expected {expected}, got {actual})");
    }

    let dir = std::env::temp_dir().join("ally-ally-update");
    std::fs::create_dir_all(&dir).context("creating update temp dir")?;
    let path = dir.join("ally-ally-installer.exe");
    std::fs::write(&path, &installer).context("writing downloaded installer")?;
    crate::log!(
        "self-update: installer v{version} verified, launching {}",
        path.display()
    );
    std::process::Command::new(&path)
        .arg("--delete-after")
        .spawn()
        .context("launching downloaded installer")?;
    Ok(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn version_compare() {
        assert!(is_newer("0.0.7", "0.0.6"));
        assert!(is_newer("v0.1.0", "0.0.9"));
        assert!(!is_newer("0.0.6", "0.0.6"));
        assert!(!is_newer("0.0.5", "0.0.6"));
        assert!(!is_newer("garbage", "0.0.6"));
    }
}
