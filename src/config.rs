//! Config file location and load/save. JSON, hand-editable, at
//! `%APPDATA%\ally-ally\config.json` on Windows and
//! `~/.config/ally-ally/config.json` elsewhere.

use crate::model::Settings;
use anyhow::{Context, Result};
use std::path::PathBuf;

pub fn config_dir() -> PathBuf {
    if let Ok(appdata) = std::env::var("APPDATA") {
        if !appdata.is_empty() {
            return PathBuf::from(appdata).join("ally-ally");
        }
    }
    if let Ok(xdg) = std::env::var("XDG_CONFIG_HOME") {
        if !xdg.is_empty() {
            return PathBuf::from(xdg).join("ally-ally");
        }
    }
    let home = std::env::var("HOME").unwrap_or_else(|_| ".".into());
    PathBuf::from(home).join(".config").join("ally-ally")
}

pub fn config_path() -> PathBuf {
    config_dir().join("config.json")
}

/// Load settings, falling back to defaults (with the bad file preserved as
/// `config.json.bak`) rather than refusing to start over a typo.
pub fn load() -> (Settings, Option<String>) {
    let path = config_path();
    match std::fs::read_to_string(&path) {
        Ok(text) => match serde_json::from_str::<Settings>(&text) {
            Ok(settings) => (settings, None),
            Err(e) => {
                let bak = path.with_extension("json.bak");
                let _ = std::fs::copy(&path, &bak);
                (
                    Settings::default(),
                    Some(format!(
                        "Config parse error ({e}); backed up to {} and using defaults",
                        bak.display()
                    )),
                )
            }
        },
        Err(_) => (Settings::default(), None),
    }
}

pub fn save(settings: &Settings) -> Result<()> {
    let dir = config_dir();
    std::fs::create_dir_all(&dir).with_context(|| format!("creating {}", dir.display()))?;
    let path = config_path();
    let tmp = path.with_extension("json.tmp");
    let text = serde_json::to_string_pretty(settings)?;
    std::fs::write(&tmp, text).with_context(|| format!("writing {}", tmp.display()))?;
    std::fs::rename(&tmp, &path).with_context(|| format!("renaming to {}", path.display()))?;
    Ok(())
}
