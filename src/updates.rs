//! ASUS software/driver/BIOS update checking, using the same public support
//! API G-Helper uses. Check-and-link only: we open the official download
//! URL, we never silently install anything.
//!
//! Endpoints (model = RC71L / RC72LA):
//!   BIOS:    https://rog.asus.com/support/webapi/product/GetPDBIOS?website=global&model={m}&cpu={m}&systemCode=rog
//!   Drivers: https://rog.asus.com/support/webapi/product/GetPDDrivers?website=global&model={m}&cpu={m}&osid=52&systemCode=rog
//! (`osid=52` = Windows 11 64-bit.) If `Result.Obj` comes back empty, ASUS
//! sometimes needs a random `&tag=` cache-buster; G-Helper retries that way
//! and so do we.

use anyhow::{Context, Result};
use serde::Deserialize;

#[derive(Debug, Clone, PartialEq)]
pub struct AsusUpdate {
    pub category: String,
    pub title: String,
    pub version: String,
    pub release_date: String,
    pub download_url: String,
    pub hardware_ids: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct InstalledDriver {
    pub name: String,
    pub version: String,
    pub hardware_ids: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UpdateStatus {
    /// A newer version than installed exists.
    Newer,
    UpToDate,
    /// Can't determine the installed version (common for ASUS packages
    /// with no hardware ID). Shown grey, never claimed as up to date.
    Unknown,
}

#[derive(Debug, Clone, PartialEq)]
pub struct AssessedUpdate {
    pub update: AsusUpdate,
    pub installed_version: Option<String>,
    pub status: UpdateStatus,
}

// --- ASUS API response shape (only the fields we consume) ---

#[derive(Deserialize)]
struct ApiResponse {
    #[serde(rename = "Result")]
    result: Option<ApiResult>,
}

#[derive(Deserialize)]
struct ApiResult {
    #[serde(rename = "Obj")]
    obj: Option<Vec<ApiCategory>>,
}

#[derive(Deserialize)]
struct ApiCategory {
    #[serde(rename = "Name")]
    name: Option<String>,
    #[serde(rename = "Files")]
    files: Option<Vec<ApiFile>>,
}

#[derive(Deserialize)]
struct ApiFile {
    #[serde(rename = "Title")]
    title: Option<String>,
    #[serde(rename = "Version")]
    version: Option<String>,
    #[serde(rename = "ReleaseDate")]
    release_date: Option<String>,
    #[serde(rename = "DownloadUrl")]
    download_url: Option<ApiDownloadUrl>,
    #[serde(rename = "HardwareInfoList")]
    hardware_info: Option<Vec<ApiHardwareInfo>>,
}

#[derive(Deserialize)]
struct ApiDownloadUrl {
    #[serde(rename = "Global")]
    global: Option<String>,
}

#[derive(Deserialize)]
struct ApiHardwareInfo {
    hardwareid: Option<String>,
}

/// Titles we never surface: ally-ally replaces Armoury Crate, and MyASUS is
/// the thing whose update agent we may have stopped.
const SKIP_TITLES: &[&str] = &[
    "armoury crate",
    "myasus",
    "asus giftbox",
    "asus registration",
    // Same BIOS as "BIOS Update for Windows", packaged for EZ Flash.
    "ez flash",
];

pub fn parse_asus_response(json: &str) -> Result<Vec<AsusUpdate>> {
    let resp: ApiResponse = serde_json::from_str(json).context("parsing ASUS API response")?;
    let mut out = Vec::new();
    let categories = resp.result.and_then(|r| r.obj).unwrap_or_default();
    for cat in categories {
        let category = cat.name.unwrap_or_default();
        let mut last_title = String::new();
        for file in cat.files.unwrap_or_default() {
            let title = file.title.unwrap_or_default().trim().to_string();
            if title.is_empty() {
                continue;
            }
            // ASUS lists newest first and repeats titles for older builds;
            // keep only the first of each consecutive run.
            if title == last_title {
                continue;
            }
            last_title = title.clone();
            let lower = title.to_ascii_lowercase();
            if SKIP_TITLES.iter().any(|s| lower.contains(s)) {
                continue;
            }
            let version = file
                .version
                .unwrap_or_default()
                .trim()
                .trim_start_matches(['V', 'v'])
                .to_string();
            let hardware_ids = file
                .hardware_info
                .unwrap_or_default()
                .into_iter()
                .filter_map(|h| h.hardwareid)
                .map(|id| strip_rev(&id))
                .collect();
            out.push(AsusUpdate {
                category: category.clone(),
                title,
                version,
                release_date: file.release_date.unwrap_or_default(),
                download_url: file.download_url.and_then(|d| d.global).unwrap_or_default(),
                hardware_ids,
            });
        }
    }
    Ok(out)
}

fn strip_rev(hardware_id: &str) -> String {
    match hardware_id.to_ascii_uppercase().find("&REV_") {
        Some(i) => hardware_id[..i].to_string(),
        None => hardware_id.to_string(),
    }
}

fn fetch_json(url: &str) -> Result<String> {
    // proxy-from-env feature: honours HTTPS_PROXY etc. when set.
    let resp = ureq::get(url)
        .set("User-Agent", "ally-ally")
        .call()
        .with_context(|| format!("GET {url}"))?;
    resp.into_string().context("reading ASUS API body")
}

fn fetch_category(url: &str) -> Result<Vec<AsusUpdate>> {
    let first = parse_asus_response(&fetch_json(url)?)?;
    if !first.is_empty() {
        return Ok(first);
    }
    // Empty result: retry once with ASUS's cache-buster tag.
    let tag = 10
        + (std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.subsec_nanos() % 89)
            .unwrap_or(0));
    parse_asus_response(&fetch_json(&format!("{url}&tag={tag}"))?)
}

/// Fetch BIOS + driver catalogues for a model code (`RC71L` / `RC72LA`).
/// Blocking; call from a background thread.
pub fn fetch_updates(model_code: &str) -> Result<Vec<AsusUpdate>> {
    let bios_url = format!(
        "https://rog.asus.com/support/webapi/product/GetPDBIOS?website=global&model={model_code}&cpu={model_code}&systemCode=rog"
    );
    let drivers_url = format!(
        "https://rog.asus.com/support/webapi/product/GetPDDrivers?website=global&model={model_code}&cpu={model_code}&osid=52&systemCode=rog"
    );
    let mut all = fetch_category(&bios_url).context("fetching BIOS list")?;
    all.extend(fetch_category(&drivers_url).context("fetching driver list")?);
    Ok(all)
}

/// Compare dotted versions numerically component by component.
/// Returns `None` if either side has a non-numeric component we can't
/// interpret (caller should report Unknown, not UpToDate).
pub fn compare_versions(a: &str, b: &str) -> Option<std::cmp::Ordering> {
    let parse = |s: &str| -> Option<Vec<u64>> {
        s.trim()
            .trim_start_matches(['V', 'v'])
            .split(['.', '-', '_'])
            .map(|part| {
                let digits: String = part.chars().take_while(|c| c.is_ascii_digit()).collect();
                if digits.is_empty() {
                    None
                } else {
                    digits.parse().ok()
                }
            })
            .collect()
    };
    let (a, b) = (parse(a)?, parse(b)?);
    for i in 0..a.len().max(b.len()) {
        let (x, y) = (
            a.get(i).copied().unwrap_or(0),
            b.get(i).copied().unwrap_or(0),
        );
        match x.cmp(&y) {
            std::cmp::Ordering::Equal => continue,
            other => return Some(other),
        }
    }
    Some(std::cmp::Ordering::Equal)
}

/// Assess each catalogue entry against what's installed.
///
/// - BIOS entries: integer compare against the SMBIOS BIOS version suffix
///   (e.g. installed `RC72LA.342` vs catalogue `343`).
/// - MCU firmware: compare against the registry MCU version's last component.
/// - Drivers: match by hardware ID (substring, case-insensitive) against
///   the installed-driver inventory; no match = Unknown.
pub fn assess(
    updates: Vec<AsusUpdate>,
    bios_version: &str,
    mcu_version: Option<&str>,
    installed: &[InstalledDriver],
) -> Vec<AssessedUpdate> {
    updates
        .into_iter()
        .map(|update| {
            let title_lower = update.title.to_ascii_lowercase();
            let category_lower = update.category.to_ascii_lowercase();
            let (installed_version, status) =
                if category_lower.contains("bios") || title_lower.contains("bios") {
                    let installed = bios_version
                        .rsplit('.')
                        .next()
                        .unwrap_or(bios_version)
                        .to_string();
                    let status = match compare_versions(&update.version, &installed) {
                        Some(std::cmp::Ordering::Greater) => UpdateStatus::Newer,
                        Some(_) => UpdateStatus::UpToDate,
                        None => UpdateStatus::Unknown,
                    };
                    (Some(installed), status)
                } else if title_lower.contains("mcu") {
                    match mcu_version {
                        Some(mcu) => {
                            let installed = mcu.rsplit('.').next().unwrap_or(mcu).to_string();
                            let status = match compare_versions(&update.version, &installed) {
                                Some(std::cmp::Ordering::Greater) => UpdateStatus::Newer,
                                Some(_) => UpdateStatus::UpToDate,
                                None => UpdateStatus::Unknown,
                            };
                            (Some(installed), status)
                        }
                        None => (None, UpdateStatus::Unknown),
                    }
                } else {
                    match match_installed(&update, installed) {
                        Some(driver) => {
                            let status = match compare_versions(&update.version, &driver.version) {
                                Some(std::cmp::Ordering::Greater) => UpdateStatus::Newer,
                                Some(_) => UpdateStatus::UpToDate,
                                None => UpdateStatus::Unknown,
                            };
                            (Some(driver.version.clone()), status)
                        }
                        None => (None, UpdateStatus::Unknown),
                    }
                };
            AssessedUpdate {
                update,
                installed_version,
                status,
            }
        })
        .collect()
}

fn match_installed<'a>(
    update: &AsusUpdate,
    installed: &'a [InstalledDriver],
) -> Option<&'a InstalledDriver> {
    if update.hardware_ids.is_empty() {
        return None;
    }
    let wanted: Vec<String> = update
        .hardware_ids
        .iter()
        .map(|id| id.to_ascii_uppercase())
        .collect();
    installed
        .iter()
        .filter(|driver| {
            driver.hardware_ids.iter().any(|have| {
                let have = have.to_ascii_uppercase();
                wanted
                    .iter()
                    .any(|want| have.contains(want) || want.contains(&have))
            })
        })
        // Prefer the highest installed version among matches (extension
        // drivers etc. can produce several).
        .max_by(|a, b| {
            compare_versions(&a.version, &b.version).unwrap_or(std::cmp::Ordering::Equal)
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = r#"{
      "Result": { "Obj": [
        { "Name": "BIOS", "Files": [
          { "Title": "BIOS Update for Windows", "Version": "343", "ReleaseDate": "2026/01/01",
            "DownloadUrl": { "Global": "https://example.com/bios343.zip" }, "HardwareInfoList": [] },
          { "Title": "BIOS Update for Windows", "Version": "342", "ReleaseDate": "2025/01/01",
            "DownloadUrl": { "Global": "https://example.com/bios342.zip" }, "HardwareInfoList": [] }
        ]},
        { "Name": "Graphics", "Files": [
          { "Title": "AMD Graphics Driver", "Version": "V32.0.1", "ReleaseDate": "2026/02/01",
            "DownloadUrl": { "Global": "https://example.com/amd.zip" },
            "HardwareInfoList": [ { "hardwareid": "PCI\\VEN_1002&DEV_15BF&REV_C1" } ] },
          { "Title": "Armoury Crate", "Version": "1.0", "ReleaseDate": "",
            "DownloadUrl": { "Global": "https://example.com/ac.zip" }, "HardwareInfoList": [] }
        ]}
      ]}
    }"#;

    #[test]
    fn parse_and_filter() {
        let updates = parse_asus_response(SAMPLE).unwrap();
        assert_eq!(updates.len(), 2);
        assert_eq!(updates[0].version, "343");
        assert_eq!(updates[1].version, "32.0.1");
        assert_eq!(updates[1].hardware_ids, vec![r"PCI\VEN_1002&DEV_15BF"]);
    }

    #[test]
    fn assess_bios_and_driver() {
        let updates = parse_asus_response(SAMPLE).unwrap();
        let installed = vec![InstalledDriver {
            name: "AMD Radeon".into(),
            version: "31.0.9".into(),
            hardware_ids: vec![r"PCI\VEN_1002&DEV_15BF&SUBSYS_1234".into()],
        }];
        let assessed = assess(updates, "RC72LA.342", None, &installed);
        assert_eq!(assessed[0].status, UpdateStatus::Newer);
        assert_eq!(assessed[0].installed_version.as_deref(), Some("342"));
        assert_eq!(assessed[1].status, UpdateStatus::Newer);
    }

    #[test]
    fn version_compare() {
        use std::cmp::Ordering::*;
        assert_eq!(compare_versions("1.2.3", "1.2.2"), Some(Greater));
        assert_eq!(compare_versions("V2", "2.0.0"), Some(Equal));
        assert_eq!(compare_versions("beta", "1.0"), None);
    }
}
