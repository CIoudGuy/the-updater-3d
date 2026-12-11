//! Registry keys, startup values, services and scheduled tasks are saved before they are deleted:
//! keys as .reg files (what Windows' Registry Editor imports), tasks as their XML. Kept 30 days in
//! the app's data folder; "Restore" in Activity puts them back.

use super::{Hive, Target};
use anyhow::{anyhow, Context, Result};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use winreg::enums::RegType;
use winreg::RegKey;

/// How long a backup is kept.
pub const KEEP_DAYS: i64 = 30;

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(tag = "k")]
pub enum SavedItem {
    /// A .reg file; `hklm` when it writes to HKEY_LOCAL_MACHINE (restoring needs admin rights).
    Reg { file: String, hklm: bool, label: String },
    /// A scheduled task's XML.
    Task { path: String, file: String },
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct Saved {
    pub id: String,
    pub created: String,
    pub app: String,
    pub items: Vec<SavedItem>,
    #[serde(default)]
    pub restored: bool,
}

/// Where the backups are.
pub fn root() -> PathBuf {
    crate::paths::data_dir().join("uninstall-backups")
}

// ---------------------------------------------------------------- .reg files

fn escape(s: &str) -> String {
    s.replace('\\', "\\\\").replace('"', "\\\"")
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect::<Vec<_>>().join(",")
}

fn type_num(t: &RegType) -> u32 {
    match t {
        RegType::REG_NONE => 0,
        RegType::REG_SZ => 1,
        RegType::REG_EXPAND_SZ => 2,
        RegType::REG_BINARY => 3,
        RegType::REG_DWORD => 4,
        RegType::REG_DWORD_BIG_ENDIAN => 5,
        RegType::REG_LINK => 6,
        RegType::REG_MULTI_SZ => 7,
        RegType::REG_RESOURCE_LIST => 8,
        RegType::REG_FULL_RESOURCE_DESCRIPTOR => 9,
        RegType::REG_RESOURCE_REQUIREMENTS_LIST => 10,
        RegType::REG_QWORD => 11,
    }
}

/// One value as a .reg line.
pub fn value_line(name: &str, vtype: &RegType, bytes: &[u8]) -> String {
    let n = if name.is_empty() { "@".to_string() } else { format!("\"{}\"", escape(name)) };
    let data = match vtype {
        RegType::REG_SZ if bytes.len() % 2 == 0 => {
            let w: Vec<u16> = bytes.chunks(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
            let mut s = String::from_utf16_lossy(&w);
            while s.ends_with('\0') {
                s.pop();
            }
            if s.contains(['\r', '\n', '\0']) || String::from_utf16(&w).is_err() {
                format!("hex(1):{}", hex(bytes))
            } else {
                format!("\"{}\"", escape(&s))
            }
        }
        RegType::REG_DWORD if bytes.len() == 4 => format!("dword:{:08x}", u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]])),
        RegType::REG_BINARY => format!("hex:{}", hex(bytes)),
        t => format!("hex({:x}):{}", type_num(t), hex(bytes)),
    };
    format!("{n}={data}")
}

fn write_key(k: &RegKey, full: &str, out: &mut String) -> Result<()> {
    out.push_str(&format!("[{full}]\r\n"));
    for v in k.enum_values() {
        let (name, val) = v?;
        out.push_str(&value_line(&name, &val.vtype, &val.bytes[..]));
        out.push_str("\r\n");
    }
    out.push_str("\r\n");
    for sub in k.enum_keys() {
        let sub = sub?;
        let sk = k.open_subkey_with_flags(&sub, winreg::enums::KEY_READ | winreg::enums::KEY_WOW64_64KEY)?;
        write_key(&sk, &format!("{full}\\{sub}"), out)?;
    }
    Ok(())
}

const HEADER: &str = "Windows Registry Editor Version 5.00\r\n\r\n";

/// A key and everything under it, as .reg text.
pub fn export_key(hive: Hive, path: &str) -> Result<String> {
    let k = super::open(hive, path).ok_or_else(|| anyhow!("{}\\{path} is not there", hive.short()))?;
    let mut out = HEADER.to_string();
    write_key(&k, &format!("{}\\{path}", hive.long()), &mut out)?;
    Ok(out)
}

