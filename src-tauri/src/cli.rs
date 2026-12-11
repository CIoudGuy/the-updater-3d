//! Headless CLI mode for scripting and quick diagnostics (`--version`, `--help`, `--list`,
//! `--updates`, `--check`, `--json`). Attaches to the parent terminal console cleanly when
//! invoked from PowerShell or Command Prompt so GUI launches never flash a console window.

use crate::model::Source;
use crate::sources::{self, adobe, blender, craft, ghapps, other, tools, Installed};
use crate::{store, winutil};
use serde::Serialize;
use std::path::PathBuf;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CliCmd {
    Version,
    Help,
    List { json: bool },
    Updates { json: bool },
}

/// Parse CLI flags. Returns `None` for normal GUI launch (including `--minimized`, notification URLs).
pub fn parse_args(args: &[String]) -> Option<CliCmd> {
    let flags: Vec<&str> = args.iter().skip(1).map(String::as_str).collect();
    let json = flags.contains(&"--json");
    if flags.contains(&"--version") || flags.contains(&"-V") {
        return Some(CliCmd::Version);
    }
    if flags.contains(&"--help") || flags.contains(&"-h") {
        return Some(CliCmd::Help);
    }
    if flags.contains(&"--list") {
        return Some(CliCmd::List { json });
    }
    if flags.contains(&"--updates") || flags.contains(&"--check") {
        return Some(CliCmd::Updates { json });
    }
    None
}

