//! The ArtCraft "Crafting Apps" (storytold on GitHub) and the ArtCraft studio app.
//!
//! Latest versions come from the feed the ArtCraft Launcher uses (one request, includes
//! SHA-256 for every file). Apps missing from that feed, and version history, come from
//! GitHub Releases with ETag caching. Installs use each release's MSI (in place upgrade);
//! ArtCraft itself ships a per-user setup.exe.

use super::{Download, Installed, Latest, Plan, SourceData, Step, Verify};
use crate::model::{CatalogEntry, JobKind, Source, VersionInfo};
use crate::{http, paths, version, winutil};
use anyhow::{anyhow, bail, Context, Result};
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::time::Duration;

const FEED_URL: &str = "https://getartcraft.com/launcher-catalog.toml";

pub struct AppDef {
    pub key: &'static str,
    pub repo: &'static str,
    pub name: &'static str,
    pub tagline: &'static str,
    pub code: &'static str,
    pub fg: &'static str,
    pub bg: &'static str,
    /// Release tag prefix in a shared repo ("artcraft-v")
    pub tag_prefix: &'static str,
}

pub const APPS: &[AppDef] = &[
    AppDef { key: "artcraft-launcher", repo: "storytold/craft-launcher", name: "ArtCraft Launcher", tagline: "Installs and updates the Craft apps", code: "La", fg: "#EDEDED", bg: "#2E2E2E", tag_prefix: "v" },
    AppDef { key: "photocraft", repo: "storytold/photocraft", name: "PhotoCraft", tagline: "Image editor", code: "Ph", fg: "#7C93D6", bg: "#141C33", tag_prefix: "v" },
    AppDef { key: "vectorcraft", repo: "storytold/vectorcraft", name: "VectorCraft", tagline: "Vector illustration", code: "Vc", fg: "#D9B26A", bg: "#2B2110", tag_prefix: "v" },
    AppDef { key: "filmcraft", repo: "storytold/filmcraft", name: "FilmCraft", tagline: "Video editor", code: "Fm", fg: "#A98BD8", bg: "#1E1530", tag_prefix: "v" },
    AppDef { key: "lightcraft", repo: "storytold/lightcraft", name: "LightCraft", tagline: "Non-destructive photo editor", code: "Lc", fg: "#8FC1E8", bg: "#0F2230", tag_prefix: "v" },
    AppDef { key: "pdfcraft", repo: "storytold/pdfcraft", name: "PdfCraft", tagline: "PDF workbench", code: "Pd", fg: "#D9706A", bg: "#2E1311", tag_prefix: "v" },
    AppDef { key: "effectcraft", repo: "storytold/effectcraft", name: "EffectCraft", tagline: "Motion graphics and VFX", code: "Ef", fg: "#C08BFF", bg: "#22093D", tag_prefix: "v" },
    AppDef { key: "anicraft", repo: "storytold/anicraft", name: "AniCraft", tagline: "2D vector animation", code: "An", fg: "#E8D84A", bg: "#2B2608", tag_prefix: "v" },
    AppDef { key: "designcraft", repo: "storytold/designcraft", name: "DesignCraft", tagline: "Page layout and publishing", code: "Dc", fg: "#D98BA6", bg: "#2E1320", tag_prefix: "v" },
    AppDef { key: "figcraft", repo: "storytold/figcraft", name: "FigCraft", tagline: "Interface design", code: "Fg", fg: "#7FB77E", bg: "#142614", tag_prefix: "v" },
    AppDef { key: "wordcraft", repo: "storytold/wordcraft", name: "WordCraft", tagline: "Word processing", code: "Wd", fg: "#7FA6E0", bg: "#0F1C30", tag_prefix: "v" },
    AppDef { key: "soundcraft", repo: "storytold/soundcraft", name: "SoundCraft", tagline: "Digital audio workstation", code: "Sd", fg: "#5EC8B8", bg: "#0B2622", tag_prefix: "v" },
    AppDef { key: "deckcraft", repo: "storytold/deckcraft", name: "DeckCraft", tagline: "Presentations and slide shows", code: "Dk", fg: "#E8A15C", bg: "#2E1B0A", tag_prefix: "v" },
    AppDef { key: "cadcraft", repo: "storytold/cadcraft", name: "CADCraft", tagline: "Computer-aided design and drafting", code: "Cd", fg: "#B5C46A", bg: "#22260E", tag_prefix: "v" },
    AppDef { key: "gridcraft", repo: "storytold/gridcraft", name: "GridCraft", tagline: "Spreadsheets and data analysis", code: "Gr", fg: "#6AC48A", bg: "#0E2617", tag_prefix: "v" },
    AppDef { key: "texturecraft", repo: "storytold/texturecraft", name: "TextureCraft", tagline: "3D texture painting", code: "Tx", fg: "#E58A4E", bg: "#2B1608", tag_prefix: "v" },
    AppDef { key: "materialcraft", repo: "storytold/materialcraft", name: "MaterialCraft", tagline: "Procedural material design", code: "Mt", fg: "#63C5D3", bg: "#0C2328", tag_prefix: "v" },
    AppDef { key: "craft-anything", repo: "storytold/craft-anything", name: "Craft Anything", tagline: "See how any software works, then craft your own", code: "Ca", fg: "#74AAFF", bg: "#0F1B33", tag_prefix: "v" },
    // Community apps the ArtCraft Launcher lists, released from their own repos.
    AppDef { key: "solidcraft", repo: "tangency-labs/solidcraft", name: "SolidCraft", tagline: "Parametric 3D CAD", code: "So", fg: "#8CC4FF", bg: "#0E1E33", tag_prefix: "v" },
    AppDef { key: "mailcraft", repo: "UCSLabs/mailcraft", name: "MailCraft", tagline: "Mail, calendar and contacts", code: "Ml", fg: "#8FBFFF", bg: "#0F1D33", tag_prefix: "v" },
    AppDef { key: "artcraft", repo: "storytold/artcraft", name: "ArtCraft", tagline: "AI image and video studio", code: "Ar", fg: "#EDEDED", bg: "#3A2A1A", tag_prefix: "artcraft-v" },
];