/// One value, as .reg text.
pub fn export_value(hive: Hive, path: &str, name: &str) -> Result<String> {
    let k = super::open(hive, path).ok_or_else(|| anyhow!("{}\\{path} is not there", hive.short()))?;
    let v = k.get_raw_value(name)?;
    Ok(format!("{HEADER}[{}\\{path}]\r\n{}\r\n\r\n", hive.long(), value_line(name, &v.vtype, &v.bytes[..])))
}

/// Write .reg text as Registry Editor does (UTF-16 with a byte order mark).
pub fn write_reg(file: &Path, text: &str) -> Result<()> {
    let mut b = vec![0xFF, 0xFE];
    for u in text.encode_utf16() {
        b.extend_from_slice(&u.to_le_bytes());
    }
    std::fs::write(file, b).with_context(|| format!("write {}", file.display()))
}

/// Decode a UTF-16LE, UTF-16BE, or UTF-8 text file (.reg or task .xml).
pub fn read_text_auto(file: &Path) -> Result<String> {
    let raw = std::fs::read(file).with_context(|| format!("read {}", file.display()))?;
    if raw.starts_with(&[0xFF, 0xFE]) && raw.len() >= 2 {
        let u16s: Vec<u16> = raw[2..].as_chunks::<2>().0.iter().map(|c| u16::from_le_bytes(*c)).collect();
        Ok(String::from_utf16_lossy(&u16s))
    } else if raw.starts_with(&[0xFE, 0xFF]) && raw.len() >= 2 {
        let u16s: Vec<u16> = raw[2..].as_chunks::<2>().0.iter().map(|c| u16::from_be_bytes(*c)).collect();
        Ok(String::from_utf16_lossy(&u16s))
    } else if raw.starts_with(&[0xEF, 0xBB, 0xBF]) {
        Ok(String::from_utf8_lossy(&raw[3..]).into_owned())
    } else {
        Ok(String::from_utf8_lossy(&raw).into_owned())
    }
}

fn reg_type_from_num(n: u32) -> RegType {
    match n {
        0 => RegType::REG_NONE,
        1 => RegType::REG_SZ,
        2 => RegType::REG_EXPAND_SZ,
        3 => RegType::REG_BINARY,
        4 => RegType::REG_DWORD,
        5 => RegType::REG_DWORD_BIG_ENDIAN,
        6 => RegType::REG_LINK,
        7 => RegType::REG_MULTI_SZ,
        8 => RegType::REG_RESOURCE_LIST,
        9 => RegType::REG_FULL_RESOURCE_DESCRIPTOR,
        10 => RegType::REG_RESOURCE_REQUIREMENTS_LIST,
        11 => RegType::REG_QWORD,
        _ => RegType::REG_BINARY,
    }
}

fn unescape_reg_str(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars();
    while let Some(c) = chars.next() {
        if c == '\\' {
            match chars.next() {
                Some('\\') => out.push('\\'),
                Some('"') => out.push('"'),
                Some('r') => out.push('\r'),
                Some('n') => out.push('\n'),
                Some(o) => {
                    out.push('\\');
                    out.push(o);
                }
                None => out.push('\\'),
            }
        } else {
            out.push(c);
        }
    }
    out
}

fn parse_reg_hex(s: &str) -> Result<Vec<u8>> {
    let mut out = Vec::new();
    for part in s.split(',') {
        let t = part.trim();
        if t.is_empty() {
            continue;
        }
        out.push(u8::from_str_radix(t, 16).with_context(|| format!("bad hex byte '{t}' in .reg"))?);
    }
    Ok(out)
}

