//! Cross-platform silent auto-updater and in-app "What's New" release notes.
//!
//! - Uses the existing shared `reqwest` client (0 extra crates, 0 KB idle RAM).
//! - Windows: downloads `lyra-setup-x86_64.exe` (or portable zip) and installs 100% silently
//!   with `/VERYSILENT /SUPPRESSMSGBOXES /NORESTART /CLOSEAPPLICATIONS /RESTARTAPPLICATIONS /SP-`
//!   so no setup wizard ever appears.
//! - Linux: atomic self-replace for AppImage and `~/.local/bin` installs; detects system packages
//!   (AUR `lyra-bin`, `.deb`, `.rpm` under `/usr/bin`) and provides the exact package-manager command.
//! - macOS: downloads `.dmg` to Downloads and opens it.

use std::path::Path;

use serde::{Deserialize, Serialize};
use tokio::io::AsyncWriteExt;

pub const CURRENT_VERSION: &str = env!("CARGO_PKG_VERSION");
pub const REPO_SLUG: &str = "ryhndastra/lyra";
pub const LATEST_MANIFEST_URL: &str =
    "https://github.com/ryhndastra/lyra/releases/latest/download/latest.json";
pub const GITHUB_RELEASES_API_URL: &str =
    "https://api.github.com/repos/ryhndastra/lyra/releases?per_page=8";
pub const RELEASES_PAGE_URL: &str = "https://github.com/ryhndastra/lyra/releases";
#[cfg(target_os = "linux")]
const AUR_RPC_INFO_URL: &str = "https://aur.archlinux.org/rpc/v5/info";