pub fn def(key: &str) -> Option<&'static AppDef> {
    APPS.iter().find(|a| a.key == key)
}

#[derive(Clone, Debug)]
pub struct Asset {
    pub name: String,
    pub url: String,
    pub size: Option<u64>,
    pub sha256: Option<String>,
}

#[derive(Clone, Debug)]
pub struct Release {
    pub version: String,
    pub date: Option<String>,
    pub prerelease: bool,
    pub notes: String,
    pub url: Option<String>,
    pub assets: Vec<Asset>,
}

impl Release {
    /// The Windows x64 installer: MSI for the Craft apps, setup.exe for ArtCraft.
    pub fn installer(&self) -> Option<&Asset> {
        let msi = self.assets.iter().find(|a| {
            let n = a.name.to_ascii_lowercase();
            n.ends_with("-windows-x64.msi")
        });
        msi.or_else(|| self.assets.iter().find(|a| a.name.to_ascii_lowercase().ends_with("_x64-setup.exe")))
            .or_else(|| self.assets.iter().find(|a| a.name.to_ascii_lowercase().ends_with("_x64_en-us.msi")))
    }
    pub fn sums(&self) -> Option<&Asset> {
        self.assets.iter().find(|a| a.name.eq_ignore_ascii_case("SHA256SUMS.txt"))
    }
}

#[derive(Clone, Debug, Default)]
pub struct Feed {
    /// key -> newest release (respecting the pre-release setting)
    pub latest: std::collections::HashMap<String, Release>,
    /// key -> newest final release
    pub stable: std::collections::HashMap<String, Release>,
    /// key -> newest pre-release, when it is newer than the newest final release
    pub pre: std::collections::HashMap<String, Release>,
}

// ---------------------------------------------------------------- feeds

#[derive(serde::Deserialize)]
struct CatalogToml {
    launcher: Option<CatalogItem>,
    #[serde(default)]
    apps: Vec<CatalogItem>,
}

#[derive(serde::Deserialize)]
struct CatalogItem {
    id: String,
    releases: Option<CatalogReleases>,
}

#[derive(serde::Deserialize)]
struct CatalogReleases {
    stable: Option<CatalogRelease>,
    prerelease: Option<CatalogRelease>,
}

#[derive(serde::Deserialize)]
struct CatalogRelease {
    #[serde(default)]
    version: String,
    published_at: Option<String>,
    #[serde(default)]
    prerelease: bool,
    #[serde(default)]
    notes_markdown: String,
    html_url: Option<String>,
    #[serde(default)]
    assets: Vec<CatalogAsset>,
}

#[derive(serde::Deserialize)]
struct CatalogAsset {
    #[serde(default)]
    name: String,
    #[serde(default)]
    download_url: String,
    size_bytes: Option<u64>,
    sha256: Option<String>,
}

fn catalog_release(r: CatalogRelease, pre_default: bool) -> Option<Release> {
    if r.version.trim().is_empty() {
        return None;
    }
    let rel = Release {
        version: r.version,
        date: r.published_at,
        prerelease: r.prerelease || pre_default,
        notes: r.notes_markdown,
        url: r.html_url,
        assets: r
            .assets
            .into_iter()
            .map(|x| Asset {
                name: x.name,
                url: x.download_url,
                size: x.size_bytes,
                sha256: x.sha256.map(|s| s.to_ascii_lowercase()),
            })
            .collect(),
    };
    rel.installer().is_some().then_some(rel)
}

/// Parse ArtCraft's `launcher-catalog.toml` into `feed.stable` and `feed.pre`.
pub fn parse_catalog_toml(text: &str, feed: &mut Feed) -> Result<()> {
    let cat: CatalogToml = toml::from_str(text).context("parse ArtCraft launcher-catalog.toml")?;
    for item in cat.launcher.into_iter().chain(cat.apps) {
        let Some(rels) = item.releases else { continue };
        if let Some(stable) = rels.stable.and_then(|r| catalog_release(r, false)) {
            feed.stable.insert(item.id.clone(), stable);
        }
        if let Some(pre) = rels.prerelease.and_then(|r| catalog_release(r, true)) {
            feed.pre.insert(item.id, pre);
        }
    }
    Ok(())
}