fn parse_reg_hive(header: &str) -> Option<(winreg::HKEY, &str)> {
    use winreg::enums::*;
    let (root, sub) = header.split_once('\\').unwrap_or((header, ""));
    let hkey = match root.to_ascii_uppercase().as_str() {
        "HKEY_CURRENT_USER" | "HKCU" => HKEY_CURRENT_USER,
        "HKEY_LOCAL_MACHINE" | "HKLM" => HKEY_LOCAL_MACHINE,
        "HKEY_CLASSES_ROOT" | "HKCR" => HKEY_CLASSES_ROOT,
        "HKEY_USERS" | "HKU" => HKEY_USERS,
        _ => return None,
    };
    Some((hkey, sub))
}

/// Split a .reg value line (`@=...` or `"name"=...`) into its unescaped name and raw RHS.
fn split_reg_assignment(line: &str) -> Option<(String, &str)> {
    if let Some(rest) = line.strip_prefix('@') {
        let rest = rest.trim_start();
        return rest.strip_prefix('=').map(|rhs| (String::new(), rhs.trim()));
    }
    if !line.starts_with('"') {
        return None;
    }
    let bytes = line.as_bytes();
    let mut i = 1;
    while i < bytes.len() {
        if bytes[i] == b'\\' && i + 1 < bytes.len() {
            i += 2;
            continue;
        }
        if bytes[i] == b'"' {
            let name = unescape_reg_str(&line[1..i]);
            let rest = line[i + 1..].trim_start();
            return rest.strip_prefix('=').map(|rhs| (name, rhs.trim()));
        }
        i += 1;
    }
    None
}

/// Import a Windows Registry Editor Version 5.00 .reg file natively via Win32 registry APIs
/// (64-bit view, no `reg.exe` subprocess).
pub fn import_reg(file: &Path) -> Result<()> {
    use winreg::enums::*;
    let text = read_text_auto(file)?;
    // Unfold backslash line continuations (standard .reg formatting for long hex lines).
    let mut lines: Vec<String> = Vec::new();
    let mut cur = String::new();
    let mut cont = false;
    for raw in text.lines() {
        let l = raw.trim_end_matches('\r');
        if cont {
            let t = l.trim_start();
            if let Some(head) = t.strip_suffix('\\') {
                cur.push_str(head);
            } else {
                cur.push_str(t);
                lines.push(std::mem::take(&mut cur));
                cont = false;
            }
        } else if let Some(head) = l.trim_start().strip_suffix('\\') {
            if !l.trim_start().starts_with('[') && !l.trim_start().starts_with(';') {
                cur.push_str(head);
                cont = true;
                continue;
            }
            lines.push(l.to_string());
        } else {
            lines.push(l.to_string());
        }
    }
    if cont && !cur.is_empty() {
        lines.push(cur);
    }

    let mut active_key: Option<RegKey> = None;
    for line in lines {
        let t = line.trim();
        if t.is_empty() || t.starts_with(';') || t.eq_ignore_ascii_case("Windows Registry Editor Version 5.00") || t.eq_ignore_ascii_case("REGEDIT4") {
            continue;
        }
        if t.starts_with('[') && t.ends_with(']') {
            let inner = &t[1..t.len() - 1];
            if let Some(del) = inner.strip_prefix('-') {
                active_key = None;
                if let Some((hkey, sub)) = parse_reg_hive(del) {
                    if !sub.is_empty() {
                        let _ = RegKey::predef(hkey).delete_subkey_all(sub);
                    }
                }
            } else if let Some((hkey, sub)) = parse_reg_hive(inner) {
                let (k, _) = RegKey::predef(hkey)
                    .create_subkey_with_flags(sub, KEY_SET_VALUE | KEY_CREATE_SUB_KEY | KEY_WOW64_64KEY)
                    .with_context(|| format!("create registry key {inner}"))?;
                active_key = Some(k);
            } else {
                active_key = None;
            }
            continue;
        }
        let Some(ref k) = active_key else { continue };
        let Some((name, rhs)) = split_reg_assignment(t) else { continue };
        if rhs == "-" {
            let _ = k.delete_value(&name);
        } else if rhs.starts_with('"') && rhs.ends_with('"') && rhs.len() >= 2 {
            let s = unescape_reg_str(&rhs[1..rhs.len() - 1]);
            let mut bytes: Vec<u8> = s.encode_utf16().flat_map(|u| u.to_le_bytes()).collect();
            bytes.extend_from_slice(&0u16.to_le_bytes());
            k.set_raw_value(&name, &winreg::RegValue { bytes: bytes.into(), vtype: RegType::REG_SZ })
                .with_context(|| format!("set string value {name}"))?;
        } else if let Some(h) = rhs.strip_prefix("dword:").or_else(|| rhs.strip_prefix("DWORD:")) {
            let n = u32::from_str_radix(h.trim(), 16).with_context(|| format!("bad dword '{h}'"))?;
            k.set_raw_value(&name, &winreg::RegValue { bytes: n.to_le_bytes().to_vec().into(), vtype: RegType::REG_DWORD })
                .with_context(|| format!("set dword value {name}"))?;
        } else if let Some(h) = rhs.strip_prefix("hex:").or_else(|| rhs.strip_prefix("HEX:")) {
            let bytes = parse_reg_hex(h)?;
            k.set_raw_value(&name, &winreg::RegValue { bytes: bytes.into(), vtype: RegType::REG_BINARY })
                .with_context(|| format!("set binary value {name}"))?;
        } else if let Some(rest) = rhs.strip_prefix("hex(").or_else(|| rhs.strip_prefix("HEX(")) {
            if let Some((num, hex_part)) = rest.split_once("):") {
                let tn = u32::from_str_radix(num.trim(), 16).with_context(|| format!("bad hex type '{num}'"))?;
                let bytes = parse_reg_hex(hex_part)?;
                k.set_raw_value(&name, &winreg::RegValue { bytes: bytes.into(), vtype: reg_type_from_num(tn) })
                    .with_context(|| format!("set typed value {name}"))?;
            }
        }
    }
    Ok(())
}

