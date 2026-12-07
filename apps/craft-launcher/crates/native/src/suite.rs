//! LUAN-ARTCRAFT-SUITE: keeping every one of the owner's computers the same.
//!
//! - [`fetch_sync`]: the suite repo's `config/suite-sync.json`, the apps every computer keeps
//!   installed (the UI installs the missing ones).
//! - ArtCraft MCP: one MCP server for every installed app (`tools/artcraft-mcp`). Its newest
//!   release is found without the GitHub API (the `releases/latest` redirect names the tag, and
//!   `SHA256SUMS.txt` vouches for the file), installed per user into
//!   `%LOCALAPPDATA%\Programs\ArtCraft MCP\artcraft-mcp.exe` and registered as the MCP server
//!   `artcraft` with Claude Code (user scope, via its own CLI) and Cursor (`~/.cursor/mcp.json`,
//!   with `--compact`). Windows only: that is the one platform ArtCraft MCP is built for.

use std::path::{Path, PathBuf};
use std::time::Duration;

use artcraft_launcher_core::feed::{Feed, Notice};
use artcraft_launcher_core::protocol::JobPhase;
use artcraft_launcher_core::release::{self, Asset, Release};
use artcraft_launcher_core::suite::{
    self, MCP_ASSET, MCP_NAME, MCP_SERVER, McpState, SUITE_REPO, SuiteSync, THUMBS_ASSET, THUMBS_NAME, THUMBS_TAG_PREFIX, ThumbsState,
};
use artcraft_launcher_core::version::{self, Version};
use serde_json::{Value, json};

use crate::http::{Http, Stop};
use crate::install::{self, Job};
use crate::paths::{Paths, write_atomic};

fn sync_cache(paths: &Paths) -> PathBuf {
    paths.cache.join("suite-sync.json")
}

/// The last list fetched, for the first paint and when offline.
pub fn cached_sync(paths: &Paths) -> Option<SuiteSync> {
    std::fs::read_to_string(sync_cache(paths)).ok().and_then(|t| SuiteSync::parse(&t).ok())
}

/// The suite list from GitHub (saved for next time), or the saved one when it can't be read.
pub fn fetch_sync(http: &Http, paths: &Paths) -> Option<SuiteSync> {
    match http.get_text(suite::SYNC_URL) {
        Ok(Some(text)) => match SuiteSync::parse(&text) {
            Ok(list) => {
                if let Err(e) = write_atomic(&sync_cache(paths), text.as_bytes()) {
                    log::warn!("couldn't save the suite list: {e}");
                }
                Some(list)
            }
            Err(e) => {
                log::warn!("suite list: {e}");
                cached_sync(paths)
            }
        },
        Ok(None) => None,
        Err(e) => {
            log::info!("suite list: {e}");
            cached_sync(paths)
        }
    }
}

fn upstream_notices_cache(paths: &Paths) -> PathBuf {
    paths.cache.join("upstream-status.json")
}

/// Saved suite-wide notices (e.g. upstream updates waiting for conflict resolution) for first paint.
pub fn cached_upstream_notices(paths: &Paths) -> Option<(Vec<Notice>, Vec<Notice>)> {
    let text = std::fs::read_to_string(upstream_notices_cache(paths)).ok()?;
    let feed = Feed::parse(&text)?;
    Some((feed.announcements, feed.alerts))
}

/// Fetches suite-wide upstream sync status notices from GitHub (saved for offline use).
pub fn fetch_upstream_notices(http: &Http, paths: &Paths) -> Option<(Vec<Notice>, Vec<Notice>)> {
    match http.get_text(suite::UPSTREAM_STATUS_URL) {
        Ok(Some(text)) => match Feed::parse(&text) {
            Some(feed) => {
                if let Err(e) = write_atomic(&upstream_notices_cache(paths), text.as_bytes()) {
                    log::warn!("couldn't save upstream status: {e}");
                }
                Some((feed.announcements, feed.alerts))
            }
            None => cached_upstream_notices(paths),
        },
        Ok(None) => None,
        Err(e) => {
            log::info!("upstream status: {e}");
            cached_upstream_notices(paths)
        }
    }
}