pub async fn fetch(prereleases: bool) -> Result<Feed> {
    use futures_util::StreamExt;
    let mut feed = Feed::default();
    match http::get_cached(FEED_URL, &[], Duration::from_secs(10 * 60)).await {
        Ok(f) => {
            let text = String::from_utf8_lossy(&f.body);
            if let Err(e) = parse_catalog_toml(&text, &mut feed) {
                log::warn!("craft catalog parse: {e:#}");
            }
        }
        Err(e) => log::warn!("craft feed: {e}"),
    }
    // Apps not in launcher-catalog.toml (ArtCraft studio, or any fallback when the feed fails)
    // come from GitHub in parallel.
    let missing: Vec<usize> = APPS.iter().enumerate().filter(|(_, a)| !feed.stable.contains_key(a.key)).map(|(i, _)| i).collect();
    let fetched: Vec<(usize, Result<Vec<Release>>)> = futures_util::stream::iter(missing)
        .map(|i| async move { (i, releases(&APPS[i], true).await) })
        .buffer_unordered(4)
        .collect()
        .await;
    for (i, res) in fetched {
        let a = &APPS[i];
        match res {
            Ok(list) => {
                let (stable, pre) = split_newest(list);
                if let Some(r) = stable {
                    feed.stable.insert(a.key.to_string(), r);
                }
                if let Some(r) = pre {
                    feed.pre.entry(a.key.to_string()).or_insert(r);
                }
            }
            Err(e) => log::warn!("{}: {e}", a.repo),
        }
    }
    // A pre-release no newer than the final release is not one to move to.
    let stable = feed.stable.clone();
    feed.pre.retain(|k, r| stable.get(k).is_none_or(|s| version::newer(&r.version, &s.version)));
    for a in APPS {
        let newest = if prereleases { feed.pre.get(a.key).or(feed.stable.get(a.key)) } else { feed.stable.get(a.key) };
        if let Some(r) = newest {
            feed.latest.insert(a.key.to_string(), r.clone());
        }
    }
    if feed.latest.is_empty() {
        bail!("Could not reach the ArtCraft release feed or GitHub");
    }
    Ok(feed)
}

/// Releases from GitHub, newest first, only ones with a Windows installer.
pub async fn releases(a: &AppDef, prereleases: bool) -> Result<Vec<Release>> {
    let url = format!("https://api.github.com/repos/{}/releases?per_page=40", a.repo);
    let f = http::get_cached(&url, &[("Accept", "application/vnd.github+json")], Duration::from_secs(10 * 60)).await?;
    let v: Value = serde_json::from_slice(&f.body).context("GitHub answer")?;
    let arr = v.as_array().ok_or_else(|| anyhow!("GitHub: {}", v["message"].as_str().unwrap_or("unexpected answer")))?;
    let mut out = Vec::new();
    for r in arr {
        if r["draft"].as_bool() == Some(true) {
            continue;
        }
        let tag = r["tag_name"].as_str().unwrap_or("");
        if !tag.starts_with(a.tag_prefix) {
            continue;
        }
        let pre = r["prerelease"].as_bool().unwrap_or(false);
        if pre && !prereleases {
            continue;
        }
        let assets: Vec<Asset> = r["assets"]
            .as_array()
            .map(|a| {
                a.iter()
                    .map(|x| Asset {
                        name: x["name"].as_str().unwrap_or("").to_string(),
                        url: x["browser_download_url"].as_str().unwrap_or("").to_string(),
                        size: x["size"].as_u64(),
                        sha256: x["digest"].as_str().and_then(|d| d.strip_prefix("sha256:")).map(|s| s.to_ascii_lowercase()),
                    })
                    .collect()
            })
            .unwrap_or_default();
        let rel = Release {
            version: tag.trim_start_matches(a.tag_prefix).to_string(),
            date: r["published_at"].as_str().map(String::from),
            prerelease: pre,
            notes: r["body"].as_str().unwrap_or("").to_string(),
            url: r["html_url"].as_str().map(String::from),
            assets,
        };
        if rel.installer().is_some() {
            out.push(rel);
        }
    }
    out.sort_by(|x, y| version::cmp(&y.version, &x.version));
    Ok(out)
}

/// Release notes markdown to plain lines: its section headings as "## " / "### " lines (see
/// `notes`), every bullet as a line.
pub fn note_lines(md: &str) -> Vec<String> {
    let link = regex::Regex::new(r"\[([^\]]+)\]\([^)]+\)").unwrap();
    let mut out = Vec::new();
    for line in md.lines() {
        let l = line.trim();
        if let Some(h) = markdown_heading(l) {
            out.push(h);
            continue;
        }
        let Some(item) = l.strip_prefix("* ").or_else(|| l.strip_prefix("- ")) else { continue };
        let mut t = link.replace_all(item, "$1").to_string();
        if let Some(i) = t.find(" by @") {
            t.truncate(i);
        }
        let t = t.replace("**", "").replace('`', "").replace(" \u{2014} ", ", ").replace(" \u{2013} ", ", ").replace('\u{2014}', ", ").replace('\u{2013}', "-");
        let t = t.trim().trim_end_matches('.').to_string();
        if !t.is_empty() && !t.starts_with("@") {
            out.push(t);
        }
    }
    crate::notes::tidy_headings(out)
}

