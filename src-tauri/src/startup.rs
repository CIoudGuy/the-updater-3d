//! Windows startup apps manager: reads HKCU/HKLM Run keys and Startup folders together with
//! Windows Task Manager's `StartupApproved` enabled state, and toggles entries safely without
//! deleting them (native Win32 registry APIs only, no CLI subprocesses).

use crate::uninstall::Hive;
use anyhow::{anyhow, bail, Result};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use winreg::enums::*;

const RUN_KEY: &str = r"SOFTWARE\Microsoft\Windows\CurrentVersion\Run";
const RUN32_KEY: &str = r"SOFTWARE\WOW6432Node\Microsoft\Windows\CurrentVersion\Run";
const APPROVED_RUN: &str = r"SOFTWARE\Microsoft\Windows\CurrentVersion\Explorer\StartupApproved\Run";
const APPROVED_RUN32: &str = r"SOFTWARE\Microsoft\Windows\CurrentVersion\Explorer\StartupApproved\Run32";
const APPROVED_FOLDER: &str = r"SOFTWARE\Microsoft\Windows\CurrentVersion\Explorer\StartupApproved\StartupFolder";

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct StartupItem {
    /// Stable identifier encoding where the entry lives and its exact value/file name.
    pub id: String,
    pub name: String,
    pub command: String,
    pub exe: Option<String>,
    pub publisher: Option<String>,
    /// "This user" or "All users"
    pub scope: String,
    /// "Registry" or "Startup folder"
    pub location: String,
    pub enabled: bool,
    pub elevated: bool,
    pub is_self: bool,
}

/// Windows Task Manager encodes startup approval as a 12-byte binary value under
/// `Explorer\StartupApproved\*`. Byte 0 bit 0 == 0 (e.g. 0x02, 0x06) means enabled;
/// bit 0 == 1 (e.g. 0x03, 0x07) means disabled. Missing means enabled.
pub fn is_approved_enabled(bytes: Option<&[u8]>) -> bool {
    match bytes {
        Some(b) if !b.is_empty() => (b[0] & 1) == 0,
        _ => true,
    }
}

/// Build the 12-byte `StartupApproved` value matching Windows Task Manager's format.
pub fn approved_bytes(enabled: bool) -> [u8; 12] {
    if enabled {
        [0x02, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]
    } else {
        let mut out = [0u8; 12];
        out[0] = 0x03;
        // Windows FILETIME (100-ns ticks since 1601-01-01) when disabled.
        let unix_secs = chrono::Utc::now().timestamp().max(0) as u64;
        let filetime = (unix_secs + 11_644_473_600) * 10_000_000;
        out[4..12].copy_from_slice(&filetime.to_le_bytes());
        out
    }
}

fn read_approved(hive: Hive, subkey: &str, name: &str) -> Option<Vec<u8>> {
    let k = crate::uninstall::open(hive, subkey)?;
    k.get_raw_value(name).ok().map(|v| v.bytes.into_owned())
}

fn is_self_entry(name: &str, exe: Option<&Path>) -> bool {
    if name.eq_ignore_ascii_case("The Updater 3D") || name.eq_ignore_ascii_case("app.theupdater3d") {
        return true;
    }
    let me = std::env::current_exe().ok();
    match (exe, me.as_deref()) {
        (Some(a), Some(b)) => crate::winutil::same_path(a, b),
        _ => false,
    }
}

fn publisher_of(exe: Option<&Path>) -> Option<String> {
    let p = exe.filter(|p| p.is_file())?;
    let vt = crate::winutil::version_text(p)?;
    let c = vt.company.trim();
    (!c.is_empty()).then(|| c.to_string())
}