// ---------------------------------------------------------------- backups

/// Save what these targets would delete (keys, values, services, tasks) in a new backup folder
/// under `root`. Folders and files are not saved. None when nothing needed saving.
pub fn save(root: &Path, app: &str, targets: &[Target]) -> Result<Option<Saved>> {
    let id = format!("{}-{}", chrono::Utc::now().format("%Y%m%d%H%M%S"), &uuid::Uuid::new_v4().simple().to_string()[..6]);
    let dir = root.join(&id);
    let mut items = Vec::new();
    let mut n = 0;
    let mut file = |ext: &str| {
        n += 1;
        dir.join(format!("{n:03}.{ext}"))
    };
    std::fs::create_dir_all(&dir)?;
    for t in targets {
        match t {
            Target::Key { hive, path } => {
                if !super::key_exists(*hive, path) {
                    continue;
                }
                let f = file("reg");
                write_reg(&f, &export_key(*hive, path)?)?;
                items.push(SavedItem::Reg { file: f.display().to_string(), hklm: *hive == Hive::Hklm, label: format!("{}\\{path}", hive.short()) });
            }
            Target::Value { hive, path, name } => {
                // Gone since the scan (the uninstaller removed it): nothing to save or delete.
                if super::open(*hive, path).is_none_or(|k| k.get_raw_value(name).is_err()) {
                    continue;
                }
                let f = file("reg");
                write_reg(&f, &export_value(*hive, path, name)?)?;
                items.push(SavedItem::Reg { file: f.display().to_string(), hklm: *hive == Hive::Hklm, label: format!("{}\\{path} ({name})", hive.short()) });
            }
            Target::Service { name } => {
                let path = format!("SYSTEM\\CurrentControlSet\\Services\\{name}");
                if super::key_exists(Hive::Hklm, &path) {
                    let f = file("reg");
                    write_reg(&f, &export_key(Hive::Hklm, &path)?)?;
                    items.push(SavedItem::Reg { file: f.display().to_string(), hklm: true, label: format!("Service {name}") });
                }
            }
            Target::Task { path } => {
                if let Some(xml) = task_xml_at(path) {
                    let f = file("xml");
                    std::fs::write(&f, xml)?;
                    items.push(SavedItem::Task { path: path.clone(), file: f.display().to_string() });
                }
            }
            Target::Dir { .. } | Target::File { .. } => {}
        }
    }
    if items.is_empty() {
        let _ = std::fs::remove_dir_all(&dir);
        return Ok(None);
    }
    let saved = Saved { id, created: chrono::Utc::now().to_rfc3339(), app: app.to_string(), items, restored: false };
    write_manifest(root, &saved)?;
    Ok(Some(saved))
}