/// The change list of a release: its bullets, or for a release written as prose its sentences.
/// GitHub's stock text ("See the assets below to download this version and install") and a lone
/// "Full Changelog" link are no notes, so those show that none is published.
pub fn release_lines(md: &str) -> Vec<String> {
    let mut lines = note_lines(md);
    if !lines.iter().any(|l| !l.starts_with('#')) {
        lines = crate::notes::text_lines(md)
            .into_iter()
            .filter(|l| {
                let low = l.to_ascii_lowercase();
                !(low.contains("see the assets") || low.contains("download this version") || low.starts_with("full changelog"))
            })
            .collect();
        lines = crate::notes::tidy_headings(lines);
    }
    if lines.iter().any(|l| !l.starts_with('#')) {
        lines
    } else {
        vec![super::other::NO_NOTES.to_string()]
    }
}

/// "## What's Changed" as a heading line; boilerplate sections (contributors, the full
/// changelog link, downloads) are not headings worth showing.
pub fn markdown_heading(l: &str) -> Option<String> {
    let level = l.chars().take_while(|c| *c == '#').count();
    if level == 0 || l.chars().nth(level) != Some(' ') {
        return None;
    }
    let link = regex::Regex::new(r"\[([^\]]+)\]\([^)]+\)").unwrap();
    let text = link.replace_all(l[level..].trim(), "$1").replace("**", "").replace('`', "").trim().trim_end_matches(':').to_string();
    let low = text.to_ascii_lowercase();
    if text.is_empty() || ["contributor", "full changelog", "download", "checksum", "sha256", "assets", "installation"].iter().any(|w| low.contains(w)) {
        return None;
    }
    Some(format!("{} {text}", if level <= 2 { "##" } else { "###" }))
}

// ---------------------------------------------------------------- installed apps

pub fn scan(uninstall: &[winutil::UninstallEntry]) -> Vec<Installed> {
    let mut out = Vec::new();
    for a in APPS {
        let entry = uninstall.iter().find(|e| {
            let name_match = e.display_name.eq_ignore_ascii_case(a.name)
                || (a.key == "pdfcraft" && e.display_name.eq_ignore_ascii_case("PrintCraft"));
            name_match
                && (e.publisher.contains("Learning Machines")
                    || e.publisher.to_ascii_lowercase().contains("storyteller")
                    || e.url_update_info.contains("storytold")
                    || e.url_update_info.contains("artcraft")
                    || e.publisher.is_empty()
                    || a.key == "artcraft"
                    || (a.key == "solidcraft" && (e.publisher.contains("SolidCraft") || e.publisher.contains("Tangency")))
                    || (a.key == "mailcraft" && (e.publisher.contains("MailCraft") || e.publisher.contains("UCSLabs"))))
        });
        let Some(e) = entry else { continue };
        let exe_name = if a.key == "artcraft" { "ArtCraft.exe".to_string() } else { format!("{}.exe", a.key) };
        let mut candidates: Vec<PathBuf> = Vec::new();
        if !e.install_location.is_empty() {
            candidates.push(winutil::pathbuf(&e.install_location));
        }
        let icon = e.display_icon.split(',').next().unwrap_or("").trim_matches('"').to_string();
        if icon.to_ascii_lowercase().ends_with(".exe") {
            if let Some(p) = PathBuf::from(&icon).parent() {
                candidates.push(p.to_path_buf());
            }
        }
        candidates.extend(usual_dirs(&paths::program_files(), &paths::local_app_data(), a.name));
        let dir = candidates.into_iter().find(|d| d.join(&exe_name).exists() || (d.exists() && a.key == "artcraft"));
        let exe = dir.as_ref().map(|d| d.join(&exe_name)).filter(|p| p.exists());
        let msi_code = if e.key.starts_with('{') { Some(e.key.clone()) } else { None };
        let mut uninstall_cmd = if let Some(code) = &msi_code {
            Some(vec!["msiexec.exe".to_string(), "/x".into(), code.clone(), "/qn".into(), "/norestart".into()])
        } else if !e.quiet_uninstall_string.is_empty() {
            Some(winutil::split_program_line(&e.quiet_uninstall_string))
        } else if !e.uninstall_string.is_empty() {
            let mut v = winutil::split_program_line(&e.uninstall_string);
            v.push("/S".into());
            Some(v)
        } else {
            None
        };
        if uninstall_cmd.as_ref().is_some_and(|v| v.is_empty()) {
            uninstall_cmd = None;
        }
        let updated_at = winutil::install_date_iso(&e.install_date)
            .or_else(|| exe.as_ref().and_then(|p| p.metadata().ok()).and_then(|m| m.modified().ok()).map(|t| chrono::DateTime::<chrono::Utc>::from(t).to_rfc3339()));
        out.push(Installed {
            id: format!("craft:{}", a.key),
            source: Source::Craft,
            name: a.name.to_string(),
            code: a.code.into(),
            fg: a.fg.into(),
            bg: a.bg.into(),
            version: e.display_version.clone(),
            missing: exe.is_none() && dir.is_none(),
            install_dir: dir,
            exe,
            uninstall: uninstall_cmd,
            updated_at,
            size_hint: Some(e.estimated_size_kb * 1024).filter(|s| *s > 0),
            tagline: Some(a.tagline.into()),
            channel: None,
            read_only: false,
            store: None,
            icon_remote: None,
            data: SourceData::Craft { key: a.key.to_string(), msi_product_code: msi_code, for_everyone: e.hive != "HKCU" },
        });
    }
    out
}

