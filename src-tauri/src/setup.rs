//! Setup export/import (migrate installed apps and update rules to a new PC)
//! and storage breakdown for Settings > Cleanup.

use crate::model::{AppEntry, AutoMode, DiskInfo, Settings, Source, Sources};
use crate::{paths, snapshots, uninstall, winutil};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

pub const SETUP_VERSION: u32 = 1;

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct SetupApp {
    pub id: String,
    pub name: String,
    pub source: Source,
    pub version: String,
    /// True when this app can be installed automatically from a catalog on another PC.
    pub installable: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize, Default, PartialEq, Eq)]
#[serde(rename_all = "camelCase", default)]
pub struct SetupRules {
    pub sources: Option<Sources>,
    pub exceptions: BTreeMap<String, AutoMode>,
    pub ignored: BTreeSet<String>,
    pub pinned: BTreeMap<String, String>,
    pub pre_releases: BTreeMap<String, bool>,
    pub driver_studio: BTreeMap<String, bool>,
    pub portable_dirs: Vec<String>,
    pub craft_prereleases: Option<bool>,
    pub blender_channel: Option<String>,
    pub blender_keep_patch_versions: Option<bool>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SetupFile {
    pub version: u32,
    pub exported_at: String,
    pub app_version: String,
    pub apps: Vec<SetupApp>,
    #[serde(default)]
    pub rules: SetupRules,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SetupImportPreview {
    pub exported_at: String,
    pub already_installed: usize,
    pub missing_installable: Vec<SetupApp>,
    pub missing_manual: Vec<SetupApp>,
    pub rule_count: usize,
    pub rules: SetupRules,
}

/// Convert an installed app id to its Get apps catalog id when installable on a new PC.
pub fn catalog_id_of(a: &AppEntry) -> Option<String> {
    if a.is_self || a.read_only || a.manual_url.is_some() || a.store_url.is_some() || a.source == Source::Drivers || a.source == Source::Programs {
        return None;
    }
    match a.source {
        Source::Craft | Source::Blender => Some(a.id.clone()),
        Source::Adobe => {
            // Internal Creative Cloud components (ACR, CCXP, COSY, LIBS, etc.) are not installable catalog apps.
            let sap = a.id.split(':').nth(1).unwrap_or("");
            if crate::sources::adobe::is_component(sap) {
                return None;
            }
            Some(a.id.clone())
        }
        Source::Tools => {
            // Side-by-side tools ("tools:godot:4.8" -> "tools:godot") install via base catalog id.
            let mut parts = a.id.split(':');
            match (parts.next(), parts.next()) {
                (Some(s), Some(k)) => Some(format!("{s}:{k}")),
                _ => Some(a.id.clone()),
            }
        }
        Source::Other => {
            // Strip ":user" suffix for per-user second copies.
            Some(a.id.strip_suffix(":user").unwrap_or(&a.id).to_string())
        }
        Source::Programs | Source::Drivers => None,
    }
}

/// Build an exportable setup snapshot of this PC's apps and update rules.
pub fn export(apps: &[AppEntry], settings: &Settings) -> SetupFile {
    let mut seen = BTreeSet::new();
    let mut list = Vec::new();
    for a in apps {
        if a.source == Source::Drivers || a.is_self {
            continue;
        }
        let installable = catalog_id_of(a).is_some();
        let key = catalog_id_of(a).unwrap_or_else(|| a.id.clone());
        if !seen.insert(key.to_ascii_lowercase()) {
            continue;
        }
        list.push(SetupApp {
            id: key,
            name: a.name.clone(),
            source: a.source,
            version: a.version.clone(),
            installable,
        });
    }
    list.sort_by_key(|a| a.name.to_ascii_lowercase());
    SetupFile {
        version: SETUP_VERSION,
        exported_at: chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
        app_version: env!("CARGO_PKG_VERSION").into(),
        apps: list,
        rules: SetupRules {
            sources: Some(settings.sources.clone()),
            exceptions: settings.exceptions.clone(),
            ignored: settings.ignored.clone(),
            pinned: settings.pinned.clone(),
            pre_releases: settings.pre_releases.clone(),
            driver_studio: settings.driver_studio.clone(),
            portable_dirs: settings.portable_dirs.clone(),
            craft_prereleases: Some(settings.craft_prereleases),
            blender_channel: Some(settings.blender_channel.clone()),
            blender_keep_patch_versions: Some(settings.blender_keep_patch_versions),
        },
    }
}

/// Compare an exported setup file against what is already installed on this PC.
pub fn preview_import(file: &SetupFile, current: &[AppEntry]) -> SetupImportPreview {
    let mut have_ids: BTreeSet<String> = BTreeSet::new();
    let mut have_names: BTreeSet<String> = BTreeSet::new();
    for a in current {
        have_ids.insert(a.id.to_ascii_lowercase());
        if let Some(cid) = catalog_id_of(a) {
            have_ids.insert(cid.to_ascii_lowercase());
        }
        have_names.insert(a.name.trim().to_ascii_lowercase());
    }
    let mut already_installed = 0;
    let mut missing_installable = Vec::new();
    let mut missing_manual = Vec::new();
    for app in &file.apps {
        let present = have_ids.contains(&app.id.to_ascii_lowercase()) || have_names.contains(&app.name.trim().to_ascii_lowercase());
        if present {
            already_installed += 1;
        } else if app.installable {
            missing_installable.push(app.clone());
        } else {
            missing_manual.push(app.clone());
        }
    }
    let rule_count = file.rules.exceptions.len()
        + file.rules.ignored.len()
        + file.rules.pinned.len()
        + file.rules.pre_releases.len()
        + file.rules.driver_studio.len()
        + file.rules.portable_dirs.len();
    SetupImportPreview {
        exported_at: file.exported_at.clone(),
        already_installed,
        missing_installable,
        missing_manual,
        rule_count,
        rules: file.rules.clone(),
    }
}

/// Merge imported setup rules into existing settings without overwriting entries already configured on this PC.
pub fn merge_rules_patch(current: &Settings, r: &SetupRules) -> serde_json::Value {
    let mut s = current.clone();
    for (k, v) in &r.exceptions {
        s.exceptions.entry(k.clone()).or_insert(*v);
    }
    s.ignored.extend(r.ignored.iter().cloned());
    for (k, v) in &r.pinned {
        s.pinned.entry(k.clone()).or_insert_with(|| v.clone());
    }
    for (k, v) in &r.pre_releases {
        s.pre_releases.entry(k.clone()).or_insert(*v);
    }
    for (k, v) in &r.driver_studio {
        s.driver_studio.entry(k.clone()).or_insert(*v);
    }
    for dir in &r.portable_dirs {
        if !s.portable_dirs.iter().any(|d| d.eq_ignore_ascii_case(dir)) {
            s.portable_dirs.push(dir.clone());
        }
    }
    let mut map = serde_json::Map::new();
    map.insert("exceptions".into(), serde_json::json!(s.exceptions));
    map.insert("ignored".into(), serde_json::json!(s.ignored));
    map.insert("pinned".into(), serde_json::json!(s.pinned));
    map.insert("preReleases".into(), serde_json::json!(s.pre_releases));
    map.insert("driverStudio".into(), serde_json::json!(s.driver_studio));
    map.insert("portableDirs".into(), serde_json::json!(s.portable_dirs));
    if let Some(ref sources) = r.sources {
        map.insert("sources".into(), serde_json::json!(sources));
    }
    if let Some(v) = r.craft_prereleases {
        map.insert("craftPrereleases".into(), serde_json::json!(v));
    }
    if let Some(ref ch) = r.blender_channel {
        map.insert("blenderChannel".into(), serde_json::json!(ch));
    }
    if let Some(v) = r.blender_keep_patch_versions {
        map.insert("blenderKeepPatchVersions".into(), serde_json::json!(v));
    }
    serde_json::Value::Object(map)
}

// ---------------------------------------------------------------- storage breakdown

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DriveUsage {
    pub path: String,
    pub free: u64,
    pub total: u64,
    pub apps_bytes: u64,
    pub app_count: usize,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AppSpace {
    pub id: String,
    pub name: String,
    pub code: String,
    pub fg: String,
    pub bg: String,
    pub icon_url: Option<String>,
    pub version: String,
    pub bytes: u64,
    pub install_dir: Option<String>,
    pub can_uninstall: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StorageBreakdown {
    pub download_cache: u64,
    pub http_cache: u64,
    pub icon_cache: u64,
    pub snapshots_bytes: u64,
    pub snapshots_count: usize,
    pub backups_bytes: u64,
    pub backups_count: usize,
    pub logs_bytes: u64,
    pub drives: Vec<DriveUsage>,
    pub largest_apps: Vec<AppSpace>,
}

fn drive_letter(path: &str) -> Option<String> {
    let b = path.trim().as_bytes();
    if b.len() >= 2 && b[0].is_ascii_alphabetic() && b[1] == b':' {
        Some(format!("{}:\\", (b[0] as char).to_ascii_uppercase()))
    } else {
        None
    }
}

pub fn storage_breakdown(apps: &[AppEntry], disks: &[DiskInfo]) -> StorageBreakdown {
    let download_cache = winutil::dir_size(&paths::downloads());
    let http_cache = winutil::dir_size(&paths::http_cache());
    let icon_cache = winutil::dir_size(&paths::icons());
    let logs_bytes = winutil::dir_size(&paths::logs());

    let snap_root = snapshots::root();
    let snaps = snapshots::list(&snap_root);
    let snapshots_count = snaps.len();
    let snapshots_bytes = winutil::dir_size(&snap_root);

    let bak_root = uninstall::backup::root();
    let baks = uninstall::backup::list(&bak_root);
    let backups_count = baks.len();
    let backups_bytes = winutil::dir_size(&bak_root);

    let mut per_drive: BTreeMap<String, (u64, usize)> = BTreeMap::new();
    let mut largest: Vec<AppSpace> = Vec::new();
    for a in apps {
        if a.source == Source::Drivers {
            continue;
        }
        let sz = a.size_on_disk.unwrap_or(0);
        if let Some(drv) = a.install_dir.as_deref().and_then(drive_letter) {
            let e = per_drive.entry(drv).or_default();
            e.0 = e.0.saturating_add(sz);
            e.1 += 1;
        }
        if sz > 0 {
            largest.push(AppSpace {
                id: a.id.clone(),
                name: a.name.clone(),
                code: a.code.clone(),
                fg: a.fg.clone(),
                bg: a.bg.clone(),
                icon_url: a.icon_url.clone(),
                version: a.version.clone(),
                bytes: sz,
                install_dir: a.install_dir.clone(),
                can_uninstall: a.can_uninstall,
            });
        }
    }
    largest.sort_by(|a, b| b.bytes.cmp(&a.bytes).then_with(|| a.name.cmp(&b.name)));
    largest.truncate(10);

    let drives = disks
        .iter()
        .map(|d| {
            let key = drive_letter(&d.path).unwrap_or_else(|| d.path.clone());
            let (apps_bytes, app_count) = per_drive.get(&key).copied().unwrap_or((0, 0));
            DriveUsage { path: d.path.clone(), free: d.free, total: d.total, apps_bytes, app_count }
        })
        .collect();

    StorageBreakdown {
        download_cache,
        http_cache,
        icon_cache,
        snapshots_bytes,
        snapshots_count,
        backups_bytes,
        backups_count,
        logs_bytes,
        drives,
        largest_apps: largest,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::AppStatus;

    fn sample(id: &str, source: Source, name: &str, bytes: Option<u64>, dir: Option<&str>) -> AppEntry {
        AppEntry {
            id: id.into(),
            source,
            name: name.into(),
            code: "Xx".into(),
            fg: "#fff".into(),
            bg: "#000".into(),
            icon_url: None,
            icon_miss: false,
            version: "1.0.0".into(),
            latest: None,
            status: AppStatus::Current,
            update_size: None,
            size_on_disk: bytes,
            install_dir: dir.map(String::from),
            updated_at: None,
            tagline: None,
            group: source.group().into(),
            running: false,
            can_uninstall: true,
            can_rollback: false,
            read_only: false,
            store_url: None,
            manual_url: None,
            github: None,
            is_self: false,
            pre_channel: None,
            pinned: None,
            studio: None,
            channel: None,
            note: None,
            job_id: None,
        }
    }

    #[test]
    fn setup_export_and_import_preview_separates_installed_missing_and_manual() {
        let mut settings = Settings::default();
        settings.ignored.insert("other:7zip.7zip".into());
        settings.pinned.insert("blender:4.5".into(), "4.5.*".into());
        let old_apps = vec![
            sample("other:7zip.7zip", Source::Other, "7-Zip", Some(5_000_000), Some(r"C:\Program Files\7-Zip")),
            sample("tools:godot:4.8", Source::Tools, "Godot 4.8", Some(100_000_000), Some(r"D:\Godot")),
            sample("prog:hklm64:custom", Source::Programs, "Custom Tool", Some(20_000_000), Some(r"C:\Custom")),
            sample("driver:nvidia:1", Source::Drivers, "NVIDIA GPU", None, None),
        ];
        let exported = export(&old_apps, &settings);
        assert_eq!(exported.apps.len(), 3, "drivers excluded");
        assert!(exported.apps.iter().any(|a| a.id == "tools:godot" && a.installable));
        let json = serde_json::to_string(&exported).unwrap();
        let parsed: SetupFile = serde_json::from_str(&json).unwrap();
        let new_pc = vec![sample("other:7zip.7zip", Source::Other, "7-Zip", None, None)];
        let prev = preview_import(&parsed, &new_pc);
        assert_eq!(prev.already_installed, 1);
        assert_eq!(prev.missing_installable.len(), 1);
        assert_eq!(prev.missing_installable[0].id, "tools:godot");
        assert_eq!(prev.missing_manual.len(), 1);
        assert_eq!(prev.missing_manual[0].name, "Custom Tool");
        assert_eq!(prev.rule_count, 2);
    }

    #[test]
    fn adobe_components_and_manual_or_store_apps_are_not_marked_installable() {
        let mut settings = Settings::default();
        settings.driver_studio.insert("driver:nvidia:0".into(), true);
        let mut store_app = sample("other:Canva.Affinity", Source::Other, "Affinity", None, None);
        store_app.store_url = Some("ms-windows-store://pdp/?productid=123".into());
        let mut manual_app = sample("other:Vendor.Tool", Source::Other, "Manual Tool", None, None);
        manual_app.manual_url = Some("https://example.com/releases".into());
        let apps = vec![
            sample("adobe:PHSP:27", Source::Adobe, "Photoshop", None, None),
            sample("adobe:CCXP:7", Source::Adobe, "CCX Process", None, None),
            sample("adobe:ACR:18", Source::Adobe, "Camera Raw", None, None),
            store_app,
            manual_app,
        ];
        let exported = export(&apps, &settings);
        let by_id = |id: &str| exported.apps.iter().find(|a| a.id == id).unwrap();
        assert!(by_id("adobe:PHSP:27").installable);
        assert!(!by_id("adobe:CCXP:7").installable, "Adobe internal component must not be queued for install");
        assert!(!by_id("adobe:ACR:18").installable, "Adobe internal component must not be queued for install");
        assert!(!by_id("other:Canva.Affinity").installable, "Store app must not be marked installable");
        assert!(!by_id("other:Vendor.Tool").installable, "Manual-only app must not be marked installable");
        let prev = preview_import(&exported, &[]);
        assert_eq!(prev.rule_count, 1, "driver_studio rule must be counted");
    }

    #[test]
    fn merge_rules_patch_preserves_existing_and_imports_all_fields() {
        let mut cur = Settings::default();
        cur.pinned.insert("blender:4.5".into(), "4.5.1".into());
        cur.portable_dirs.push(r"D:\Tools".into());
        let rules = SetupRules {
            sources: Some(Sources { adobe: false, ..cur.sources.clone() }),
            pinned: BTreeMap::from([("blender:4.5".into(), "4.*".into()), ("other:Git.Git".into(), "2.*".into())]),
            portable_dirs: vec![r"d:\tools".into(), r"E:\Portable".into()],
            craft_prereleases: Some(true),
            blender_channel: Some("beta".into()),
            blender_keep_patch_versions: Some(true),
            ..Default::default()
        };
        let patch = merge_rules_patch(&cur, &rules);
        let merged = crate::store::merge(&cur, patch);
        assert_eq!(merged.pinned.get("blender:4.5").map(String::as_str), Some("4.5.1"), "existing pin preserved");
        assert_eq!(merged.pinned.get("other:Git.Git").map(String::as_str), Some("2.*"), "new pin imported");
        assert_eq!(merged.portable_dirs, vec![r"D:\Tools".to_string(), r"E:\Portable".to_string()]);
        assert!(!merged.sources.adobe);
        assert!(merged.craft_prereleases);
        assert_eq!(merged.blender_channel, "beta");
        assert!(merged.blender_keep_patch_versions);
    }
}