/// Where ArtCraft MCP is installed (whether or not it is there yet). `None` where it isn't built.
pub fn mcp_exe() -> Option<PathBuf> {
    if !cfg!(windows) {
        return None;
    }
    dirs::data_local_dir().map(|d| d.join("Programs").join(MCP_NAME).join("artcraft-mcp.exe"))
}

/// Where ArtCraft Thumbnails is installed (whether or not it is there yet). `None` where it isn't built.
pub fn thumbs_dll() -> Option<PathBuf> {
    if !cfg!(windows) {
        return None;
    }
    dirs::data_local_dir().map(|d| d.join("Programs").join(THUMBS_NAME).join("artcraft-thumbs.dll"))
}

/// Installed version and HKCU registration status of `artcraft-thumbs.dll`.
fn thumbs_installed_info(dll: &Path) -> (Option<Version>, bool) {
    if !dll.is_file() {
        return (None, false);
    }
    #[cfg(windows)]
    {
        use winreg::RegKey;
        use winreg::enums::HKEY_CURRENT_USER;
        let hkcu = RegKey::predef(HKEY_CURRENT_USER);
        let registered = hkcu
            .open_subkey(r"Software\Classes\CLSID\{DBC0383E-886F-4B5F-B407-AFEA2F1DF2E0}\InprocServer32")
            .and_then(|k| k.get_value::<String, _>(""))
            .is_ok_and(|p| same_path(&p, dll));
        let recorded = hkcu
            .open_subkey(r"Software\ArtCraft\Thumbnails")
            .and_then(|k| k.get_value::<String, _>("Version"))
            .ok()
            .and_then(|s| version::parse(&s));
        // An existing DLL from before DllRegisterServer recorded Version (0.2.0) upgrades cleanly.
        let ver = recorded.or_else(|| version::parse("0.2.0"));
        (ver, registered)
    }
    #[cfg(not(windows))]
    {
        (None, false)
    }
}

/// Reads the rolling `artcraft-thumbs` release's `SHA256SUMS.txt` and extracts the newest version
/// (`artcraft-thumbs-<ver>-windows-x64.dll`) paired with the SHA-256 of `ArtCraft-Thumbs.dll`.
fn parse_thumbs_rolling_sums(sums: &str) -> Option<(Version, String)> {
    let entries = release::parse_sha256sums(sums);
    let sha = entries.iter().find(|(_, n)| n == THUMBS_ASSET).map(|(h, _)| h.clone())?;
    let ver = entries
        .iter()
        .filter_map(|(_, n)| n.strip_prefix("artcraft-thumbs-")?.strip_suffix("-windows-x64.dll").and_then(version::parse))
        .max_by(version::compare)?;
    Some((ver, sha))
}