/// The newest final release and the newest pre-release of a release list (newest first).
pub fn split_newest(list: Vec<Release>) -> (Option<Release>, Option<Release>) {
    let stable = list.iter().find(|r| !r.prerelease).cloned();
    let pre = list.into_iter().find(|r| r.prerelease);
    (stable, pre)
}

pub fn latest(inst: &Installed, feed: &Feed) -> Option<Latest> {
    latest_with(inst, feed, None)
}

/// The newest release an installed app is offered: its pre-releases when the user chose them for
/// it (`choice`), else as the Craft apps' pre-release setting says.
pub fn latest_with(inst: &Installed, feed: &Feed, choice: Option<bool>) -> Option<Latest> {
    let SourceData::Craft { key, .. } = &inst.data else { return None };
    let r = match choice {
        Some(true) => feed.pre.get(key).or_else(|| feed.stable.get(key)),
        Some(false) => feed.stable.get(key),
        None => feed.latest.get(key),
    }?;
    Some(Latest { version: r.version.clone(), size: r.installer().and_then(|a| a.size), note: None })
}

/// Does the app have a pre-release out (or did the user choose for it)? Then the user can
/// choose: what it follows now (`choice`, else the Craft apps' setting).
pub fn follows_pre(inst: &Installed, feed: &Feed, choice: Option<bool>, setting: bool) -> Option<bool> {
    let SourceData::Craft { key, .. } = &inst.data else { return None };
    (feed.pre.contains_key(key) || choice.is_some()).then(|| choice.unwrap_or(setting))
}

pub fn catalog_entries(feed: &Feed, installed: &[Installed]) -> Vec<CatalogEntry> {
    let mut out = Vec::new();
    for a in APPS {
        // Installed ones stay listed (marked installed, with Open), so the list is the whole family.
        let is_installed = installed.iter().any(|i| i.id == format!("craft:{}", a.key));
        let Some(r) = feed.latest.get(a.key) else { continue };
        out.push(CatalogEntry {
            id: format!("craft:{}", a.key),
            source: Source::Craft,
            name: a.name.into(),
            code: a.code.into(),
            fg: a.fg.into(),
            bg: a.bg.into(),
            icon_url: None,
            icon_miss: false,
            version: r.version.clone(),
            size: r.installer().and_then(|x| x.size),
            tagline: Some(a.tagline.into()),
            description: super::about::craft(a.key).map(String::from),
            blocked: None,
            group: Source::Craft.group().into(),
            prerelease: r.prerelease,
            installed: is_installed,
            pick_version: true,
        });
    }
    out
}

/// The versions of an app, newest first. Pre-releases newer than the newest final release are
/// listed (marked) whatever `prereleases` says, so they can be chosen; it says which is the newest.
pub async fn versions(key: &str, installed: Option<&str>, prereleases: bool) -> Result<Vec<VersionInfo>> {
    let a = def(key).ok_or_else(|| anyhow!("unknown app"))?;
    let mut list = releases(a, true).await?;
    if let Some(stable) = list.iter().find(|r| !r.prerelease).map(|r| r.version.clone()) {
        list.retain(|r| !r.prerelease || version::newer(&r.version, &stable) || installed.is_some_and(|v| version::cmp(v, &r.version).is_eq()));
    }
    let newest = list.iter().find(|r| prereleases || !r.prerelease).map(|r| r.version.clone());
    Ok(list
        .into_iter()
        .take(25)
        .map(|r| VersionInfo {
            installed: installed.is_some_and(|v| version::cmp(v, &r.version).is_eq()),
            latest: newest.as_deref() == Some(r.version.as_str()),
            notes: release_lines(&r.notes),
            notes_url: r.url.clone(),
            size: r.installer().and_then(|x| x.size),
            date: r.date.clone(),
            prerelease: r.prerelease,
            version: r.version,
        })
        .collect())
}

async fn find_release(a: &AppDef, ver: Option<&str>, feed: Option<&Feed>, prereleases: bool) -> Result<Release> {
    if ver.is_none() {
        if let Some(r) = feed.and_then(|f| f.latest.get(a.key)) {
            return Ok(r.clone());
        }
    }
    let list = releases(a, true).await?;
    match ver {
        Some(v) => list.into_iter().find(|r| version::cmp(&r.version, v).is_eq()).ok_or_else(|| anyhow!("{} {} is not on GitHub", a.name, v)),
        None => list.into_iter().find(|r| prereleases || !r.prerelease).ok_or_else(|| anyhow!("{} has no Windows release yet", a.name)),
    }
}

/// SHA-256 for an asset: from the feed/GitHub digest, or the release's SHA256SUMS.txt.
async fn sha_for(r: &Release, asset: &Asset) -> Option<String> {
    if let Some(s) = &asset.sha256 {
        return Some(s.clone());
    }
    let sums = r.sums()?;
    let f = http::get_cached(&sums.url, &[], Duration::from_secs(24 * 3600)).await.ok()?;
    let text = String::from_utf8_lossy(&f.body);
    text.lines().find_map(|l| {
        let mut it = l.split_whitespace();
        let h = it.next()?;
        let n = it.next()?.trim_start_matches('*');
        (n == asset.name).then(|| h.to_ascii_lowercase())
    })
}