/// Curated built-in highlights for the current build so "What's New" always renders
/// cleanly even offline or immediately after an update.
pub const BUNDLED_WHATS_NEW: &[&str] = &[
    "Dedicated Artist Page (Desktop): click any artist card, Track menu > Go to artist, or the player bar artist name to open a full editorial artist page with circular portrait hero, Play / Shuffle / Radio / Subscribe actions, Latest Release spotlight, expandable numbered Top Songs (+ See all), Albums, Singles & EPs, Videos, Featured On, circular Fans Might Also Like portraits, and inline expandable About bio (windowed LRU thumbnails, 0 KB RAM offscreen).",
    "Artist Page Top Songs Layout & Metadata Fix: Top Songs now stretches full width with a dedicated Album column on wide rows (parsed from InnerTube flexColumns[1..]) and hides placeholder \"--:--\" durations when omitted.",
    "Much Richer YouTube Music Search Results: fixed flat itemSectionRenderer parsing that previously dropped ~29 results on \"All\" searches, prioritized official studio songs over UGC/lyric videos, filtered out podcast episodes, fixed Artist Top Result hero detection and sub-track artist inheritance, and raised display caps (Top Songs 5, More Songs 16, Carousel 18) while keeping the 32-entry LRU thumbnail budget intact.",
];

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UpdateManifest {
    pub version: String,
    pub tag: String,
    pub release_url: String,
    #[serde(default)]
    pub notes: String,
    pub platforms: ManifestPlatforms,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ManifestPlatforms {
    #[serde(rename = "windows-x86_64")]
    pub windows_x86_64: Option<WindowsPlatformAsset>,
    #[serde(rename = "linux-x86_64")]
    pub linux_x86_64: Option<LinuxPlatformAsset>,
    #[serde(rename = "macos-arm64")]
    pub macos_arm64: Option<MacosPlatformAsset>,
    #[serde(rename = "macos-x86_64")]
    pub macos_x86_64: Option<MacosPlatformAsset>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WindowsPlatformAsset {
    pub installer_url: String,
    #[serde(default)]
    pub silent_args: Vec<String>,
    #[serde(default)]
    pub portable_url: String,
    #[serde(default)]
    pub installer_sha256: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LinuxPlatformAsset {
    #[serde(default)]
    pub appimage_url: String,
    #[serde(default)]
    pub deb_url: String,
    #[serde(default)]
    pub tarball_url: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MacosPlatformAsset {
    #[serde(default)]
    pub dmg_url: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UpdateDeliveryMode {
    /// Windows installer/portable zip, Linux AppImage, or user-local binary swap.
    SilentInPlace,
    /// Linux system package manager where the target version is verified ready in the repo.
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    SystemPackageReady { command: String },
    /// Linux system package install where the release must be fetched from GitHub
    /// (for example a dev pre-release while AUR `lyra-bin` tracks stable, an AUR sync delay,
    /// or a manually installed `.deb`/`.rpm` package).
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    SystemPackageManualDownload { notice: String },
    /// macOS `.dmg` download and open flow.
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    MacosDmg,
}

#[derive(Debug, Clone)]
pub struct UpdateInfo {
    pub version: String,
    pub release_url: String,
    pub notes_lines: Vec<String>,
    pub manifest: UpdateManifest,
    pub delivery: UpdateDeliveryMode,
}

impl UpdateInfo {
    pub fn action_label(&self) -> &'static str {
        match &self.delivery {
            UpdateDeliveryMode::SilentInPlace => "Update now",
            UpdateDeliveryMode::SystemPackageReady { command } => {
                if command.starts_with("paru ") {
                    "Copy paru command"
                } else if command.starts_with("yay ") {
                    "Copy yay command"
                } else {
                    "Copy update command"
                }
            }
            UpdateDeliveryMode::SystemPackageManualDownload { .. } => "Open GitHub Release",
            UpdateDeliveryMode::MacosDmg => "Download DMG",
        }
    }

    pub fn method_label(&self) -> String {
        match &self.delivery {
            UpdateDeliveryMode::SilentInPlace => "Silent in-place update".to_string(),
            UpdateDeliveryMode::SystemPackageReady { command } => {
                format!("Package manager ({command})")
            }
            UpdateDeliveryMode::SystemPackageManualDownload { .. } => {
                "Manual download from GitHub Releases".to_string()
            }
            UpdateDeliveryMode::MacosDmg => "macOS DMG installer".to_string(),
        }
    }
}

#[derive(Debug, Clone)]
pub enum UpdateCheckResult {
    UpToDate { current: String },
    Available(Box<UpdateInfo>),
}

#[derive(Debug, Clone)]
pub enum InstallOutcome {
    /// Installer or replacement binary is ready; Lyra should save session, drop its
    /// single-instance lock, quit, and (when `relaunch_exe` is `Some`) spawn the new binary.
    Restarting {
        message: String,
        relaunch_exe: Option<std::path::PathBuf>,
    },
    /// Installed via a read-only system package manager (AUR/pacman).
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    SystemPackage { command: String, notice: String },
    /// Downloaded or opened an external release URL for manual completion.
    OpenedExternal(String),
}

pub fn default_update_channel() -> &'static str {
    if CURRENT_VERSION.contains('-') {
        "dev"
    } else {
        "stable"
    }
}

pub fn normalize_update_channel(raw: &str) -> String {
    match raw.trim() {
        "stable" | "dev" => raw.trim().to_string(),
        _ => default_update_channel().to_string(),
    }
}

/// Cleans raw GitHub Release markdown into compact, user-friendly bullet lines.
pub fn parse_release_notes(raw: &str) -> Vec<String> {
    let mut out = Vec::new();
    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty()
            || trimmed.starts_with("<!--")
            || trimmed.starts_with("**Full Changelog**")
            || trimmed.starts_with("Full Changelog:")
            || trimmed.starts_with('|')
            || trimmed.starts_with("```")
        {
            continue;
        }
        if trimmed.starts_with('#') {
            continue;
        }
        let cleaned = trimmed
            .trim_start_matches("- ")
            .trim_start_matches("* ")
            .trim_start_matches("• ")
            .trim();
        if cleaned.is_empty() || cleaned.eq_ignore_ascii_case("what's changed") {
            continue;
        }
        // Strip trailing markdown PR links like " by @user in https://..."
        let concise = cleaned
            .split(" in https://github.com/")
            .next()
            .unwrap_or(cleaned)
            .replace("**", "")
            .replace('`', "");
        let concise = concise.trim();
        if !concise.is_empty() {
            out.push(concise.to_string());
        }
        if out.len() >= 10 {
            break;
        }
    }
    if out.is_empty() {
        BUNDLED_WHATS_NEW.iter().map(|s| (*s).to_string()).collect()
    } else {
        out
    }
}

pub fn bundled_whats_new_lines() -> Vec<String> {
    BUNDLED_WHATS_NEW.iter().map(|s| (*s).to_string()).collect()
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ParsedVersion {
    major: u64,
    minor: u64,
    patch: u64,
    pre: Option<String>,
}

fn parse_version(raw: &str) -> Option<ParsedVersion> {
    let clean = raw.trim().trim_start_matches('v').trim_start_matches('V');
    if clean.is_empty() {
        return None;
    }
    let (core, pre) = match clean.split_once('-') {
        Some((c, p)) => (c, Some(p.to_string())),
        None => (clean, None),
    };
    let mut parts = core.split('.');
    let major = parts.next()?.parse::<u64>().ok()?;
    let minor = parts.next().and_then(|p| p.parse::<u64>().ok()).unwrap_or(0);
    let patch = parts.next().and_then(|p| p.parse::<u64>().ok()).unwrap_or(0);
    Some(ParsedVersion {
        major,
        minor,
        patch,
        pre,
    })
}

fn cmp_prerelease(a: &str, b: &str) -> std::cmp::Ordering {
    let mut ia = a.split(['.', '-', '_']);
    let mut ib = b.split(['.', '-', '_']);
    loop {
        match (ia.next(), ib.next()) {
            (Some(sa), Some(sb)) => {
                let ord = match (sa.parse::<u64>(), sb.parse::<u64>()) {
                    (Ok(na), Ok(nb)) => na.cmp(&nb),
                    _ => sa.cmp(sb),
                };
                if ord != std::cmp::Ordering::Equal {
                    return ord;
                }
            }
            (Some(_), None) => return std::cmp::Ordering::Greater,
            (None, Some(_)) => return std::cmp::Ordering::Less,
            (None, None) => return std::cmp::Ordering::Equal,
        }
    }
}

/// Returns `true` when `candidate` is strictly newer than `current`.
/// Stable releases always rank higher than prereleases of the same `major.minor.patch`.
pub fn is_newer_version(current: &str, candidate: &str) -> bool {
    let (Some(cur), Some(cand)) = (parse_version(current), parse_version(candidate)) else {
        let c1 = current.trim().trim_start_matches('v');
        let c2 = candidate.trim().trim_start_matches('v');
        return !c2.is_empty() && c1 != c2;
    };
    let core_ord = (cand.major, cand.minor, cand.patch).cmp(&(cur.major, cur.minor, cur.patch));
    if core_ord != std::cmp::Ordering::Equal {
        return core_ord == std::cmp::Ordering::Greater;
    }
    match (cur.pre.as_deref(), cand.pre.as_deref()) {
        (None, None) => false,
        (Some(_), None) => true,  // Stable beats prerelease of same version
        (None, Some(_)) => false, // Prerelease does not downgrade stable
        (Some(a), Some(b)) => cmp_prerelease(b, a) == std::cmp::Ordering::Greater,
    }
}

#[derive(Debug, Deserialize)]
struct GhRelease {
    tag_name: String,
    #[serde(default)]
    prerelease: bool,
    #[serde(default)]
    draft: bool,
    #[serde(default)]
    html_url: String,
    #[serde(default)]
    body: String,
    #[serde(default)]
    assets: Vec<GhAsset>,
}

#[derive(Debug, Deserialize)]
struct GhAsset {
    name: String,
    browser_download_url: String,
}

/// Checks GitHub Releases for a newer version of Lyra using the shared HTTP client.
/// - `"stable"` channel fetches `releases/latest/download/latest.json` directly (zero API rate limit).
/// - `"dev"` channel inspects recent GitHub releases (including prereleases) and downloads its `latest.json`.
pub async fn check_for_update(
    http: &reqwest::Client,
    channel: &str,
) -> Result<UpdateCheckResult, String> {
    let include_prereleases = channel.eq_ignore_ascii_case("dev");

    if !include_prereleases {
        // Fast, rate-limit-free stable manifest check.
        let resp = http
            .get(LATEST_MANIFEST_URL)
            .header(reqwest::header::USER_AGENT, format!("Lyra/{CURRENT_VERSION}"))
            .timeout(std::time::Duration::from_secs(12))
            .send()
            .await;

        if let Ok(r) = resp
            && r.status().is_success()
            && let Ok(manifest) = r.json::<UpdateManifest>().await
        {
            let latest_ver = manifest.version.clone();
            if is_newer_version(CURRENT_VERSION, &latest_ver) {
                let notes_lines = if manifest.notes.trim().is_empty() {
                    fetch_release_body_by_tag(http, &manifest.tag)
                        .await
                        .map(|b| parse_release_notes(&b))
                        .unwrap_or_else(bundled_whats_new_lines)
                } else {
                    parse_release_notes(&manifest.notes)
                };
                let delivery = resolve_delivery_mode(http, &latest_ver).await;
                return Ok(UpdateCheckResult::Available(Box::new(UpdateInfo {
                    version: latest_ver,
                    release_url: manifest.release_url.clone(),
                    notes_lines,
                    manifest,
                    delivery,
                })));
            }
            return Ok(UpdateCheckResult::UpToDate {
                current: CURRENT_VERSION.to_string(),
            });
        }
    }

    // Dev channel (or fallback if no stable release exists yet): query GitHub Releases API.
    let resp = http
        .get(GITHUB_RELEASES_API_URL)
        .header(reqwest::header::USER_AGENT, format!("Lyra/{CURRENT_VERSION}"))
        .header(reqwest::header::ACCEPT, "application/vnd.github+json")
        .timeout(std::time::Duration::from_secs(12))
        .send()
        .await
        .map_err(|e| format!("Could not reach GitHub Releases: {e}"))?;

    if !resp.status().is_success() {
        return Err(format!("GitHub Releases returned HTTP {}", resp.status()));
    }

    let releases: Vec<GhRelease> = resp
        .json()
        .await
        .map_err(|e| format!("Could not parse GitHub Releases: {e}"))?;

    let chosen = releases
        .into_iter()
        .find(|r| !r.draft && (include_prereleases || !r.prerelease))
        .ok_or_else(|| "No published releases found yet.".to_string())?;

    let latest_ver = chosen
        .tag_name
        .trim_start_matches('v')
        .trim_start_matches('V')
        .to_string();

    if !is_newer_version(CURRENT_VERSION, &latest_ver) {
        return Ok(UpdateCheckResult::UpToDate {
            current: CURRENT_VERSION.to_string(),
        });
    }

    let manifest = if let Some(asset) = chosen.assets.iter().find(|a| a.name == "latest.json") {
        let fetched = http
            .get(&asset.browser_download_url)
            .header(reqwest::header::USER_AGENT, format!("Lyra/{CURRENT_VERSION}"))
            .timeout(std::time::Duration::from_secs(12))
            .send()
            .await
            .ok()
            .filter(|r| r.status().is_success());
        match fetched {
            Some(r) => r
                .json::<UpdateManifest>()
                .await
                .unwrap_or_else(|_| synthesize_manifest(&chosen, &latest_ver)),
            None => synthesize_manifest(&chosen, &latest_ver),
        }
    } else {
        synthesize_manifest(&chosen, &latest_ver)
    };

    let notes_source = if !chosen.body.trim().is_empty() {
        chosen.body.as_str()
    } else {
        manifest.notes.as_str()
    };
    let notes_lines = parse_release_notes(notes_source);
    let delivery = resolve_delivery_mode(http, &latest_ver).await;

    Ok(UpdateCheckResult::Available(Box::new(UpdateInfo {
        version: latest_ver,
        release_url: if chosen.html_url.is_empty() {
            manifest.release_url.clone()
        } else {
            chosen.html_url
        },
        notes_lines,
        manifest,
        delivery,
    })))
}

async fn fetch_release_body_by_tag(http: &reqwest::Client, tag: &str) -> Option<String> {
    let url = format!("https://api.github.com/repos/{REPO_SLUG}/releases/tags/{tag}");
    let resp = http
        .get(url)
        .header(reqwest::header::USER_AGENT, format!("Lyra/{CURRENT_VERSION}"))
        .header(reqwest::header::ACCEPT, "application/vnd.github+json")
        .timeout(std::time::Duration::from_secs(8))
        .send()
        .await
        .ok()?;
    if !resp.status().is_success() {
        return None;
    }
    let rel: GhRelease = resp.json().await.ok()?;
    (!rel.body.trim().is_empty()).then_some(rel.body)
}

fn synthesize_manifest(rel: &GhRelease, ver: &str) -> UpdateManifest {
    let find_asset = |suffix: &str| -> String {
        rel.assets
            .iter()
            .find(|a| a.name.ends_with(suffix))
            .map(|a| a.browser_download_url.clone())
            .unwrap_or_default()
    };
    let win_installer = find_asset("lyra-setup-x86_64.exe");
    let win_portable = find_asset("-windows-x86_64.zip");
    let linux_appimage = find_asset(".AppImage");
    let linux_deb = find_asset(".deb");
    let linux_tarball = find_asset("-linux-x86_64.tar.gz");
    let mac_arm = find_asset("-macos-arm64.dmg");
    let mac_x64 = find_asset("-macos-x86_64.dmg");

    UpdateManifest {
        version: ver.to_string(),
        tag: rel.tag_name.clone(),
        release_url: if rel.html_url.is_empty() {
            format!("{RELEASES_PAGE_URL}/tag/{}", rel.tag_name)
        } else {
            rel.html_url.clone()
        },
        notes: rel.body.clone(),
        platforms: ManifestPlatforms {
            windows_x86_64: (!win_installer.is_empty() || !win_portable.is_empty()).then(|| {
                WindowsPlatformAsset {
                    installer_url: win_installer,
                    silent_args: vec![
                        "/VERYSILENT".to_string(),
                        "/SUPPRESSMSGBOXES".to_string(),
                        "/NORESTART".to_string(),
                        "/CLOSEAPPLICATIONS".to_string(),
                        "/RESTARTAPPLICATIONS".to_string(),
                        "/SP-".to_string(),
                    ],
                    portable_url: win_portable,
                    installer_sha256: String::new(),
                }
            }),
            linux_x86_64: (!linux_appimage.is_empty()
                || !linux_tarball.is_empty()
                || !linux_deb.is_empty())
            .then_some(LinuxPlatformAsset {
                appimage_url: linux_appimage,
                deb_url: linux_deb,
                tarball_url: linux_tarball,
            }),
            macos_arm64: (!mac_arm.is_empty()).then_some(MacosPlatformAsset { dmg_url: mac_arm }),
            macos_x86_64: (!mac_x64.is_empty()).then_some(MacosPlatformAsset { dmg_url: mac_x64 }),
        },
    }
}

/// Streams a release artifact directly to disk (never buffers the full binary in RAM)
/// and reports normalized `0.0..1.0` progress.
async fn download_to_file<F>(
    http: &reqwest::Client,
    url: &str,
    dest: &Path,
    mut on_progress: F,
) -> Result<(), String>
where
    F: FnMut(f32),
{
    let mut resp = http
        .get(url)
        .header(reqwest::header::USER_AGENT, format!("Lyra/{CURRENT_VERSION}"))
        .timeout(std::time::Duration::from_secs(180))
        .send()
        .await
        .map_err(|e| format!("Download failed: {e}"))?;

    if !resp.status().is_success() {
        return Err(format!("Download returned HTTP {}", resp.status()));
    }
    let total = resp.content_length().unwrap_or(0);
    if let Some(parent) = dest.parent() {
        tokio::fs::create_dir_all(parent)
            .await
            .map_err(|e| format!("Could not prepare update folder: {e}"))?;
    }
    let mut file = tokio::fs::File::create(dest)
        .await
        .map_err(|e| format!("Could not create update file: {e}"))?;

    let mut written: u64 = 0;
    let mut last_pct: i32 = -1;
    while let Some(chunk) = resp
        .chunk()
        .await
        .map_err(|e| format!("Download interrupted: {e}"))?
    {
        file.write_all(&chunk)
            .await
            .map_err(|e| format!("Write failed: {e}"))?;
        written += chunk.len() as u64;
        if total > 0 {
            let ratio = (written as f32 / total as f32).clamp(0.0, 1.0);
            let pct = (ratio * 100.0) as i32;
            if pct != last_pct {
                last_pct = pct;
                on_progress(ratio);
            }
        }
    }
    file.flush()
        .await
        .map_err(|e| format!("Flush failed: {e}"))?;
    if written < 64 * 1024 {
        let _ = tokio::fs::remove_file(dest).await;
        return Err("Downloaded update file was unexpectedly small.".to_string());
    }
    on_progress(1.0);
    Ok(())
}

/// Downloads and applies the update silently for the current OS.
pub async fn install_update<F>(
    http: &reqwest::Client,
    info: &UpdateInfo,
    on_progress: F,
) -> Result<InstallOutcome, String>
where
    F: FnMut(f32) + Send,
{
    #[cfg(target_os = "windows")]
    {
        install_windows_silent(http, info, on_progress).await
    }
    #[cfg(target_os = "linux")]
    {
        install_linux(http, info, on_progress).await
    }
    #[cfg(target_os = "macos")]
    {
        install_macos(http, info, on_progress).await
    }
}

#[cfg(target_os = "windows")]
async fn install_windows_silent<F>(
    http: &reqwest::Client,
    info: &UpdateInfo,
    on_progress: F,
) -> Result<InstallOutcome, String>
where
    F: FnMut(f32) + Send,
{
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    const DETACHED_PROCESS: u32 = 0x0000_0008;

    let win = info
        .manifest
        .platforms
        .windows_x86_64
        .as_ref()
        .ok_or_else(|| "No Windows package found in this release.".to_string())?;

    let exe_path =
        std::env::current_exe().map_err(|e| format!("Could not resolve executable path: {e}"))?;
    let exe_dir = exe_path
        .parent()
        .ok_or_else(|| "Invalid executable directory".to_string())?;
    let is_inno_install = exe_dir.join("unins000.exe").is_file();

    // Prefer 100% silent Inno Setup installer when installed via Setup (or if no portable zip).
    if (is_inno_install || win.portable_url.is_empty()) && !win.installer_url.is_empty() {
        let safe_ver: String = info
            .version
            .chars()
            .filter(|c| c.is_ascii_alphanumeric() || *c == '.' || *c == '-')
            .collect();
        let installer_path = std::env::temp_dir().join(format!("lyra-setup-{safe_ver}.exe"));
        download_to_file(http, &win.installer_url, &installer_path, on_progress).await?;

        let args: Vec<String> = if win.silent_args.is_empty() {
            vec![
                "/VERYSILENT".to_string(),
                "/SUPPRESSMSGBOXES".to_string(),
                "/NORESTART".to_string(),
                "/CLOSEAPPLICATIONS".to_string(),
                "/RESTARTAPPLICATIONS".to_string(),
                "/SP-".to_string(),
            ]
        } else {
            win.silent_args.clone()
        };

        std::process::Command::new(&installer_path)
            .args(&args)
            .creation_flags(CREATE_NO_WINDOW | DETACHED_PROCESS)
            .spawn()
            .map_err(|e| format!("Could not launch silent updater: {e}"))?;

        return Ok(InstallOutcome::Restarting {
            message: format!(
                "Installing Lyra {} silently in the background...",
                info.version
            ),
            relaunch_exe: None,
        });
    }

    // Portable zip silent in-place self-swap (waits for current PID exit, replaces exe, relaunches).
    if !win.portable_url.is_empty() {
        let safe_ver: String = info
            .version
            .chars()
            .filter(|c| c.is_ascii_alphanumeric() || *c == '.' || *c == '-')
            .collect();
        let zip_path = std::env::temp_dir().join(format!("lyra-portable-{safe_ver}.zip"));
        let extract_dir = std::env::temp_dir().join(format!("lyra-extract-{safe_ver}"));
        download_to_file(http, &win.portable_url, &zip_path, on_progress).await?;

        let pid = std::process::id();
        let script = format!(
            "Wait-Process -Id {pid} -ErrorAction SilentlyContinue; \
             Start-Sleep -Milliseconds 300; \
             if (Test-Path '{ext}') {{ Remove-Item -Recurse -Force '{ext}' }}; \
             Expand-Archive -Force -Path '{zip}' -DestinationPath '{ext}'; \
             Copy-Item -Force -Path '{ext}\\*.exe' -Destination '{dst}\\'; \
             Remove-Item -Recurse -Force '{ext}','{zip}' -ErrorAction SilentlyContinue; \
             Start-Process -FilePath '{exe}'",
            pid = pid,
            ext = extract_dir.display().to_string().replace('\'', "''"),
            zip = zip_path.display().to_string().replace('\'', "''"),
            dst = exe_dir.display().to_string().replace('\'', "''"),
            exe = exe_path.display().to_string().replace('\'', "''"),
        );

        std::process::Command::new("powershell")
            .args(["-NoProfile", "-WindowStyle", "Hidden", "-Command", &script])
            .creation_flags(CREATE_NO_WINDOW | DETACHED_PROCESS)
            .spawn()
            .map_err(|e| format!("Could not launch silent portable updater: {e}"))?;

        return Ok(InstallOutcome::Restarting {
            message: format!("Updating portable Lyra {} silently...", info.version),
            relaunch_exe: None,
        });
    }

    Err("No compatible Windows update asset found.".to_string())
}

/// Returns a short platform-aware hint shown under the Update channel toggle in Settings.
pub fn update_channel_hint() -> &'static str {
    #[cfg(target_os = "linux")]
    {
        match detect_linux_install_kind() {
            LinuxInstallKind::ArchAur { .. } => {
                "AUR lyra-bin tracks Stable releases. Dev pre-releases are downloaded from GitHub."
            }
            LinuxInstallKind::DebianPackage | LinuxInstallKind::RpmPackage => {
                "System package installs update from GitHub Releases; AppImage updates in-place."
            }
            _ => "Stable tracks official releases; Dev includes pre-release test builds.",
        }
    }
    #[cfg(not(target_os = "linux"))]
    {
        "Stable tracks official releases; Dev includes pre-release test builds."
    }
}

/// Returns a platform-aware default status description in Settings > About.
pub fn default_update_summary() -> &'static str {
    #[cfg(target_os = "windows")]
    {
        "Windows updates install silently in the background with no setup wizard."
    }
    #[cfg(target_os = "linux")]
    {
        match detect_linux_install_kind() {
            LinuxInstallKind::ArchAur { helper, .. } => match helper {
                "paru" => "Installed via Arch AUR (lyra-bin). Upgrade stable releases with paru -Syu lyra-bin.",
                _ => "Installed via Arch AUR (lyra-bin). Upgrade stable releases with yay -Syu lyra-bin.",
            },
            LinuxInstallKind::AppImage(_) | LinuxInstallKind::UserLocal(_) => {
                "Updates replace this binary in-place and restart Lyra automatically."
            }
            _ => "Installed as a Linux system package. Download new packages from GitHub Releases.",
        }
    }
    #[cfg(target_os = "macos")]
    {
        "Updates download the latest macOS DMG installer from GitHub Releases."
    }
}

/// Returns `true` when Lyra is running from a read-only Linux system package (`/usr/bin/lyra`)
/// whose on-disk binary may be upgraded externally by `paru`/`pacman`/`dpkg`/`rpm`.
#[cfg(target_os = "linux")]
pub fn is_system_package_install() -> bool {
    matches!(
        detect_linux_install_kind(),
        LinuxInstallKind::ArchAur { .. }
            | LinuxInstallKind::DebianPackage
            | LinuxInstallKind::RpmPackage
            | LinuxInstallKind::ReadOnlySystem
    )
}

#[cfg(target_os = "linux")]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExecutableFingerprint {
    pub path: std::path::PathBuf,
    dev: u64,
    ino: u64,
    len: u64,
    modified: Option<std::time::SystemTime>,
}