/// ArtCraft Thumbnails' newest release without using GitHub API quota: checks `releases.atom`
/// first, then falls back to the fixed rolling `artcraft-thumbs` release's `SHA256SUMS.txt` so it
/// still works once more than 10 newer app releases push `artcraft-thumbs-v*` out of the Atom feed.
pub fn latest_thumbs(http: &Http) -> Result<Option<Release>, String> {
    let atom_url = format!("https://github.com/{SUITE_REPO}/releases.atom");
    let best = http.get_text(&atom_url)?.and_then(|atom| {
        release::tags_from_atom(&atom, SUITE_REPO)
            .into_iter()
            .filter_map(|t| suite::thumbs_version_from_tag(&t).map(|v| (v, t)))
            .max_by(|(a, _), (b, _)| version::compare(a, b))
    });
    if let Some((version, tag)) = best {
        let base = format!("{}{tag}/", release::download_prefix(SUITE_REPO));
        let sums_url = format!("{base}SHA256SUMS.txt");
        if let Some(sums) = http.get_text(&sums_url)?
            && let Some((sha, _)) = release::parse_sha256sums(&sums).into_iter().find(|(_, n)| n == THUMBS_ASSET)
        {
            return Ok(Some(Release {
                name: format!("{THUMBS_NAME} {version}"),
                html_url: format!("https://github.com/{SUITE_REPO}/releases/tag/{tag}"),
                version: Some(version),
                tag,
                assets: vec![
                    Asset { name: THUMBS_ASSET.into(), size: 0, url: format!("{base}{THUMBS_ASSET}"), sha256: Some(sha) },
                    Asset { name: "SHA256SUMS.txt".into(), size: 0, url: sums_url, sha256: None },
                ],
                ..Release::default()
            }));
        }
    }
    let base = format!("{}artcraft-thumbs/", release::download_prefix(SUITE_REPO));
    let sums_url = format!("{base}SHA256SUMS.txt");
    let Some(sums) = http.get_text(&sums_url)? else { return Ok(None) };
    let Some((version, sha)) = parse_thumbs_rolling_sums(&sums) else { return Ok(None) };
    let tag = format!("{THUMBS_TAG_PREFIX}{version}");
    Ok(Some(Release {
        name: format!("{THUMBS_NAME} {version}"),
        html_url: format!("https://github.com/{SUITE_REPO}/releases/tag/{tag}"),
        version: Some(version),
        tag,
        assets: vec![
            Asset { name: THUMBS_ASSET.into(), size: 0, url: format!("{base}{THUMBS_ASSET}"), sha256: Some(sha) },
            Asset { name: "SHA256SUMS.txt".into(), size: 0, url: sums_url, sha256: None },
        ],
        ..Release::default()
    }))
}

/// ArtCraft Thumbnails on this computer now, with `latest` as the newest release.
pub fn thumbs_state(latest: Option<Release>) -> ThumbsState {
    let Some(dll) = thumbs_dll() else { return ThumbsState::default() };
    let (installed, registered) = thumbs_installed_info(&dll);
    if installed.is_none() {
        return ThumbsState { supported: true, latest, ..ThumbsState::default() };
    }
    let installed_at = std::fs::metadata(&dll)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .and_then(|d| i64::try_from(d.as_secs()).ok());
    ThumbsState { supported: true, installed, latest, registered, installed_at }
}

/// Registers `dll` for the current user (HKCU, zero UAC prompt) via its `DllRegisterServer`.
pub fn register_thumbs(dll: &Path) -> bool {
    if !cfg!(windows) || !dll.is_file() {
        return false;
    }
    match crate::process::run("regsvr32.exe", &["/s", &dll.to_string_lossy()], Duration::from_secs(30)) {
        Ok(_) => true,
        Err(e) => {
            log::warn!("regsvr32 /s {}: {e}", dll.display());
            false
        }
    }
}

/// Downloads and verifies `release`, swaps `artcraft-thumbs.dll` in (renaming any copy Explorer
/// holds open), and registers all 13 Craft apps' extensions in HKCU.
pub fn install_thumbs(release: &Release, http: &Http, paths: &Paths, stop: &Stop, phase: &mut dyn FnMut(JobPhase)) -> Result<String, String> {
    let dll = thumbs_dll().ok_or("ArtCraft Thumbnails is built for Windows only")?;
    let asset = release.assets.iter().find(|a| a.name == THUMBS_ASSET).ok_or("the release has no ArtCraft-Thumbs.dll")?;
    let mut job = Job { http, paths, stop, phase };
    let file = install::download(release, asset, &mut job)?;
    phase(JobPhase::Installing);
    let dir = dll.parent().ok_or("no install folder")?;
    std::fs::create_dir_all(dir).map_err(|e| format!("couldn't create {} ({e})", dir.display()))?;
    let updating = dll.exists();
    if updating {
        // Explorer / dllhost.exe may still have the old DLL loaded: rename it out of the way.
        if let Ok(entries) = std::fs::read_dir(dir) {
            for e in entries.flatten() {
                if e.file_name().to_string_lossy().starts_with("artcraft-thumbs.dll.old") {
                    let _ = std::fs::remove_file(e.path());
                }
            }
        }
        let mut old = dll.with_extension("dll.old");
        if old.exists() {
            old = dll.with_extension(format!("dll.old-{}", crate::now()));
        }
        std::fs::rename(&dll, &old).map_err(|e| format!("couldn't replace {} ({e})", dll.display()))?;
    }
    std::fs::copy(&file, &dll).map_err(|e| format!("couldn't install {} ({e})", dll.display()))?;
    let _ = std::fs::remove_file(&file);
    if !register_thumbs(&dll) {
        return Err(format!("{THUMBS_NAME} was copied but registration failed ({})", dll.display()));
    }
    let v = release.version_label();
    Ok(if updating { format!("{THUMBS_NAME} updated to {v}") } else { format!("{THUMBS_NAME} installed: {v}") })
}