/// Where the installers put an app: since 0.17 in an ArtCraft folder, for everyone or only for
/// this user. Their uninstall entries name no folder.
fn usual_dirs(program_files: &Path, local: &Path, name: &str) -> Vec<PathBuf> {
    vec![
        program_files.join(name),
        program_files.join("ArtCraft").join(name),
        local.join("Programs").join(name),
        local.join("Programs").join("ArtCraft").join(name),
        local.join(name),
    ]
}

/// msiexec for a Craft app. Since 0.17 the installers default to "only for me" and stop (1603)
/// while a copy for everyone is there, so the update of such a copy has to say it is for everyone.
fn msi_step(name: &str, version: &str, msi: &Path, log: PathBuf, for_everyone: bool) -> Step {
    let mut args: Vec<String> = vec!["/i".into(), msi.to_string_lossy().into(), "/qn".into(), "/norestart".into(), "MSIFASTINSTALL=7".into()];
    if for_everyone {
        args.push("ALLUSERS=1".into());
    }
    args.extend(["/l*".to_string(), log.to_string_lossy().into()]);
    Step::Run { exe: PathBuf::from("msiexec.exe"), args, cwd: None, ok_codes: vec![0, 3010, 1641], elevated: true, label: format!("Installing {name} {version}"), log: Some(log) }
}

pub async fn plan_install(key: &str, ver: Option<&str>, kind: JobKind, current: Option<&Installed>, feed: Option<&Feed>, prereleases: bool) -> Result<Plan> {
    let a = def(key).ok_or_else(|| anyhow!("unknown Craft app {key}"))?;
    let r = find_release(a, ver, feed, prereleases).await?;
    let asset = r.installer().cloned().ok_or_else(|| anyhow!("{} {} has no Windows installer", a.name, r.version))?;
    let sha = sha_for(&r, &asset).await;
    let dest = paths::downloads().join("craft").join(&asset.name);
    let dl = Download { url: asset.url.clone(), dest: dest.clone(), size: asset.size, sha256: sha, md5: None, signer: None, sha512: None, headers: vec![] };
    super::require_checked(&dl, &format!("{} {}", a.name, r.version))?;
    let log = paths::logs().join(format!("{}-{}.log", a.key, r.version));
    let mut steps = Vec::new();
    // MSI will not downgrade over a newer copy, so a roll back removes the current one first.
    let downgrade = current.is_some_and(|c| version::newer(&c.version, &r.version));
    if downgrade || kind == JobKind::Repair {
        if let Some(c) = current {
            if let Some(u) = &c.uninstall {
                steps.push(Step::Run {
                    exe: PathBuf::from(&u[0]),
                    args: u[1..].to_vec(),
                    cwd: None,
                    ok_codes: vec![0, 1605, 3010],
                    elevated: u[0].to_ascii_lowercase().contains("msiexec"),
                    label: format!("Removing {} {}", a.name, c.version),
                    log: None,
                });
            }
        }
    }
    let is_msi = asset.name.to_ascii_lowercase().ends_with(".msi");
    if is_msi {
        let for_everyone = current.is_some_and(|c| matches!(c.data, SourceData::Craft { for_everyone: true, .. }));
        steps.push(msi_step(a.name, &r.version, &dest, log, for_everyone));
    } else {
        steps.push(Step::Run {
            exe: dest.clone(),
            args: vec!["/S".into()],
            cwd: None,
            ok_codes: vec![0],
            elevated: false,
            label: format!("Installing {} {}", a.name, r.version),
            log: None,
        });
    }
    Ok(Plan {
        app_id: format!("craft:{}", a.key),
        kind,
        name: a.name.to_string(),
        to_version: r.version.clone(),
        downloads: vec![dl],
        steps,
        block_dirs: current.and_then(|c| c.install_dir.clone()).into_iter().collect(),
        block_names: vec![format!("{}.exe", a.key)],
        verify: Verify::Version { app_id: format!("craft:{}", a.key), version: r.version.clone() },
        fallback: None,
        cleanup: vec![dest],
    })
}