pub fn write_manifest(root: &Path, s: &Saved) -> Result<()> {
    std::fs::write(root.join(&s.id).join("backup.json"), serde_json::to_vec_pretty(s)?)?;
    Ok(())
}

pub fn load(root: &Path, id: &str) -> Option<Saved> {
    if id.contains(['\\', '/', '.']) {
        return None;
    }
    serde_json::from_slice(&std::fs::read(root.join(id).join("backup.json")).ok()?).ok()
}

/// The backups that can still be restored, newest first.
pub fn list(root: &Path) -> Vec<Saved> {
    let mut v: Vec<Saved> = std::fs::read_dir(root).map(|r| r.flatten().filter_map(|e| load(root, &e.file_name().to_string_lossy())).collect()).unwrap_or_default();
    v.retain(|s| !s.restored && !expired(s, chrono::Utc::now()));
    v.sort_by(|a, b| b.created.cmp(&a.created));
    v
}

fn expired(s: &Saved, now: chrono::DateTime<chrono::Utc>) -> bool {
    chrono::DateTime::parse_from_rfc3339(&s.created).map(|t| now.signed_duration_since(t) > chrono::Duration::days(KEEP_DAYS)).unwrap_or(true)
}

/// Delete backups older than `KEEP_DAYS` (and folders that are not backups of ours).
pub fn prune(root: &Path, now: chrono::DateTime<chrono::Utc>) {
    let Ok(rd) = std::fs::read_dir(root) else { return };
    for e in rd.flatten() {
        let id = e.file_name().to_string_lossy().into_owned();
        let old = match load(root, &id) {
            Some(s) => expired(&s, now),
            None => e.metadata().and_then(|m| m.modified()).map(|t| now.signed_duration_since(chrono::DateTime::<chrono::Utc>::from(t)) > chrono::Duration::days(KEEP_DAYS)).unwrap_or(false),
        };
        if old {
            let _ = std::fs::remove_dir_all(e.path());
        }
    }
}

/// The steps that put a backup back (native registry and Task Scheduler APIs, no reg.exe/schtasks.exe).
pub fn restore_steps(s: &Saved) -> Vec<crate::sources::Step> {
    s.items
        .iter()
        .map(|i| match i {
            SavedItem::Reg { file, hklm, label } => crate::sources::Step::ImportReg {
                file: PathBuf::from(file),
                elevated: *hklm,
                label: format!("Restoring {label}"),
            },
            SavedItem::Task { path, file } => crate::sources::Step::RegisterTask {
                path: path.clone(),
                xml: read_text_auto(Path::new(file)).unwrap_or_default(),
                label: format!("Restoring the task {path}"),
            },
        })
        .collect()
}

/// A scheduled task's XML, by its full path.
fn task_xml_at(path: &str) -> Option<String> {
    let (folder, name) = path.rsplit_once('\\').unwrap_or(("", path));
    let folder = if folder.is_empty() { "\\" } else { folder };
    use windows::core::BSTR;
    use windows::Win32::System::Com::{CoCreateInstance, CoInitializeEx, CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED};
    use windows::Win32::System::TaskScheduler::{ITaskService, TaskScheduler};
    use windows::Win32::System::Variant::VARIANT;
    unsafe {
        // Joins the multithreaded apartment and stays (see `locate::shortcut_target`).
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        (|| -> windows::core::Result<String> {
            let svc: ITaskService = CoCreateInstance(&TaskScheduler, None, CLSCTX_INPROC_SERVER)?;
            let none = VARIANT::default();
            svc.Connect(&none, &none, &none, &none)?;
            Ok(svc.GetFolder(&BSTR::from(folder))?.GetTask(&BSTR::from(name))?.Xml()?.to_string())
        })()
        .ok()
    }
}