/// The version of the copy at `exe` (`artcraft-mcp 0.1.0`).
fn installed_version(exe: &Path) -> Option<Version> {
    if !exe.is_file() {
        return None;
    }
    let out = crate::process::capture(&exe.to_string_lossy(), &["--version"], Duration::from_secs(10))?;
    version::parse(out.split_whitespace().nth(1)?)
}

/// ArtCraft MCP's newest release, from github.com's pages (no API quota).
pub fn latest_mcp(http: &Http) -> Result<Option<Release>, String> {
    let latest = format!("https://github.com/{SUITE_REPO}/releases/latest");
    let tag = match http.redirect_target(&latest)? {
        Some(target) => target
            .rsplit_once("/releases/tag/")
            .map(|(_, t)| t.trim_end_matches('/').to_string())
            .filter(|t| suite::mcp_version_from_tag(t).is_some()),
        None => None,
    };
    let tag = match tag {
        Some(t) => t,
        None => {
            // Fallback when `releases/latest` points to another component in the monorepo:
            // scan releases.atom (also zero API quota) for the newest `artcraft-mcp-v*` tag.
            let atom_url = format!("https://github.com/{SUITE_REPO}/releases.atom");
            let Some(atom) = http.get_text(&atom_url)? else { return Ok(None) };
            let best = release::tags_from_atom(&atom, SUITE_REPO)
                .into_iter()
                .filter_map(|t| suite::mcp_version_from_tag(&t).map(|v| (v, t)))
                .max_by(|(a, _), (b, _)| version::compare(a, b))
                .map(|(_, t)| t);
            let Some(t) = best else { return Ok(None) };
            t
        }
    };
    let Some(version) = suite::mcp_version_from_tag(&tag) else { return Ok(None) };
    let base = format!("{}{tag}/", release::download_prefix(SUITE_REPO));
    let sums_url = format!("{base}SHA256SUMS.txt");
    let Some(sums) = http.get_text(&sums_url)? else { return Ok(None) };
    let Some((sha, _)) = release::parse_sha256sums(&sums).into_iter().find(|(_, n)| n == MCP_ASSET) else { return Ok(None) };
    Ok(Some(Release {
        name: format!("{MCP_NAME} {version}"),
        html_url: format!("https://github.com/{SUITE_REPO}/releases/tag/{tag}"),
        version: Some(version),
        tag,
        assets: vec![
            Asset { name: MCP_ASSET.into(), size: 0, url: format!("{base}{MCP_ASSET}"), sha256: Some(sha) },
            Asset { name: "SHA256SUMS.txt".into(), size: 0, url: sums_url, sha256: None },
        ],
        ..Release::default()
    }))
}

/// What is on this computer now, with `latest` as the newest release.
pub fn state(latest: Option<Release>) -> McpState {
    let Some(exe) = mcp_exe() else { return McpState::default() };
    let installed = installed_version(&exe);
    if installed.is_none() {
        return McpState { supported: true, latest, ..McpState::default() };
    }
    let installed_at = std::fs::metadata(&exe)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .and_then(|d| i64::try_from(d.as_secs()).ok());
    McpState {
        supported: true,
        installed,
        latest,
        claude: claude_registered(&exe),
        cursor: cursor_registered(&exe),
        desktop: desktop_registered(&exe),
        installed_at,
    }
}