#[cfg(target_os = "linux")]
impl ExecutableFingerprint {
    pub fn capture_current() -> Option<Self> {
        let raw = std::env::current_exe().ok()?;
        let cleaned = strip_deleted_suffix(&raw);
        Self::capture_path(&cleaned)
    }

    pub fn capture_path(path: &Path) -> Option<Self> {
        use std::os::unix::fs::MetadataExt;
        let meta = std::fs::metadata(path).ok()?;
        Some(Self {
            path: path.to_path_buf(),
            dev: meta.dev(),
            ino: meta.ino(),
            len: meta.len(),
            modified: meta.modified().ok(),
        })
    }

    /// Detects whether an external package manager (`paru`/`pacman`/`dpkg`/`rpm`) replaced the
    /// running executable on disk while Lyra stayed open.
    pub fn is_replaced_on_disk(&self) -> bool {
        use std::os::unix::fs::MetadataExt;
        if let Ok(link) = std::fs::read_link("/proc/self/exe")
            && link.to_string_lossy().ends_with(" (deleted)")
            && self.path.is_file()
        {
            return true;
        }
        let Ok(meta) = std::fs::metadata(&self.path) else {
            return false;
        };
        meta.dev() != self.dev
            || meta.ino() != self.ino
            || meta.len() != self.len
            || meta.modified().ok() != self.modified
    }
}