fn read_run_key(hive: Hive, run_sub: &str, approved_sub: &str, prefix: &str, scope: &str, elevated: bool, out: &mut Vec<StartupItem>) {
    let Some(k) = crate::uninstall::open(hive, run_sub) else { return };
    for entry in k.enum_values().flatten() {
        let (name, val) = entry;
        if name.trim().is_empty() {
            continue;
        }
        let command = match val.vtype {
            RegType::REG_SZ | RegType::REG_EXPAND_SZ => {
                let u16s: Vec<u16> = val.bytes.as_chunks::<2>().0.iter().map(|c| u16::from_le_bytes(*c)).collect();
                let mut s = String::from_utf16_lossy(&u16s);
                while s.ends_with('\0') {
                    s.pop();
                }
                s
            }
            _ => continue,
        };
        if command.trim().is_empty() {
            continue;
        }
        let exe_path = crate::uninstall::program_of(&command);
        let enabled = is_approved_enabled(read_approved(hive, approved_sub, &name).as_deref());
        let is_self = is_self_entry(&name, exe_path.as_deref());
        let publisher = publisher_of(exe_path.as_deref());
        out.push(StartupItem {
            id: format!("{prefix}:{name}"),
            name,
            command,
            exe: exe_path.map(|p| p.display().to_string()),
            publisher,
            scope: scope.into(),
            location: "Registry".into(),
            enabled,
            elevated,
            is_self,
        });
    }
}

fn read_startup_folder(dir: &Path, hive: Hive, prefix: &str, scope: &str, elevated: bool, out: &mut Vec<StartupItem>) {
    let Ok(rd) = std::fs::read_dir(dir) else { return };
    for e in rd.flatten() {
        let p = e.path();
        if !p.is_file() {
            continue;
        }
        let file_name = e.file_name().to_string_lossy().to_string();
        if file_name.eq_ignore_ascii_case("desktop.ini") {
            continue;
        }
        let display = p.file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_else(|| file_name.clone());
        let target = if p.extension().is_some_and(|x| x.eq_ignore_ascii_case("lnk")) {
            crate::sources::locate::shortcut_target(&p)
        } else {
            Some(p.clone())
        };
        let command = target.as_ref().map(|t| t.display().to_string()).unwrap_or_else(|| p.display().to_string());
        let enabled = is_approved_enabled(read_approved(hive, APPROVED_FOLDER, &file_name).as_deref());
        let is_self = is_self_entry(&display, target.as_deref());
        let publisher = publisher_of(target.as_deref());
        out.push(StartupItem {
            id: format!("{prefix}:{file_name}"),
            name: display,
            command,
            exe: target.map(|t| t.display().to_string()),
            publisher,
            scope: scope.into(),
            location: "Startup folder".into(),
            enabled,
            elevated,
            is_self,
        });
    }
}

/// List every startup program configured for this user and all users.
pub fn list() -> Vec<StartupItem> {
    let mut out = Vec::new();
    read_run_key(Hive::Hkcu, RUN_KEY, APPROVED_RUN, "hkcu-run", "This user", false, &mut out);
    read_run_key(Hive::Hklm, RUN_KEY, APPROVED_RUN, "hklm-run", "All users", true, &mut out);
    read_run_key(Hive::Hklm, RUN32_KEY, APPROVED_RUN32, "hklm32-run", "All users", true, &mut out);

    if let Some(appdata) = std::env::var_os("APPDATA") {
        let dir = PathBuf::from(appdata).join(r"Microsoft\Windows\Start Menu\Programs\Startup");
        read_startup_folder(&dir, Hive::Hkcu, "user-folder", "This user", false, &mut out);
    }
    if let Some(pd) = std::env::var_os("ProgramData") {
        let dir = PathBuf::from(pd).join(r"Microsoft\Windows\Start Menu\Programs\Startup");
        read_startup_folder(&dir, Hive::Hklm, "common-folder", "All users", true, &mut out);
    }

    out.sort_by(|a, b| a.name.to_ascii_lowercase().cmp(&b.name.to_ascii_lowercase()).then_with(|| a.scope.cmp(&b.scope)));
    out
}