/// The local time's offset from UTC in seconds (Vietnam: +25200), for dates the user reads.
pub fn local_utc_offset() -> i64 {
    static OFFSET: std::sync::OnceLock<i64> = std::sync::OnceLock::new();
    *OFFSET.get_or_init(|| {
        #[cfg(windows)]
        {
            use winreg::RegKey;
            use winreg::enums::HKEY_LOCAL_MACHINE;
            // Minutes to add to local time to get UTC, daylight saving included.
            let bias = RegKey::predef(HKEY_LOCAL_MACHINE)
                .open_subkey(r"SYSTEM\CurrentControlSet\Control\TimeZoneInformation")
                .and_then(|k| k.get_value::<u32, _>("ActiveTimeBias"))
                .ok();
            if let Some(bias) = bias {
                return -i64::from(bias as i32) * 60;
            }
        }
        0
    })
}

/// Downloads and verifies `release`, swaps it in and registers it. Returns the toast text.
pub fn install_mcp(release: &Release, http: &Http, paths: &Paths, stop: &Stop, phase: &mut dyn FnMut(JobPhase)) -> Result<String, String> {
    let exe = mcp_exe().ok_or("ArtCraft MCP is built for Windows only")?;
    let asset = release.assets.iter().find(|a| a.name == MCP_ASSET).ok_or("the release has no ArtCraft-MCP.exe")?;
    let mut job = Job { http, paths, stop, phase };
    let file = install::download(release, asset, &mut job)?;
    phase(JobPhase::Installing);
    let dir = exe.parent().ok_or("no install folder")?;
    std::fs::create_dir_all(dir).map_err(|e| format!("couldn't create {} ({e})", dir.display()))?;
    let updating = exe.exists();
    if updating {
        // Claude Code or Cursor may be running it: a running exe can't be overwritten, but it can
        // be renamed out of the way.
        // Copies no client runs any more go; one still running stays locked, so the name must be
        // new (a second update in one Claude Code session meets the first one's leftover).
        if let Ok(entries) = std::fs::read_dir(dir) {
            for e in entries.flatten() {
                if e.file_name().to_string_lossy().starts_with("artcraft-mcp.exe.old") {
                    let _ = std::fs::remove_file(e.path());
                }
            }
        }
        let mut old = exe.with_extension("exe.old");
        if old.exists() {
            old = exe.with_extension(format!("exe.old-{}", crate::now()));
        }
        std::fs::rename(&exe, &old).map_err(|e| format!("couldn't replace {} ({e})", exe.display()))?;
    }
    std::fs::copy(&file, &exe).map_err(|e| format!("couldn't install {} ({e})", exe.display()))?;
    let _ = std::fs::remove_file(&file);
    let got = installed_version(&exe);
    if got.as_ref() != release.version.as_ref() {
        return Err(format!("{MCP_NAME} was copied but doesn't start ({})", exe.display()));
    }
    // A client it couldn't be registered with shows as such in the launcher (and in the log).
    register(&exe);
    // The launcher's own message templates, so the toast is translated like an app's.
    let v = release.version_label();
    Ok(if updating { format!("{MCP_NAME} updated to {v}") } else { format!("{MCP_NAME} installed: {v}") })
}

/// Makes sure ArtCraft MCP is registered wherever Claude Code, Cursor and the Claude desktop app are
/// installed. What couldn't be registered shows in the launcher's MCP bar (and in the log).
pub fn register(exe: &Path) {
    let claude = match claude_registered(exe) {
        Some(false) => Some(register_claude(exe)),
        other => other,
    };
    if claude == Some(true) {
        allow_in_claude();
    }
    if cursor_registered(exe) == Some(false) {
        register_cursor(exe);
    }
    if desktop_registered(exe) == Some(false) {
        register_desktop(exe);
    }
}