pub fn plan_uninstall(inst: &Installed) -> Result<Plan> {
    let u = inst.uninstall.clone().filter(|u| !u.is_empty()).ok_or_else(|| anyhow!("{} has no uninstaller registered", inst.name))?;
    let elevated = u[0].to_ascii_lowercase().contains("msiexec");
    Ok(Plan {
        app_id: inst.id.clone(),
        kind: JobKind::Uninstall,
        name: inst.name.clone(),
        to_version: inst.version.clone(),
        downloads: vec![],
        steps: vec![Step::Run {
            exe: PathBuf::from(&u[0]),
            args: u[1..].to_vec(),
            cwd: None,
            ok_codes: vec![0, 1605, 3010],
            elevated,
            label: format!("Uninstalling {}", inst.name),
            log: None,
        }],
        block_dirs: inst.install_dir.iter().cloned().collect(),
        block_names: vec![],
        verify: Verify::Removed { app_id: inst.id.clone() },
        fallback: None,
        cleanup: vec![],
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rel(v: &str, pre: bool) -> Release {
        Release { version: v.into(), date: None, prerelease: pre, notes: String::new(), url: None, assets: vec![] }
    }

    #[test]
    fn each_app_follows_pre_releases_by_its_own_choice() {
        let inst = Installed {
            id: "craft:photocraft".into(),
            source: Source::Craft,
            name: "PhotoCraft".into(),
            code: "Ph".into(),
            fg: String::new(),
            bg: String::new(),
            version: "1.4.0".into(),
            install_dir: None,
            exe: None,
            uninstall: None,
            updated_at: None,
            size_hint: None,
            tagline: None,
            channel: None,
            missing: false,
            read_only: false,
            icon_remote: None,
            data: SourceData::Craft { key: "photocraft".into(), msi_product_code: None, for_everyone: true },
            store: None,
        };
        let mut feed = Feed::default();
        feed.stable.insert("photocraft".into(), rel("1.5.0", false));
        feed.pre.insert("photocraft".into(), rel("1.6.0-beta.2", true));
        // The Craft apps' setting is off: the newest is the final release.
        feed.latest.insert("photocraft".into(), rel("1.5.0", false));
        let v = |c: Option<bool>| latest_with(&inst, &feed, c).map(|l| l.version);
        assert_eq!(v(None).as_deref(), Some("1.5.0"));
        assert_eq!(v(Some(true)).as_deref(), Some("1.6.0-beta.2"));
        assert_eq!(v(Some(false)).as_deref(), Some("1.5.0"));
        // The choice is offered while a pre-release is out, or once the user made one.
        assert_eq!(follows_pre(&inst, &feed, None, false), Some(false));
        assert_eq!(follows_pre(&inst, &feed, None, true), Some(true));
        let quiet = Feed { pre: Default::default(), ..feed.clone() };
        assert_eq!(follows_pre(&inst, &quiet, None, false), None);
        assert_eq!(follows_pre(&inst, &quiet, Some(true), false), Some(true));
        // With no pre-release out, following them gets the final release.
        assert_eq!(latest_with(&inst, &quiet, Some(true)).map(|l| l.version).as_deref(), Some("1.5.0"));
        let (s, p) = split_newest(vec![rel("2.0.0-rc.1", true), rel("1.9.0", false), rel("1.9.0-rc.1", true)]);
        assert_eq!((s.map(|r| r.version), p.map(|r| r.version)), (Some("1.9.0".to_string()), Some("2.0.0-rc.1".to_string())));
    }

    #[test]
    fn a_copy_for_everyone_is_updated_for_everyone() {
        let args = |for_everyone: bool| match msi_step("PhotoCraft", "0.17.0", Path::new(r"C:\d\photocraft.msi"), PathBuf::from(r"C:\l\p.log"), for_everyone) {
            Step::Run { args, .. } => args,
            _ => panic!("not a program"),
        };
        // Without it the 0.17 installers stop: "This app is already installed for everyone".
        assert!(args(true).iter().any(|a| a == "ALLUSERS=1"));
        // A copy only for this user, or no copy, is left to the installer's default.
        assert!(!args(false).iter().any(|a| a.starts_with("ALLUSERS")));
        // The log switch stays right before its path.
        let a = args(true);
        assert_eq!(a[a.len() - 2..], ["/l*".to_string(), r"C:\l\p.log".to_string()]);
    }

    #[test]
    fn apps_are_found_in_the_folders_of_the_new_installers() {
        let d = usual_dirs(Path::new(r"C:\Program Files"), Path::new(r"C:\Users\Alex\AppData\Local"), "PhotoCraft");
        assert!(d.contains(&PathBuf::from(r"C:\Program Files\PhotoCraft")));
        assert!(d.contains(&PathBuf::from(r"C:\Program Files\ArtCraft\PhotoCraft")));
        assert!(d.contains(&PathBuf::from(r"C:\Users\Alex\AppData\Local\Programs\ArtCraft\PhotoCraft")));
    }

    #[test]
    fn notes_become_plain_bullets() {
        let md = "## What's Changed\n* AUDIT and RECOVER: fix database errors (part of #406) by @vangel76 in https://github.com/x/pull/411\n* Add [docking](https://x) to CADCraft by @sky in https://x\n\n**Full Changelog**: https://x";
        let v = note_lines(md);
        assert_eq!(v, vec!["AUDIT and RECOVER: fix database errors (part of #406)", "Add docking to CADCraft"]);
        // No em or en dashes anywhere in the UI.
        let v = note_lines("* Scenarios P20 (4\u{2013}5 GB PSB) \u{2014} not run yet");
        assert_eq!(v, vec!["Scenarios P20 (4-5 GB PSB), not run yet"]);
    }

    #[test]
    fn prose_releases_keep_their_text_and_empty_ones_say_so() {
        assert_eq!(release_lines("This is a beta release. It contains the new FAL API Key support. "), vec!["This is a beta release. It contains the new FAL API Key support"]);
        // GitHub's stock text and a lone compare link are no notes.
        for md in ["See the assets below to download this version and install.", "Production build of ArtCraft. See the assets below to download and install.", "**Full Changelog**: https://github.com/storytold/photocraft/compare/v0.1.0...v0.1.1", ""] {
            assert_eq!(release_lines(md), vec![super::super::other::NO_NOTES], "{md}");
        }
        // Bullets as before.
        assert_eq!(release_lines("## What's Changed\n* Add docking by @sky in https://x\n"), vec!["Add docking"]);
    }

    #[test]
    fn picks_x64_msi() {
        let r = Release {
            version: "0.12.0".into(),
            date: None,
            prerelease: false,
            notes: String::new(),
            url: None,
            assets: vec![
                Asset { name: "photocraft-0.12.0-windows-arm64.msi".into(), url: String::new(), size: None, sha256: None },
                Asset { name: "photocraft-0.12.0-windows-x64-portable.zip".into(), url: String::new(), size: None, sha256: None },
                Asset { name: "photocraft-0.12.0-windows-x64.msi".into(), url: String::new(), size: None, sha256: None },
            ],
        };
        assert_eq!(r.installer().unwrap().name, "photocraft-0.12.0-windows-x64.msi");
    }

    fn entry(name: &str, publisher: &str, update_info: &str) -> winutil::UninstallEntry {
        winutil::UninstallEntry {
            key: "{11111111-2222-3333-4444-555555555555}".into(),
            hive: "HKLM",
            display_name: name.into(),
            display_version: "0.2.0".into(),
            publisher: publisher.into(),
            url_update_info: update_info.into(),
            ..Default::default()
        }
    }

    #[test]
    fn the_newer_apps_are_found_with_what_their_installers_register() {
        for (id, e) in [
            ("craft:texturecraft", entry("TextureCraft", "Learning Machines LLC", "https://getartcraft.com/apps/texturecraft")),
            ("craft:craft-anything", entry("Craft Anything", "Learning Machines LLC", "https://getartcraft.com/apps/craft-anything")),
            // A community app: its publisher and update page are not ArtCraft's.
            ("craft:solidcraft", entry("SolidCraft", "SolidCraft contributors", "https://github.com/bherbruck/solidcraft/releases")),
        ] {
            let found = scan(&[e]);
            assert_eq!(found.iter().map(|i| i.id.as_str()).collect::<Vec<_>>(), vec![id]);
            assert!(matches!(found[0].data, SourceData::Craft { for_everyone: true, .. }));
        }
        // Another program that only shares the name is not it.
        assert!(scan(&[entry("SolidCraft", "Someone Else", "https://example.com")]).is_empty());
    }

    #[test]
    fn the_newer_apps_are_offered_from_their_own_repos() {
        let mut feed = Feed::default();
        for (key, repo) in [
            ("texturecraft", "storytold/texturecraft"),
            ("materialcraft", "storytold/materialcraft"),
            ("anicraft", "storytold/anicraft"),
            ("craft-anything", "storytold/craft-anything"),
            ("solidcraft", "tangency-labs/solidcraft"),
            ("mailcraft", "UCSLabs/mailcraft"),
        ] {
            assert_eq!(def(key).map(|a| a.repo), Some(repo));
            feed.latest.insert(key.to_string(), rel("0.2.0", false));
        }
        let ids: Vec<String> = catalog_entries(&feed, &[]).into_iter().map(|e| e.id).collect();
        assert_eq!(ids, vec!["craft:anicraft", "craft:texturecraft", "craft:materialcraft", "craft:craft-anything", "craft:solidcraft", "craft:mailcraft"]);
    }

    #[test]
    fn launcher_catalog_toml_parses_launcher_and_apps_with_sha256() {
        let toml = r#"
[launcher]
id = "artcraft-launcher"
[launcher.releases.stable]
version = "0.20.9"
html_url = "https://github.com/storytold/craft-launcher/releases/tag/v0.20.9"
prerelease = false
[[launcher.releases.stable.assets]]
name = "artcraft-launcher-0.20.9-windows-x64.msi"
download_url = "https://example.invalid/launcher.msi"
sha256 = "AABBCC"

[[apps]]
id = "photocraft"
[apps.releases.stable]
version = "0.24.6"
[[apps.releases.stable.assets]]
name = "photocraft-0.24.6-windows-x64.msi"
download_url = "https://example.invalid/photocraft.msi"
sha256 = "DDEEFF"
[apps.releases.prerelease]
version = "0.25.0-rc.1"
prerelease = true
[[apps.releases.prerelease.assets]]
name = "photocraft-0.25.0-rc.1-windows-x64.msi"
download_url = "https://example.invalid/photocraft-rc.msi"
sha256 = "112233"
"#;
        let mut feed = Feed::default();
        parse_catalog_toml(toml, &mut feed).unwrap();
        let l = feed.stable.get("artcraft-launcher").unwrap();
        assert_eq!(l.version, "0.20.9");
        assert_eq!(l.installer().unwrap().sha256.as_deref(), Some("aabbcc"));
        assert_eq!(feed.stable.get("photocraft").unwrap().version, "0.24.6");
        assert_eq!(feed.pre.get("photocraft").unwrap().version, "0.25.0-rc.1");
        // Former name PrintCraft still matches PdfCraft.
        let found = scan(&[entry("PrintCraft", "Learning Machines LLC", "")]);
        assert_eq!(found.iter().map(|i| i.id.as_str()).collect::<Vec<_>>(), vec!["craft:pdfcraft"]);
        // Community app MailCraft matches its publisher.
        let mail = scan(&[entry("MailCraft", "MailCraft contributors", "")]);
        assert_eq!(mail.iter().map(|i| i.id.as_str()).collect::<Vec<_>>(), vec!["craft:mailcraft"]);
    }
}