/// Parse a `StartupItem.id` into `(hive, StartupApproved subkey, value name)`.
pub fn approved_target(id: &str) -> Result<(Hive, &'static str, String)> {
    let (prefix, name) = id.split_once(':').ok_or_else(|| anyhow!("Unknown startup entry"))?;
    if name.trim().is_empty() || name.contains('\0') {
        bail!("Invalid startup entry name");
    }
    match prefix {
        "hkcu-run" => Ok((Hive::Hkcu, APPROVED_RUN, name.to_string())),
        "hklm-run" => Ok((Hive::Hklm, APPROVED_RUN, name.to_string())),
        "hklm32-run" => Ok((Hive::Hklm, APPROVED_RUN32, name.to_string())),
        "user-folder" => Ok((Hive::Hkcu, APPROVED_FOLDER, name.to_string())),
        "common-folder" => Ok((Hive::Hklm, APPROVED_FOLDER, name.to_string())),
        _ => bail!("Unknown startup entry location: {prefix}"),
    }
}

/// Write a `StartupApproved` toggle directly via Win32 registry APIs (64-bit view).
pub fn apply_approved(hive: Hive, subkey: &str, name: &str, enabled: bool) -> Result<()> {
    // Only allow writing under the three known StartupApproved keys.
    if !matches!(subkey, APPROVED_RUN | APPROVED_RUN32 | APPROVED_FOLDER) {
        bail!("Refused to modify registry key {subkey}");
    }
    let (k, _) = hive
        .root()
        .create_subkey_with_flags(subkey, KEY_SET_VALUE | KEY_CREATE_SUB_KEY | KEY_WOW64_64KEY)
        .map_err(|e| anyhow!("Could not open startup settings: {e}"))?;
    let bytes = approved_bytes(enabled);
    k.set_raw_value(name, &winreg::RegValue { bytes: bytes.to_vec().into(), vtype: RegType::REG_BINARY })
        .map_err(|e| anyhow!("Could not update startup entry {name}: {e}"))?;
    Ok(())
}

/// Build a step to enable or disable a startup entry.
pub fn toggle_step(id: &str, enabled: bool) -> Result<crate::sources::Step> {
    let (hive, subkey, name) = approved_target(id)?;
    Ok(crate::sources::Step::SetStartupApproved {
        hive,
        subkey: subkey.to_string(),
        name: name.clone(),
        enabled,
        label: format!("{} {name} at startup", if enabled { "Enabling" } else { "Disabling" }),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn startup_approved_bytes_encode_and_decode_like_task_manager() {
        assert!(is_approved_enabled(None));
        assert!(is_approved_enabled(Some(&[0x02, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0])));
        assert!(is_approved_enabled(Some(&[0x06, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0])));
        assert!(!is_approved_enabled(Some(&[0x03, 0, 0, 0, 1, 2, 3, 4, 5, 6, 7, 8])));
        assert!(!is_approved_enabled(Some(&[0x07, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0])));
        let en = approved_bytes(true);
        let dis = approved_bytes(false);
        assert!(is_approved_enabled(Some(&en)));
        assert!(!is_approved_enabled(Some(&dis)));
        assert!(u64::from_le_bytes(dis[4..12].try_into().unwrap()) > 130_000_000_000_000_000);
    }

    #[test]
    fn approved_target_validates_known_locations_only() {
        assert_eq!(approved_target("hkcu-run:Discord").unwrap(), (Hive::Hkcu, APPROVED_RUN, "Discord".into()));
        assert_eq!(approved_target("hklm-run:SecurityHealth").unwrap(), (Hive::Hklm, APPROVED_RUN, "SecurityHealth".into()));
        assert_eq!(approved_target("hklm32-run:App").unwrap(), (Hive::Hklm, APPROVED_RUN32, "App".into()));
        assert_eq!(approved_target("user-folder:MyApp.lnk").unwrap(), (Hive::Hkcu, APPROVED_FOLDER, "MyApp.lnk".into()));
        assert_eq!(approved_target("common-folder:Sys.lnk").unwrap(), (Hive::Hklm, APPROVED_FOLDER, "Sys.lnk".into()));
        assert!(approved_target("other:foo").is_err());
        assert!(approved_target("hkcu-run:").is_err());
        assert!(apply_approved(Hive::Hkcu, r"Software\NotStartup", "X", true).is_err());
    }
}