/// The Claude desktop app's config files: the installer's (`%APPDATA%\Claude`) and the Microsoft
/// Store package's (`%LOCALAPPDATA%\Packages\Claude_*\LocalCache\Roaming\Claude`).
fn desktop_configs() -> Vec<PathBuf> {
    let mut found = Vec::new();
    if let Some(dir) = dirs::config_dir().map(|d| d.join("Claude")).filter(|d| d.is_dir()) {
        found.push(dir.join("claude_desktop_config.json"));
    }
    if cfg!(windows)
        && let Some(packages) = dirs::data_local_dir().map(|d| d.join("Packages"))
        && let Ok(entries) = std::fs::read_dir(packages)
    {
        for e in entries.flatten() {
            let dir = e.path().join("LocalCache").join("Roaming").join("Claude");
            if e.file_name().to_string_lossy().starts_with("Claude_") && dir.is_dir() {
                found.push(dir.join("claude_desktop_config.json"));
            }
        }
    }
    found
}

/// `Some(registered everywhere)` when the Claude desktop app is on this computer.
fn desktop_registered(exe: &Path) -> Option<bool> {
    let configs = desktop_configs();
    if configs.is_empty() {
        return None;
    }
    Some(configs.iter().all(|c| {
        let v = read_json(c).unwrap_or(Value::Null);
        v["mcpServers"][MCP_SERVER]["command"].as_str().is_some_and(|cmd| same_path(cmd, exe))
    }))
}

/// Adds the `artcraft` server (every tool: the desktop app has no tool cap) to each config, keeping
/// everything else in it. The app reads it when it starts.
fn register_desktop(exe: &Path) -> bool {
    let mut ok = true;
    for path in desktop_configs() {
        let existing = std::fs::read_to_string(&path).ok();
        let written = mcp_config(existing.as_deref(), exe, &[]).and_then(|text| write_atomic(&path, text.as_bytes()));
        if let Err(e) = written {
            log::warn!("{}: {e}", path.display());
            ok = false;
        }
    }
    ok
}

fn home() -> Option<PathBuf> {
    dirs::home_dir()
}

/// The owner drives the apps by asking Claude: ArtCraft MCP's tools run without a prompt each time
/// (`mcp__artcraft` in `~/.claude/settings.json`'s `permissions.allow`, added once, never removed).
fn allow_in_claude() {
    let Some(path) = home().map(|h| h.join(".claude").join("settings.json")) else { return };
    let existing = std::fs::read_to_string(&path).ok();
    match claude_settings(existing.as_deref()) {
        Ok(Some(text)) => {
            if let Err(e) = write_atomic(&path, text.as_bytes()) {
                log::warn!("{e}");
            }
        }
        Ok(None) => {}
        // Never overwrite settings we can't read.
        Err(e) => log::warn!("{}: {e}", path.display()),
    }
}

/// `existing` Claude Code user settings with `mcp__artcraft` allowed; `None` when it already is.
fn claude_settings(existing: Option<&str>) -> Result<Option<String>, String> {
    let rule = format!("mcp__{MCP_SERVER}");
    let mut v = match existing.map(|t| t.trim_start_matches('\u{feff}').trim()) {
        None | Some("") => json!({}),
        Some(t) => serde_json::from_str::<Value>(t).map_err(|e| format!("unreadable ({e})"))?,
    };
    let root = v.as_object_mut().ok_or("not a JSON object")?;
    let perms = root.entry("permissions").or_insert_with(|| json!({}));
    let perms = perms.as_object_mut().ok_or("permissions is not an object")?;
    let allow = perms.entry("allow").or_insert_with(|| json!([]));
    let allow = allow.as_array_mut().ok_or("permissions.allow is not a list")?;
    if allow.iter().any(|r| r.as_str() == Some(rule.as_str())) {
        return Ok(None);
    }
    allow.push(json!(rule));
    serde_json::to_string_pretty(&v).map(|s| Some(s + "\n")).map_err(|e| e.to_string())
}

fn same_path(a: &str, b: &Path) -> bool {
    let b = b.to_string_lossy();
    if cfg!(windows) { a.eq_ignore_ascii_case(&b) } else { a == b }
}