fn attach_parent_console() {
    use windows::Win32::Storage::FileSystem::{GetFileType, FILE_TYPE_UNKNOWN};
    use windows::Win32::System::Console::{AttachConsole, GetStdHandle, ATTACH_PARENT_PROCESS, STD_OUTPUT_HANDLE};
    unsafe {
        // Keep redirected pipes/files intact; only attach when stdout has no valid handle.
        let has_stdout = GetStdHandle(STD_OUTPUT_HANDLE)
            .ok()
            .is_some_and(|h| !h.is_invalid() && !h.0.is_null() && GetFileType(h) != FILE_TYPE_UNKNOWN);
        if !has_stdout {
            let _ = AttachConsole(ATTACH_PARENT_PROCESS);
        }
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct CliApp {
    id: String,
    name: String,
    source: Source,
    version: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    latest: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pinned: Option<String>,
    ignored: bool,
}

fn scan_local(s: &crate::model::Settings, cat: Option<&adobe::Catalog>, of: Option<&other::Feed>, include_programs: bool) -> Vec<Installed> {
    let un = winutil::uninstall_entries();
    let mut v = Vec::new();
    if s.sources.adobe {
        v.extend(adobe::scan(cat, &un));
    }
    if s.sources.craft {
        v.extend(craft::scan(&un));
    }
    if s.sources.blender {
        v.extend(blender::scan(&un, &PathBuf::from(&s.blender_install_dir)));
    }
    if s.sources.tools {
        v.extend(tools::scan(&un, &PathBuf::from(&s.godot_install_dir)));
    }
    if s.sources.other {
        let extra: Vec<PathBuf> = s.portable_dirs.iter().map(PathBuf::from).collect();
        v.extend(other::scan_with_portable_dirs(&un, &v, of, &extra));
    }
    if include_programs && s.sources.other {
        let me = std::env::current_exe().ok().and_then(|p| p.parent().map(PathBuf::from));
        for p in crate::uninstall::programs::scan(&un, &v) {
            if let (Some(a), Some(b)) = (p.install_dir.as_deref(), me.as_deref()) {
                if winutil::same_path(a, b) {
                    continue;
                }
            }
            v.push(p);
        }
    }
    v.retain(|i| !i.missing);
    v
}

fn out(line: &str) {
    use std::io::Write;
    let _ = writeln!(std::io::stdout(), "{line}");
}

pub fn run(cmd: CliCmd) -> i32 {
    use std::io::Write;
    attach_parent_console();
    let code = match cmd {
        CliCmd::Version => {
            out(&format!("The Updater 3D {}", env!("CARGO_PKG_VERSION")));
            0
        }
        CliCmd::Help => {
            out(&format!("The Updater 3D {}", env!("CARGO_PKG_VERSION")));
            out("Usage: the-updater-3d.exe [OPTIONS]");
            out("");
            out("Options:");
            out("  --list          List installed catalog apps");
            out("  --updates       Check for available updates (alias: --check)");
            out("  --json          Print machine-readable JSON output");
            out("  --minimized     Start hidden in the system tray");
            out("  --version, -V   Print version");
            out("  --help, -h      Show this help message");
            0
        }
        CliCmd::List { json } => {
            let s = store::load_settings();
            let installed = scan_local(&s, None, None, false);
            let rows: Vec<CliApp> = installed
                .into_iter()
                .map(|i| CliApp {
                    pinned: s.pinned.get(&i.id).cloned(),
                    ignored: s.ignored.contains(&i.id),
                    id: i.id,
                    name: i.name,
                    source: i.source,
                    version: i.version,
                    latest: None,
                })
                .collect();
            if json {
                out(&serde_json::to_string_pretty(&rows).unwrap_or_else(|_| "[]".into()));
            } else {
                for r in &rows {
                    let pin = r.pinned.as_deref().map(|p| format!(" [pin {p}]")).unwrap_or_default();
                    let ign = if r.ignored { " [ignored]" } else { "" };
                    out(&format!("{:<32} {:<16} {}{}{}", r.name, r.version, r.id, pin, ign));
                }
                out(&format!("{} apps listed.", rows.len()));
            }
            0
        }
        CliCmd::Updates { json } => {
            let rt = match tokio::runtime::Builder::new_multi_thread().enable_all().build() {
                Ok(r) => r,
                Err(e) => {
                    eprintln!("Runtime error: {e}");
                    return 1;
                }
            };
            rt.block_on(async move {
                let s = store::load_settings();
                let pre_installed = scan_local(&s, None, None, true);
                let cat_apps: Vec<Installed> = pre_installed.iter().filter(|i| i.source != Source::Programs).cloned().collect();
                let extra: Vec<std::path::PathBuf> = s.portable_dirs.iter().map(std::path::PathBuf::from).collect();
                let (cat, cf, bf, tf, of, gf) = tokio::join!(
                    async { if s.sources.adobe { adobe::fetch_catalog().await.ok() } else { None } },
                    async { if s.sources.craft { craft::fetch(s.craft_prereleases).await.ok() } else { None } },
                    async { if s.sources.blender { blender::fetch(&cat_apps, s.blender_channel == "beta").await.ok() } else { None } },
                    async { if s.sources.tools { tools::fetch(&cat_apps).await.ok() } else { None } },
                    async { if s.sources.other { other::fetch_with_portable_dirs(&cat_apps, None, &extra).await.ok() } else { None } },
                    async { if s.sources.other { Some(ghapps::fetch(&pre_installed).await) } else { None } },
                );
                let installed = scan_local(&s, cat.as_ref(), of.as_ref(), true);
                let mut updates = Vec::new();
                for i in &installed {
                    if i.read_only || s.ignored.contains(&i.id) {
                        continue;
                    }
                    let latest = match i.source {
                        Source::Adobe => cat.as_ref().and_then(|c| adobe::latest(i, &installed, c)),
                        Source::Craft => cf.as_ref().and_then(|f| craft::latest_with(i, f, s.pre_releases.get(&i.id).copied())),
                        Source::Blender => bf.as_ref().and_then(|f| blender::latest_kept(i, &installed, f, s.blender_keep_patch_versions)),
                        Source::Tools => tf.as_ref().and_then(|f| tools::latest_with(i, &installed, f, s.pre_releases.get(&i.id).copied())),
                        Source::Other => of.as_ref().and_then(|f| other::latest(i, f)),
                        Source::Programs => gf.as_ref().and_then(|f| ghapps::latest(i, f, s.pre_releases.get(&i.id).copied())),
                        _ => None,
                    };
                    let Some(l) = latest else { continue };
                    let is_beta = i.channel.as_deref() == Some("beta");
                    if !sources::update_offered(&l.version, &i.version, is_beta) {
                        continue;
                    }
                    if let Some(pin) = s.pinned.get(&i.id) {
                        if !sources::version_allowed_by_pin(pin, &l.version) {
                            continue;
                        }
                    }
                    updates.push(CliApp {
                        id: i.id.clone(),
                        name: i.name.clone(),
                        source: i.source,
                        version: i.version.clone(),
                        latest: Some(l.version),
                        pinned: s.pinned.get(&i.id).cloned(),
                        ignored: false,
                    });
                }
                if json {
                    out(&serde_json::to_string_pretty(&updates).unwrap_or_else(|_| "[]".into()));
                } else if updates.is_empty() {
                    out("Everything is up to date.");
                } else {
                    for u in &updates {
                        out(&format!("{:<32} {:<14} -> {:<14} {}", u.name, u.version, u.latest.as_deref().unwrap_or(""), u.id));
                    }
                    out(&format!("{} update{} available.", updates.len(), if updates.len() == 1 { "" } else { "s" }));
                }
                0
            })
        }
    };
    let _ = std::io::stdout().flush();
    let _ = std::io::stderr().flush();
    code
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn parses_cli_flags_and_ignores_gui_launch_args() {
        assert_eq!(parse_args(&args(&["app.exe"])), None);
        assert_eq!(parse_args(&args(&["app.exe", "--minimized"])), None);
        assert_eq!(parse_args(&args(&["app.exe", "--version"])), Some(CliCmd::Version));
        assert_eq!(parse_args(&args(&["app.exe", "-V"])), Some(CliCmd::Version));
        assert_eq!(parse_args(&args(&["app.exe", "--help"])), Some(CliCmd::Help));
        assert_eq!(parse_args(&args(&["app.exe", "--list"])), Some(CliCmd::List { json: false }));
        assert_eq!(parse_args(&args(&["app.exe", "--list", "--json"])), Some(CliCmd::List { json: true }));
        assert_eq!(parse_args(&args(&["app.exe", "--updates"])), Some(CliCmd::Updates { json: false }));
        assert_eq!(parse_args(&args(&["app.exe", "--check", "--json"])), Some(CliCmd::Updates { json: true }));
    }
}