#[cfg(target_os = "linux")]
fn strip_deleted_suffix(path: &Path) -> std::path::PathBuf {
    let s = path.to_string_lossy();
    if let Some(trimmed) = s.strip_suffix(" (deleted)") {
        std::path::PathBuf::from(trimmed)
    } else {
        path.to_path_buf()
    }
}

#[cfg(target_os = "linux")]
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LinuxInstallKind {
    AppImage(std::path::PathBuf),
    UserLocal(std::path::PathBuf),
    ArchAur {
        helper: &'static str,
        package_name: String,
    },
    DebianPackage,
    RpmPackage,
    ReadOnlySystem,
}

#[cfg(target_os = "linux")]
fn has_bin(bin: &str) -> bool {
    std::process::Command::new("which")
        .arg(bin)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

#[cfg(target_os = "linux")]
fn detect_arch_package_owner(exe_path: &Path) -> String {
    if let Ok(out) = std::process::Command::new("pacman")
        .args(["-Qqo", &exe_path.to_string_lossy()])
        .output()
        && out.status.success()
    {
        let pkg = String::from_utf8_lossy(&out.stdout).trim().to_string();
        if !pkg.is_empty() {
            return pkg;
        }
    }
    "lyra-bin".to_string()
}

#[cfg(target_os = "linux")]
pub fn detect_linux_install_kind() -> LinuxInstallKind {
    if let Ok(appimage_env) = std::env::var("APPIMAGE")
        && !appimage_env.trim().is_empty()
    {
        let target = std::path::PathBuf::from(appimage_env);
        if target.parent().is_some_and(is_dir_writable) {
            return LinuxInstallKind::AppImage(target);
        }
    }

    if let Ok(raw_exe) = std::env::current_exe() {
        let exe_path = strip_deleted_suffix(&raw_exe);
        let writable = exe_path.parent().is_some_and(is_dir_writable);
        if !exe_path.starts_with("/usr/") && writable {
            return LinuxInstallKind::UserLocal(exe_path);
        }
        if Path::new("/etc/arch-release").exists() {
            let helper = if has_bin("paru") { "paru" } else { "yay" };
            let package_name = detect_arch_package_owner(&exe_path);
            return LinuxInstallKind::ArchAur {
                helper,
                package_name,
            };
        }
        if std::process::Command::new("dpkg")
            .args(["-S", &exe_path.to_string_lossy()])
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .is_ok_and(|s| s.success())
            || has_bin("apt")
        {
            return LinuxInstallKind::DebianPackage;
        }
        if std::process::Command::new("rpm")
            .args(["-qf", &exe_path.to_string_lossy()])
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .is_ok_and(|s| s.success())
            || has_bin("dnf")
        {
            return LinuxInstallKind::RpmPackage;
        }
    }

    LinuxInstallKind::ReadOnlySystem
}

/// Strips the trailing Arch `pkgrel` suffix (`-1`, `-2`, ...) from an AUR `Version` string.
pub fn normalize_aur_pkgver(raw: &str) -> String {
    let trimmed = raw.trim();
    if let Some((ver, rel)) = trimmed.rsplit_once('-')
        && !ver.is_empty()
        && !rel.is_empty()
        && rel.bytes().all(|b| b.is_ascii_digit())
    {
        return ver.to_string();
    }
    trimmed.to_string()
}

/// Returns `true` when the AUR package version `aur_raw_ver` (e.g. `"0.1.1-1"`) already
/// satisfies or exceeds `target_ver` (e.g. `"0.1.1"` or `"0.2.0-nyanko.20270101"`).
pub fn aur_has_version(aur_raw_ver: &str, target_ver: &str) -> bool {
    let aur_ver = normalize_aur_pkgver(aur_raw_ver);
    let target_clean = target_ver
        .trim()
        .trim_start_matches('v')
        .trim_start_matches('V');
    if aur_ver.is_empty() || target_clean.is_empty() {
        return false;
    }
    if aur_ver == target_clean {
        return true;
    }
    let aur_compact: String = aur_ver
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .collect();
    let target_compact: String = target_clean
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .collect();
    if aur_compact.eq_ignore_ascii_case(&target_compact) {
        return true;
    }
    !is_newer_version(&aur_ver, target_clean)
}

/// Decides how an Arch AUR install should apply `target_ver` given the live AUR RPC version
/// (if reachable). Never recommends `paru -Syu lyra-bin` when AUR does not carry `target_ver`.
pub fn resolve_arch_aur_delivery(
    helper: &str,
    package_name: &str,
    target_ver: &str,
    aur_live_ver: Option<&str>,
) -> UpdateDeliveryMode {
    let cmd = format!("{helper} -Syu {package_name}");
    let is_prerelease = target_ver.contains('-');

    if let Some(raw_aur) = aur_live_ver {
        let aur_clean = normalize_aur_pkgver(raw_aur);
        if aur_has_version(raw_aur, target_ver) {
            return UpdateDeliveryMode::SystemPackageReady { command: cmd };
        }
        let notice = if is_prerelease {
            format!(
                "Lyra {target_ver} is a dev pre-release and is not published to AUR {package_name} (currently {aur_clean}). Switch to Stable channel to follow AUR, or download the AppImage/tarball from GitHub Releases."
            )
        } else {
            format!(
                "Lyra {target_ver} is on GitHub Releases, while AUR {package_name} is still at {aur_clean}. Wait a few minutes for AUR to sync before running `{cmd}`, or download from GitHub Releases."
            )
        };
        return UpdateDeliveryMode::SystemPackageManualDownload { notice };
    }

    if is_prerelease {
        return UpdateDeliveryMode::SystemPackageManualDownload {
            notice: format!(
                "Lyra {target_ver} is a dev pre-release and AUR {package_name} tracks Stable releases only. Switch to Stable channel, or download the AppImage/tarball from GitHub Releases."
            ),
        };
    }

    UpdateDeliveryMode::SystemPackageReady { command: cmd }
}

#[cfg(target_os = "linux")]
#[derive(Debug, Deserialize)]
struct AurRpcResponse {
    #[serde(default)]
    results: Vec<AurRpcResult>,
}

#[cfg(target_os = "linux")]
#[derive(Debug, Deserialize)]
struct AurRpcResult {
    #[serde(rename = "Version", default)]
    version: String,
}

#[cfg(target_os = "linux")]
async fn fetch_aur_package_version(http: &reqwest::Client, pkg_name: &str) -> Option<String> {
    let url = format!("{AUR_RPC_INFO_URL}?arg[]={pkg_name}");
    let resp = http
        .get(url)
        .header(reqwest::header::USER_AGENT, format!("Lyra/{CURRENT_VERSION}"))
        .timeout(std::time::Duration::from_secs(6))
        .send()
        .await
        .ok()?;
    if !resp.status().is_success() {
        return None;
    }
    let body: AurRpcResponse = resp.json().await.ok()?;
    let ver = body.results.into_iter().next()?.version;
    (!ver.trim().is_empty()).then_some(ver)
}

async fn resolve_delivery_mode(http: &reqwest::Client, target_ver: &str) -> UpdateDeliveryMode {
    #[cfg(target_os = "windows")]
    {
        let _ = (http, target_ver);
        UpdateDeliveryMode::SilentInPlace
    }
    #[cfg(target_os = "macos")]
    {
        let _ = (http, target_ver);
        UpdateDeliveryMode::MacosDmg
    }
    #[cfg(target_os = "linux")]
    {
        match detect_linux_install_kind() {
            LinuxInstallKind::AppImage(_) | LinuxInstallKind::UserLocal(_) => {
                UpdateDeliveryMode::SilentInPlace
            }
            LinuxInstallKind::ArchAur {
                helper,
                package_name,
            } => {
                let aur_ver = fetch_aur_package_version(http, &package_name).await;
                resolve_arch_aur_delivery(helper, &package_name, target_ver, aur_ver.as_deref())
            }
            LinuxInstallKind::DebianPackage => UpdateDeliveryMode::SystemPackageManualDownload {
                notice: format!(
                    "Lyra {target_ver} is available on GitHub Releases. Download the new .deb package (or AppImage) to upgrade."
                ),
            },
            LinuxInstallKind::RpmPackage => UpdateDeliveryMode::SystemPackageManualDownload {
                notice: format!(
                    "Lyra {target_ver} is available on GitHub Releases. Download the new .rpm package (or AppImage) to upgrade."
                ),
            },
            LinuxInstallKind::ReadOnlySystem => UpdateDeliveryMode::SystemPackageManualDownload {
                notice: format!(
                    "Lyra {target_ver} is available on GitHub Releases. Update your system installation from {RELEASES_PAGE_URL}."
                ),
            },
        }
    }
}

#[cfg(target_os = "linux")]
fn is_dir_writable(dir: &Path) -> bool {
    let probe = dir.join(format!(".lyra-write-probe-{}", std::process::id()));
    if std::fs::write(&probe, b"").is_ok() {
        let _ = std::fs::remove_file(&probe);
        true
    } else {
        false
    }
}

#[cfg(target_os = "linux")]
async fn install_linux<F>(
    http: &reqwest::Client,
    info: &UpdateInfo,
    on_progress: F,
) -> Result<InstallOutcome, String>
where
    F: FnMut(f32) + Send,
{
    use std::os::unix::fs::PermissionsExt;

    match &info.delivery {
        UpdateDeliveryMode::SystemPackageReady { command } => {
            return Ok(InstallOutcome::SystemPackage {
                command: command.clone(),
                notice: format!(
                    "Command copied: {command}. Run it in your terminal, then Lyra will prompt to restart once upgraded."
                ),
            });
        }
        UpdateDeliveryMode::SystemPackageManualDownload { notice } => {
            let _ = std::process::Command::new("xdg-open")
                .arg(&info.release_url)
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .spawn();
            return Ok(InstallOutcome::OpenedExternal(notice.clone()));
        }
        _ => {}
    }

    let linux = info
        .manifest
        .platforms
        .linux_x86_64
        .as_ref()
        .ok_or_else(|| "No Linux package found in this release.".to_string())?;

    // 1) AppImage atomic self-replacement (caller relaunches AFTER dropping SingleInstanceGuard).
    if let Ok(appimage_env) = std::env::var("APPIMAGE")
        && !appimage_env.trim().is_empty()
        && !linux.appimage_url.is_empty()
    {
        let target = std::path::PathBuf::from(appimage_env);
        if target.parent().is_some_and(is_dir_writable) {
            let tmp = target.with_extension("AppImage.new");
            download_to_file(http, &linux.appimage_url, &tmp, on_progress).await?;
            std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o755))
                .map_err(|e| format!("chmod failed: {e}"))?;
            std::fs::rename(&tmp, &target).map_err(|e| format!("Replace AppImage failed: {e}"))?;
            return Ok(InstallOutcome::Restarting {
                message: format!("Updated AppImage to Lyra {}. Restarting...", info.version),
                relaunch_exe: Some(target),
            });
        }
    }

    let exe_path = strip_deleted_suffix(
        &std::env::current_exe().map_err(|e| format!("Could not resolve executable path: {e}"))?,
    );
    let exe_dir = exe_path
        .parent()
        .ok_or_else(|| "Invalid executable directory".to_string())?;

    // 2) System-managed package fallback (/usr/bin/lyra): never fight pacman/apt/rpm.
    if exe_path.starts_with("/usr/") || !is_dir_writable(exe_dir) {
        let delivery = resolve_delivery_mode(http, &info.version).await;
        return match delivery {
            UpdateDeliveryMode::SystemPackageReady { command } => {
                Ok(InstallOutcome::SystemPackage {
                    command: command.clone(),
                    notice: format!(
                        "Command copied: {command}. Run it in your terminal, then Lyra will prompt to restart once upgraded."
                    ),
                })
            }
            UpdateDeliveryMode::SystemPackageManualDownload { notice } => {
                let _ = std::process::Command::new("xdg-open")
                    .arg(&info.release_url)
                    .stdin(std::process::Stdio::null())
                    .stdout(std::process::Stdio::null())
                    .stderr(std::process::Stdio::null())
                    .spawn();
                Ok(InstallOutcome::OpenedExternal(notice))
            }
            _ => Ok(InstallOutcome::OpenedExternal(format!(
                "Open {RELEASES_PAGE_URL} to download Lyra {}.",
                info.version
            ))),
        };
    }

    // 3) User-local install (`~/.local/bin` or extracted tarball): atomic binary swap + clean restart.
    if !linux.tarball_url.is_empty() {
        let stage = std::env::temp_dir().join(format!("lyra-update-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&stage);
        std::fs::create_dir_all(&stage).map_err(|e| format!("Temp dir error: {e}"))?;
        let tarball = stage.join("lyra.tar.gz");
        download_to_file(http, &linux.tarball_url, &tarball, on_progress).await?;

        let status = std::process::Command::new("tar")
            .args([
                "-xzf",
                &tarball.to_string_lossy(),
                "-C",
                &stage.to_string_lossy(),
            ])
            .status()
            .map_err(|e| format!("Could not run tar: {e}"))?;
        if !status.success() {
            let _ = std::fs::remove_dir_all(&stage);
            return Err("Failed to extract Linux update archive.".to_string());
        }

        let extracted_dir = stage.join("lyra-linux-x86_64");
        let new_lyra = extracted_dir.join("lyra");
        if !new_lyra.is_file() {
            let _ = std::fs::remove_dir_all(&stage);
            return Err("Update archive did not contain lyra binary.".to_string());
        }
        let staged_lyra = exe_dir.join(".lyra.new");
        std::fs::copy(&new_lyra, &staged_lyra).map_err(|e| format!("Copy failed: {e}"))?;
        std::fs::set_permissions(&staged_lyra, std::fs::Permissions::from_mode(0o755))
            .map_err(|e| format!("chmod failed: {e}"))?;
        std::fs::rename(&staged_lyra, &exe_path).map_err(|e| format!("Swap failed: {e}"))?;

        let new_login = extracted_dir.join("lyra-login");
        if new_login.is_file() {
            let staged_login = exe_dir.join(".lyra-login.new");
            if std::fs::copy(&new_login, &staged_login).is_ok() {
                let _ = std::fs::set_permissions(
                    &staged_login,
                    std::fs::Permissions::from_mode(0o755),
                );
                let _ = std::fs::rename(&staged_login, exe_dir.join("lyra-login"));
            }
        }
        let _ = std::fs::remove_dir_all(&stage);

        return Ok(InstallOutcome::Restarting {
            message: format!("Updated to Lyra {}. Restarting...", info.version),
            relaunch_exe: Some(exe_path),
        });
    }

    Ok(InstallOutcome::OpenedExternal(format!(
        "Open {} to download Lyra {}.",
        info.release_url, info.version
    )))
}

#[cfg(target_os = "macos")]
async fn install_macos<F>(
    http: &reqwest::Client,
    info: &UpdateInfo,
    on_progress: F,
) -> Result<InstallOutcome, String>
where
    F: FnMut(f32) + Send,
{
    let dmg_url = if cfg!(target_arch = "aarch64") {
        info.manifest
            .platforms
            .macos_arm64
            .as_ref()
            .map(|m| m.dmg_url.as_str())
    } else {
        info.manifest
            .platforms
            .macos_x86_64
            .as_ref()
            .map(|m| m.dmg_url.as_str())
    }
    .filter(|u| !u.is_empty());

    if let Some(url) = dmg_url {
        let dl_dir = directories::UserDirs::new()
            .and_then(|u| u.download_dir().map(Path::to_path_buf))
            .unwrap_or_else(std::env::temp_dir);
        let safe_ver: String = info
            .version
            .chars()
            .filter(|c| c.is_ascii_alphanumeric() || *c == '.' || *c == '-')
            .collect();
        let dmg_path = dl_dir.join(format!("Lyra-{safe_ver}.dmg"));
        download_to_file(http, url, &dmg_path, on_progress).await?;
        let _ = std::process::Command::new("open").arg(&dmg_path).spawn();
        return Ok(InstallOutcome::OpenedExternal(format!(
            "Downloaded {} — drag Lyra to Applications to finish updating.",
            dmg_path.display()
        )));
    }

    let _ = std::process::Command::new("open")
        .arg(&info.release_url)
        .spawn();
    Ok(InstallOutcome::OpenedExternal(format!(
        "Opened release page for Lyra {}.",
        info.version
    )))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compares_stable_and_prerelease_versions_accurately() {
        assert!(is_newer_version("0.1.0", "0.1.1"));
        assert!(is_newer_version("0.1.0", "0.2.0"));
        assert!(is_newer_version("0.1.0-nyanko.20261229", "0.1.0-nyanko.20261230"));
        assert!(is_newer_version("0.1.0-nyanko.20261230", "0.1.0"));
        assert!(is_newer_version("0.1.1", "0.2.0-nyanko.20270101"));
        assert!(is_newer_version(
            "0.2.0-nyanko.20270101",
            "0.2.0-nyanko.20270101.2"
        ));
        assert!(is_newer_version(
            "0.2.0-nyanko.20270101.2",
            "0.2.0-nyanko.20270102"
        ));
        assert!(is_newer_version("0.2.0-nyanko.20270102", "0.2.0"));
        assert!(!is_newer_version("0.1.0", "0.1.0-nyanko.20261230"));
        assert!(!is_newer_version("0.2.0", "0.1.9"));
        assert!(!is_newer_version("0.1.0", "v0.1.0"));
    }

    #[test]
    fn parses_markdown_release_notes_into_clean_bullets() {
        let md = "## What's Changed\n- **Silent updates** on Windows in https://github.com/ryhndastra/lyra/pull/12\n* Added `Suggested songs` to playlists\n**Full Changelog**: https://github.com/ryhndastra/lyra/compare/v0.1.0...v0.2.0\n";
        let lines = parse_release_notes(md);
        assert_eq!(
            lines,
            vec![
                "Silent updates on Windows".to_string(),
                "Added Suggested songs to playlists".to_string(),
            ]
        );
    }

    #[test]
    fn resolves_arch_aur_delivery_without_recommending_paru_when_version_is_absent() {
        assert_eq!(normalize_aur_pkgver("0.1.1-1"), "0.1.1");
        assert_eq!(normalize_aur_pkgver("0.2.0-2"), "0.2.0");
        assert!(aur_has_version("0.1.1-1", "0.1.1"));
        assert!(aur_has_version("0.2.0-1", "0.2.0"));
        assert!(!aur_has_version("0.1.1-1", "0.2.0-nyanko.20270101"));
        assert!(!aur_has_version("0.1.1-1", "0.2.0"));

        // Dev pre-release while AUR lyra-bin is on stable 0.1.1 -> NEVER recommend paru!
        let dev = resolve_arch_aur_delivery("paru", "lyra-bin", "0.2.0-nyanko.20270101", Some("0.1.1-1"));
        assert!(matches!(dev, UpdateDeliveryMode::SystemPackageManualDownload { .. }));

        // Dev pre-release even if AUR RPC fails -> still NEVER recommend paru!
        let dev_offline = resolve_arch_aur_delivery("paru", "lyra-bin", "0.2.0-nyanko.20270101", None);
        assert!(matches!(dev_offline, UpdateDeliveryMode::SystemPackageManualDownload { .. }));

        // Stable release synced on AUR -> ready for paru!
        let stable_ready = resolve_arch_aur_delivery("paru", "lyra-bin", "0.2.0", Some("0.2.0-1"));
        assert_eq!(
            stable_ready,
            UpdateDeliveryMode::SystemPackageReady {
                command: "paru -Syu lyra-bin".to_string()
            }
        );

        // Stable release not yet synced to AUR -> warn instead of sending user into nothing-to-do loop!
        let stable_lag = resolve_arch_aur_delivery("paru", "lyra-bin", "0.2.0", Some("0.1.1-1"));
        assert!(matches!(stable_lag, UpdateDeliveryMode::SystemPackageManualDownload { .. }));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn executable_fingerprint_detects_atomic_on_disk_replacement() {
        let dir = std::env::temp_dir().join(format!("lyra-fp-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("temp dir");
        let bin = dir.join("lyra");
        let staged = dir.join("lyra.new");
        std::fs::write(&bin, b"v0.1.1").expect("write old bin");
        let fp = ExecutableFingerprint::capture_path(&bin).expect("capture fingerprint");
        assert!(!fp.is_replaced_on_disk());

        std::fs::write(&staged, b"v0.2.0-upgraded").expect("write new bin");
        std::fs::rename(&staged, &bin).expect("atomic replace");
        assert!(fp.is_replaced_on_disk());

        let _ = std::fs::remove_dir_all(&dir);
    }
}