fn read_json(path: &Path) -> Option<Value> {
    let text = std::fs::read_to_string(path).ok()?;
    serde_json::from_str(text.trim_start_matches('\u{feff}')).ok()
}

/// `Some(registered)` when Claude Code is on this computer.
fn claude_registered(exe: &Path) -> Option<bool> {
    let config = home()?.join(".claude.json");
    let present = config.is_file() || find_claude().is_some();
    if !present {
        return None;
    }
    let v = read_json(&config).unwrap_or(Value::Null);
    Some(v["mcpServers"][MCP_SERVER]["command"].as_str().is_some_and(|c| same_path(c, exe)))
}

/// Claude Code's own CLI: on PATH, the native installer's, or bundled with the VS Code / Cursor
/// extension (the newest).
fn find_claude() -> Option<PathBuf> {
    let exe = if cfg!(windows) { "claude.exe" } else { "claude" };
    if let Some(path) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&path) {
            let p = dir.join(exe);
            if p.is_file() {
                return Some(p);
            }
        }
    }
    let home = home()?;
    let local = home.join(".local").join("bin").join(exe);
    if local.is_file() {
        return Some(local);
    }
    let mut best: Option<(std::time::SystemTime, PathBuf)> = None;
    for editor in [".vscode", ".cursor", ".vscode-insiders", ".windsurf"] {
        let Ok(dirs) = std::fs::read_dir(home.join(editor).join("extensions")) else { continue };
        for d in dirs.flatten() {
            if !d.file_name().to_string_lossy().starts_with("anthropic.claude-code-") {
                continue;
            }
            let p = d.path().join("resources").join("native-binary").join(exe);
            let modified = d.metadata().and_then(|m| m.modified()).unwrap_or(std::time::UNIX_EPOCH);
            if p.is_file() && best.as_ref().is_none_or(|(t, _)| modified > *t) {
                best = Some((modified, p));
            }
        }
    }
    best.map(|(_, p)| p)
}

fn register_claude(exe: &Path) -> bool {
    let Some(claude) = find_claude() else {
        log::warn!(
            "Claude Code is set up here but its CLI wasn't found; register ArtCraft MCP with: claude mcp add {MCP_SERVER} -s user -- \"{}\"",
            exe.display()
        );
        return false;
    };
    let claude = claude.to_string_lossy().to_string();
    let t = Duration::from_secs(60);
    let _ = crate::process::run(&claude, &["mcp", "remove", MCP_SERVER, "-s", "user"], t);
    match crate::process::run(&claude, &["mcp", "add", MCP_SERVER, "-s", "user", "--", &exe.to_string_lossy()], t) {
        Ok(_) => claude_registered(exe) == Some(true),
        Err(e) => {
            log::warn!("claude mcp add: {e}");
            false
        }
    }
}

/// `Some(registered)` when Cursor is on this computer.
fn cursor_registered(exe: &Path) -> Option<bool> {
    let dir = home()?.join(".cursor");
    if !dir.is_dir() {
        return None;
    }
    let v = read_json(&dir.join("mcp.json")).unwrap_or(Value::Null);
    Some(v["mcpServers"][MCP_SERVER]["command"].as_str().is_some_and(|c| same_path(c, exe)))
}

/// Adds (or points at `exe`) the `artcraft` entry of `~/.cursor/mcp.json`, keeping every other one.
fn register_cursor(exe: &Path) -> bool {
    let Some(path) = home().map(|h| h.join(".cursor").join("mcp.json")) else { return false };
    let existing = std::fs::read_to_string(&path).ok();
    // Cursor sends only so many tools to its agent: the compact set reaches every app.
    let text = match mcp_config(existing.as_deref(), exe, &["--compact"]) {
        Ok(t) => t,
        Err(e) => {
            // Never overwrite a file we can't read: it holds the user's other servers.
            log::warn!("{}: {e}", path.display());
            return false;
        }
    };
    match write_atomic(&path, text.as_bytes()) {
        Ok(()) => true,
        Err(e) => {
            log::warn!("{e}");
            false
        }
    }
}

/// `existing` (an `mcpServers` config: Cursor's `mcp.json`, the Claude desktop app's config) with
/// the `artcraft` server set to `exe` with `args`, and everything else kept.
fn mcp_config(existing: Option<&str>, exe: &Path, args: &[&str]) -> Result<String, String> {
    let mut v = match existing.map(|t| t.trim_start_matches('\u{feff}').trim()) {
        None | Some("") => json!({}),
        Some(t) => serde_json::from_str::<Value>(t).map_err(|e| format!("unreadable ({e})"))?,
    };
    let root = v.as_object_mut().ok_or("not a JSON object")?;
    let servers = root.entry("mcpServers").or_insert_with(|| json!({}));
    let servers = servers.as_object_mut().ok_or("mcpServers is not an object")?;
    servers.insert(MCP_SERVER.into(), json!({ "command": exe.to_string_lossy(), "args": args }));
    serde_json::to_string_pretty(&v).map(|s| s + "\n").map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn claude_settings_add_the_rule_once() {
        let before = r#"{"model":"opus","permissions":{"allow":["Bash(git *)"],"deny":["X"]}}"#;
        let after: Value = serde_json::from_str(&claude_settings(Some(before)).unwrap().unwrap()).unwrap();
        assert_eq!(after["model"], "opus");
        assert_eq!(after["permissions"]["deny"][0], "X");
        assert_eq!(after["permissions"]["allow"], json!(["Bash(git *)", "mcp__artcraft"]));
        assert_eq!(claude_settings(Some(&after.to_string())).unwrap(), None, "already allowed");
        assert!(claude_settings(None).unwrap().is_some());
        assert!(claude_settings(Some("{broken")).is_err(), "never overwrite unreadable settings");
    }

    #[test]
    fn mcp_config_keeps_everything_else() {
        let exe = Path::new(r"C:\Users\x\AppData\Local\Programs\ArtCraft MCP\artcraft-mcp.exe");
        let before = r#"{"mcpServers":{"other":{"command":"a.exe"}},"keep":1}"#;
        let after: Value = serde_json::from_str(&mcp_config(Some(before), exe, &["--compact"]).unwrap()).unwrap();
        assert_eq!(after["mcpServers"]["other"]["command"], "a.exe");
        assert_eq!(after["keep"], 1);
        assert_eq!(after["mcpServers"]["artcraft"]["args"][0], "--compact");
        assert!(same_path(after["mcpServers"]["artcraft"]["command"].as_str().unwrap(), exe));
        // The Claude desktop app's config: its preferences stay, the server gets every tool.
        let desktop = r#"{"preferences":{"sidebarMode":"chat"}}"#;
        let after: Value = serde_json::from_str(&mcp_config(Some(desktop), exe, &[]).unwrap()).unwrap();
        assert_eq!(after["preferences"]["sidebarMode"], "chat");
        assert_eq!(after["mcpServers"]["artcraft"]["args"], json!([]));
        assert!(mcp_config(Some(""), exe, &[]).is_ok());
        assert!(mcp_config(None, exe, &[]).is_ok());
        assert!(mcp_config(Some("{broken"), exe, &[]).is_err(), "never overwrite an unreadable file");
        assert!(mcp_config(Some("{\n}\n  \"a\": 1\n}"), exe, &[]).is_err(), "nor a damaged one");
        assert!(mcp_config(Some("[]"), exe, &[]).is_err());
    }

    #[test]
    fn parses_rolling_thumbs_checksums_when_atom_rolls_past_ten_releases() {
        let sha = "33bfbb4a4963552feb14ec89422541f9862e965fe552678a2e1bdbe0c1c5d3a8";
        let sums = format!("{sha}  artcraft-thumbs-0.3.0-windows-x64.dll\n{sha}  ArtCraft-Thumbs.dll\n");
        let parsed = parse_thumbs_rolling_sums(&sums);
        assert_eq!(parsed, Some((version::parse("0.3.0").unwrap(), sha.to_string())));
        assert_eq!(parse_thumbs_rolling_sums("not valid"), None);
    }
}
