pub mod config;
pub mod mem;
pub mod queue;
pub mod session;
pub mod updater;

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, RwLock};

use tokio::runtime::Handle;
use tokio::sync::mpsc;

use crate::audio::{AudioCommand, AudioEngine, AudioEvent};
use crate::auth;
use crate::core::config::AppConfig;
use crate::core::session::{SavedSession, StartupCache};
use crate::downloader::{DownloadEntry, DownloadEvent, DownloadManager};
use crate::innertube::{
    AccountProfile, HomeFeed, InnertubeClient, LibraryFeed, SearchFilter, SearchPage,
    SearchSuggestions, Track,
};
use crate::lyrics::{LyricsFetcher, LyricsState};
use crate::resolver::{ResolvedStream, StreamResolver};
use crate::transfer::matcher::{MatchedCandidate, custom_search_for_source};
use crate::transfer::sources::SourceTrack;
use crate::transfer::spotify_account::{self, SpotifyPlaylistSummary};
use crate::transfer::{TransferSession, export_tracks_to_csv_and_m3u, run_playlist_lookup_and_match};
use crate::ui::thumbnails::{DecodedThumb, ThumbSize, ThumbnailLoader};

#[derive(Debug, Clone)]
pub enum AppCommand {
    LoadHome { mood_params: Option<String> },
    LoadMoreHome { continuation: String },
    LoadExplore,
    LoadLibrary,
    PickPlaylistCover { playlist_id: String },
    Search { query: String, filter: SearchFilter },
    RemoteSearch { request_id: u64, query: String },
    FetchSearchSuggestions { query: String },
    CancelSearchSuggestions,
    OpenCollection { browse_id: String },
    OpenArtist { browse_id: String },
    OpenArtistByName { name: String },
    SetArtistSubscribed { channel_id: String, subscribe: bool },
    LoadCollectionSuggestions {
        browse_id: String,
        seed_ids: Vec<String>,
        exclude_ids: Vec<String>,
    },
    PlayCollectionNow { browse_id: String, shuffle: bool },
    QueueCollection { browse_id: String, play_next: bool },
    AddTrackToPlaylist {
        playlist_id: String,
        playlist_title: String,
        video_id: String,
        track_title: String,
    },
    CreatePlaylistWithTrack {
        title: String,
        video_id: String,
        track_title: String,
        thumbnail_url: Option<String>,
    },
    RemoveTrackFromPlaylist {
        playlist_id: String,
        video_id: String,
        set_video_id: String,
        track_title: String,
    },
    DeletePlaylist {
        playlist_id: String,
        title: String,
    },
    RenamePlaylist {
        playlist_id: String,
        new_title: String,
    },
    LoadLyrics {
        track: Track,
    },
    CancelLyrics,
    RomanizeLyrics {
        video_id: String,
        lines: Vec<String>,
    },
    SaveStartupHome(HomeFeed),
    SaveStartupPlaylists(Vec<crate::innertube::ShelfCard>),
    SetTrackDisliked { video_id: String, disliked: bool },
    CopyToClipboard { text: String, label: String },
    FetchThumb { url: String, kind: ThumbSize },
    PlayTrack { track: Track },
    PlayTrackCrossfade { track: Track },
    PlayTrackAt { track: Track, start_at_secs: f32 },
    SaveSession(Option<SavedSession>),
    LoadAutoplayRadio { seed_video_id: String },
    SteerAutoplayVibe {
        seed_video_id: String,
        seed_title: String,
        seed_artist: String,
        vibe: String,
        replace_upcoming: bool,
    },
    PrefetchTrack { video_id: String },
    HoverPrefetchTrack { video_id: String },
    SetTrackLiked { video_id: String, liked: bool },
    DownloadTrack { track: Track },
    RemoveDownload { video_id: String },
    RefreshAuth,
    StartGoogleLogin,
    SaveCookieInput { raw_cookie_or_path: String, browser: String },
    SignOutAccount,
    SelectAccountChannel { page_id: String },
    StartPlaylistTransfer { input: String },
    CancelPlaylistTransfer,
    StartSpotifyLogin,
    ConnectSpotifySpDc { sp_dc: String },
    SignOutSpotify,
    RefreshSpotifyLibrary,
    SearchTransferCustomCandidate {
        row_index: usize,
        source: SourceTrack,
        query: String,
    },
    CommitPlaylistTransfer { title: String, destination: String, video_ids: Vec<String> },
    ExportTracksCsv { name: String, tracks: Vec<Track> },
    ResolveExternalMusicLink { url: String },
    AudioPause,
    AudioResume,
    AudioStop,
    AudioSeek(f32),
    AudioVolume { volume: f32, muted: bool },
    SetTickIntervalMs(u64),
    UpdateConfig(Box<AppConfig>),
    CheckForUpdates { channel: String, manual: bool },
    InstallUpdate(Box<updater::UpdateInfo>),
    OpenExternalUrl(String),
}

#[derive(Debug, Clone)]
pub struct TransferCommitOutcome {
    pub message: String,
    pub playlist_id: Option<String>,
    pub playlist_title: String,
    pub track_count: usize,
}

#[derive(Debug, Clone)]
pub enum UiEvent {
    HomeLoaded(Result<HomeFeed, String>),
    HomeMoreLoaded(Result<HomeFeed, String>),
    PlaylistCoverUpdated {
        playlist_id: String,
        notice: String,
    },
    ExploreLoaded(Result<HomeFeed, String>),
    LibraryLoaded(Result<LibraryFeed, String>),
    AuthUpdated {
        authenticated: bool,
        message: Option<String>,
        cookies_file: Option<String>,
    },
    AccountProfileLoaded(Option<AccountProfile>),
    AccountAvatarCached,
    SidebarPlaylistsLoaded(Vec<crate::innertube::ShelfCard>),
    SpotifyAuthUpdated {
        signed_in: bool,
        user_name: String,
        message: Option<String>,
    },
    SpotifyLibraryLoaded(Result<Vec<SpotifyPlaylistSummary>, String>),
    TransferProgress {
        done: usize,
        total: usize,
        title: String,
        current_song: String,
    },
    TransferReady(Result<TransferSession, String>),
    TransferCustomCandidatesLoaded {
        row_index: usize,
        candidates: Vec<MatchedCandidate>,
    },
    TransferCommitted(Result<TransferCommitOutcome, String>),
    ExportCompleted(Result<String, String>),
    ExternalLinkResolved {
        query: String,
        notice: String,
    },
    DownloadsUpdated(Vec<DownloadEntry>),
    DownloadStatus(String),
    SearchLoaded {
        query: String,
        result: Result<SearchPage, String>,
    },
    RemoteSearchLoaded {
        request_id: u64,
        query: String,
        result: Result<Vec<Track>, String>,
    },
    SearchSuggestionsLoaded {
        query: String,
        suggestions: SearchSuggestions,
    },
    CollectionLoaded(Result<crate::innertube::CollectionDetail, String>),
    ArtistLoaded(Result<Box<crate::innertube::ArtistDetail>, String>),
    ArtistSubscribeUpdated {
        channel_id: String,
        subscribed: bool,
        error: Option<String>,
    },
    CollectionSuggestionsLoaded {
        browse_id: String,
        tracks: Vec<Track>,
    },
    CollectionPlayNowLoaded {
        tracks: Result<Vec<Track>, String>,
        shuffle: bool,
    },
    CollectionQueueLoaded {
        tracks: Result<Vec<Track>, String>,
        play_next: bool,
    },
    PlaylistCreated {
        card: crate::innertube::ShelfCard,
        notice: String,
    },
    PlaylistDeleted {
        playlist_id: String,
        notice: String,
    },
    PlaylistRenamed {
        playlist_id: String,
        new_title: String,
        notice: String,
    },
    Notice(String),
    ThumbLoaded {
        url: String,
        kind: ThumbSize,
        thumb: DecodedThumb,
    },
    ThumbFailed {
        url: String,
        kind: ThumbSize,
    },
    PlaybackPosition {
        video_id: String,
        elapsed_ms: u64,
        elapsed_secs: u32,
        duration_secs: Option<u32>,
        ratio: f32,
    },
    PlaybackEnded {
        video_id: String,
    },
    PlaybackCrossfadeHandover {
        video_id: String,
    },
    PlaybackError(String),
    LyricsLoaded {
        video_id: String,
        state: LyricsState,
    },
    LyricsRomanized {
        video_id: String,
        lines: Vec<String>,
    },
    AutoplayLoaded {
        seed_video_id: String,
        tracks: Vec<Track>,
        replace_upcoming: bool,
        vibe: String,
    },
    PreferHlsEnabled,
    MediaControl(crate::integrations::media_controls::MediaAction),
    TrayControl(crate::integrations::tray::TrayAction),
    ActivateWindow,
    ToggleIslandHotkey,
    RemoteControl(crate::integrations::remote::RemoteAction),
    AutoDuckStatus {
        active: bool,
        source: String,
    },
    AutoVibeTriggered(crate::integrations::auto_vibe::AutoVibeTrigger),
    AutoVibeActiveApp(String),
    ConfigSaved(Result<(), String>),
    UpdateChecked {
        manual: bool,
        result: Result<updater::UpdateCheckResult, String>,
    },
    UpdateDownloadProgress(f32),
    UpdateInstallFinished(Result<updater::InstallOutcome, String>),
}

pub fn custom_playlist_cover_path(playlist_id: &str) -> Option<std::path::PathBuf> {
    let dirs = directories::ProjectDirs::from("org", "ixo", "lyra")?;
    let safe: String = playlist_id
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
        .take(64)
        .collect();
    if safe.is_empty() {
        return None;
    }
    Some(dirs.config_dir().join("playlist_covers").join(format!("{safe}.png")))
}

pub fn load_custom_playlist_cover_bytes(playlist_id: &str) -> Option<Vec<u8>> {
    let path = custom_playlist_cover_path(playlist_id)?;
    std::fs::read(path).ok().filter(|b| !b.is_empty())
}

pub fn delete_custom_playlist_cover(playlist_id: &str) {
    if let Some(path) = custom_playlist_cover_path(playlist_id) {
        let _ = std::fs::remove_file(path);
    }
}

/// Prevents spawning duplicate OS file-picker threads if the user double-clicks "Change photo".
static FILE_PICKER_BUSY: AtomicBool = AtomicBool::new(false);

#[cfg(any(target_os = "linux", test))]
fn decode_file_uri_to_path(uri: &str) -> Option<std::path::PathBuf> {
    let raw = uri.trim().strip_prefix("file://")?;
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let Ok(hex) = std::str::from_utf8(&bytes[i + 1..i + 3])
            && let Ok(val) = u8::from_str_radix(hex, 16)
        {
            out.push(val);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    let decoded = String::from_utf8(out).ok()?;
    (!decoded.is_empty()).then(|| std::path::PathBuf::from(decoded))
}

#[cfg(target_os = "linux")]
fn portal_image_filters_value() -> zbus::zvariant::Value<'static> {
    let filters: Vec<(String, Vec<(u32, String)>)> = vec![(
        "Images".to_string(),
        vec![
            (0u32, "*.png".to_string()),
            (0u32, "*.jpg".to_string()),
            (0u32, "*.jpeg".to_string()),
            (0u32, "*.webp".to_string()),
            (0u32, "*.PNG".to_string()),
            (0u32, "*.JPG".to_string()),
            (0u32, "*.JPEG".to_string()),
            (0u32, "*.WEBP".to_string()),
        ],
    )];
    zbus::zvariant::Value::from(filters)
}

#[cfg(target_os = "linux")]
fn pick_image_via_xdg_portal() -> Result<Option<std::path::PathBuf>, String> {
    use std::collections::HashMap;
    use zbus::zvariant::{OwnedObjectPath, OwnedValue, Value};

    let conn = zbus::blocking::Connection::session()
        .map_err(|e| format!("D-Bus session unavailable: {e}"))?;
    let unique = conn
        .unique_name()
        .ok_or_else(|| "Missing D-Bus unique name".to_string())?;
    let sender_token = unique.as_str().trim_start_matches(':').replace('.', "_");
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.subsec_nanos())
        .unwrap_or(0);
    let handle_token = format!("lyra_pick_{}_{}", std::process::id(), nanos);
    let expected_path =
        format!("/org/freedesktop/portal/desktop/request/{sender_token}/{handle_token}");

    let req_proxy = zbus::blocking::Proxy::new(
        &conn,
        "org.freedesktop.portal.Desktop",
        expected_path.as_str(),
        "org.freedesktop.portal.Request",
    )
    .map_err(|e| format!("Portal request proxy failed: {e}"))?;
    let mut signals = req_proxy
        .receive_signal("Response")
        .map_err(|e| format!("Portal signal subscribe failed: {e}"))?;

    let chooser = zbus::blocking::Proxy::new(
        &conn,
        "org.freedesktop.portal.Desktop",
        "/org/freedesktop/portal/desktop",
        "org.freedesktop.portal.FileChooser",
    )
    .map_err(|e| format!("Portal FileChooser unavailable: {e}"))?;

    let mut options: HashMap<&str, Value<'_>> = HashMap::new();
    options.insert("handle_token", Value::from(handle_token.as_str()));
    options.insert("modal", Value::from(true));
    options.insert("accept_label", Value::from("Choose"));
    options.insert("filters", portal_image_filters_value());

    let returned_path: OwnedObjectPath = match chooser
        .call("OpenFile", &("", "Choose playlist cover photo", options))
    {
        Ok(p) => p,
        Err(_) => {
            // Retry without image filters in case a minimal portal backend rejects filter tuples.
            let mut bare_opts: HashMap<&str, Value<'_>> = HashMap::new();
            bare_opts.insert("handle_token", Value::from(handle_token.as_str()));
            bare_opts.insert("modal", Value::from(true));
            chooser
                .call("OpenFile", &("", "Choose playlist cover photo", bare_opts))
                .map_err(|e| format!("Portal OpenFile failed: {e}"))?
        }
    };

    if returned_path.as_str() != expected_path {
        let alt_proxy = zbus::blocking::Proxy::new(
            &conn,
            "org.freedesktop.portal.Desktop",
            returned_path.as_str(),
            "org.freedesktop.portal.Request",
        )
        .map_err(|e| format!("Portal fallback request proxy failed: {e}"))?;
        signals = alt_proxy
            .receive_signal("Response")
            .map_err(|e| format!("Portal fallback signal subscribe failed: {e}"))?;
    }

    let Some(msg) = signals.next() else {
        return Err("Portal closed before responding".to_string());
    };
    let (response, results): (u32, HashMap<String, OwnedValue>) = msg
        .body()
        .deserialize()
        .map_err(|e| format!("Portal response decode failed: {e}"))?;
    match response {
        0 => {}
        1 => return Ok(None), // User explicitly clicked Cancel.
        code => return Err(format!("Portal dialog failed (code {code})")),
    }
    let Some(uris_val) = results.get("uris") else {
        return Ok(None);
    };
    let uris: Vec<String> = Vec::<String>::try_from(uris_val.clone())
        .map_err(|e| format!("Portal URI parse failed: {e}"))?;
    Ok(uris.first().and_then(|u| decode_file_uri_to_path(u)))
}

fn pick_image_file_native() -> Result<Option<std::path::PathBuf>, String> {
    #[cfg(target_os = "linux")]
    {
        use std::process::{Command, Stdio};
        use std::time::{Duration, Instant};

        // Layer 1: Native Wayland / Hyprland / GNOME / KDE XDG Desktop Portal via zbus.
        let mut last_err: Option<String> = match pick_image_via_xdg_portal() {
            Ok(picked) => return Ok(picked),
            Err(err) => Some(err),
        };

        // Layer 2: Direct GTK4/GTK3 zenity bypassing portal (`GDK_DEBUG=no-portals` for GTK4,
        // `GTK_USE_PORTAL=0` for GTK3) so it opens a native Wayland/X11 dialog directly.
        let zenity_attempts: &[&[&str]] = &[
            &[
                "--file-selection",
                "--title=Choose playlist cover photo",
                "--file-filter=Images | *.png *.jpg *.jpeg *.webp",
            ],
            &["--file-selection", "--title=Choose playlist cover photo"],
        ];
        for args in zenity_attempts {
            let started = Instant::now();
            match Command::new("zenity")
                .args(*args)
                .env("GDK_DEBUG", "no-portals")
                .env("GTK_USE_PORTAL", "0")
                .stdin(Stdio::null())
                .output()
            {
                Ok(out) => {
                    if out.status.success() {
                        let p = String::from_utf8_lossy(&out.stdout).trim().to_string();
                        return Ok((!p.is_empty()).then(|| std::path::PathBuf::from(p)));
                    }
                    let code = out.status.code().unwrap_or(-1);
                    let err_txt = String::from_utf8_lossy(&out.stderr).trim().to_string();
                    let err_low = err_txt.to_ascii_lowercase();
                    let too_fast_for_human = started.elapsed() < Duration::from_millis(160);
                    let fatal = too_fast_for_human
                        || err_low.contains("failed to open display")
                        || err_low.contains("cannot open display")
                        || err_low.contains("unknown option")
                        || err_low.contains("gtk-critical")
                        || err_low.contains("portal")
                        || err_low.contains("could not connect");
                    if (code == 1 || code == 5) && !fatal {
                        return Ok(None);
                    }
                    if !err_txt.is_empty() {
                        last_err = Some(err_txt);
                    } else if too_fast_for_human {
                        last_err = Some(format!("zenity exited immediately (code {code})"));
                    }
                }
                Err(e) => {
                    last_err = Some(e.to_string());
                    break;
                }
            }
        }

        // Layer 3: KDE / lightweight GTK fallback dialogs.
        for (bin, args) in [
            (
                "kdialog",
                &[
                    "--getopenfilename",
                    ".",
                    "*.png *.jpg *.jpeg *.webp|Image files",
                ][..],
            ),
            ("yad", &["--file", "--title=Choose playlist cover photo"][..]),
            (
                "qarma",
                &[
                    "--file-selection",
                    "--title=Choose playlist cover photo",
                ][..],
            ),
        ] {
            if let Ok(out) = Command::new(bin).args(args).stdin(Stdio::null()).output() {
                if out.status.success() {
                    let p = String::from_utf8_lossy(&out.stdout).trim().to_string();
                    return Ok((!p.is_empty()).then(|| std::path::PathBuf::from(p)));
                }
                if out.status.code() == Some(1) {
                    return Ok(None);
                }
            }
        }
        Err(last_err.unwrap_or_else(|| {
            "Could not open Linux file picker (start xdg-desktop-portal or install zenity/kdialog)."
                .to_string()
        }))
    }
    #[cfg(target_os = "windows")]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        let script = "Add-Type -AssemblyName System.Windows.Forms; \
            $f = New-Object System.Windows.Forms.OpenFileDialog; \
            $f.Filter = 'Images (*.png;*.jpg;*.jpeg;*.webp)|*.png;*.jpg;*.jpeg;*.webp'; \
            if ($f.ShowDialog() -eq 'OK') { Write-Output $f.FileName }";
        let out = std::process::Command::new("powershell")
            .args(["-NoProfile", "-STA", "-Command", script])
            .creation_flags(CREATE_NO_WINDOW)
            .output()
            .map_err(|e| format!("Could not open file picker: {e}"))?;
        let p = String::from_utf8_lossy(&out.stdout).trim().to_string();
        Ok((!p.is_empty()).then(|| std::path::PathBuf::from(p)))
    }
    #[cfg(target_os = "macos")]
    {
        let out = std::process::Command::new("osascript")
            .args([
                "-e",
                "POSIX path of (choose file of type {\"public.image\"} with prompt \"Choose playlist cover photo\")",
            ])
            .output()
            .map_err(|e| format!("Could not open file picker: {e}"))?;
        if !out.status.success() {
            return Ok(None);
        }
        let p = String::from_utf8_lossy(&out.stdout).trim().to_string();
        Ok((!p.is_empty()).then(|| std::path::PathBuf::from(p)))
    }
}

fn pick_and_save_playlist_cover(playlist_id: &str) -> Result<bool, String> {
    let Some(src_path) = pick_image_file_native()? else {
        return Ok(false);
    };
    let dst_path = custom_playlist_cover_path(playlist_id)
        .ok_or_else(|| "Invalid playlist identifier.".to_string())?;
    let bytes = std::fs::read(&src_path).map_err(|e| format!("Could not read image: {e}"))?;
    let img = image::load_from_memory(&bytes)
        .map_err(|e| format!("Unsupported image format: {e}"))?;
    let resized = img.resize_to_fill(256, 256, image::imageops::FilterType::CatmullRom);
    if let Some(parent) = dst_path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| format!("Could not create cover dir: {e}"))?;
    }
    resized
        .save_with_format(&dst_path, image::ImageFormat::Png)
        .map_err(|e| format!("Could not save cover: {e}"))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&dst_path, std::fs::Permissions::from_mode(0o600));
    }
    Ok(true)
}

fn open_external_url(url: &str) -> bool {
    let trimmed = url.trim();
    if !(trimmed.starts_with("https://") || trimmed.starts_with("http://")) {
        return false;
    }
    #[cfg(target_os = "linux")]
    let mut cmd = {
        let mut c = std::process::Command::new("xdg-open");
        c.arg(trimmed);
        c
    };
    #[cfg(target_os = "windows")]
    let mut cmd = {
        use std::os::windows::process::CommandExt;
        let mut c = std::process::Command::new("cmd");
        c.args(["/C", "start", "", trimmed])
            .creation_flags(0x0800_0000);
        c
    };
    #[cfg(target_os = "macos")]
    let mut cmd = {
        let mut c = std::process::Command::new("open");
        c.arg(trimmed);
        c
    };
    cmd.stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .is_ok()
}

fn copy_text_to_clipboard(text: &str) -> bool {
    use std::io::Write;
    use std::process::{Command, Stdio};

    #[cfg(target_os = "linux")]
    let candidates: &[(&str, &[&str])] = &[
        ("wl-copy", &[]),
        ("xclip", &["-selection", "clipboard"]),
        ("xsel", &["--clipboard", "--input"]),
    ];
    #[cfg(target_os = "windows")]
    let candidates: &[(&str, &[&str])] = &[("clip", &[])];
    #[cfg(target_os = "macos")]
    let candidates: &[(&str, &[&str])] = &[("pbcopy", &[])];

    for (bin, args) in candidates {
        let mut cmd = Command::new(bin);
        cmd.args(*args)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        #[cfg(target_os = "windows")]
        {
            use std::os::windows::process::CommandExt;
            cmd.creation_flags(0x0800_0000);
        }
        if let Ok(mut child) = cmd.spawn() {
            if let Some(mut stdin) = child.stdin.take() {
                let _ = stdin.write_all(text.as_bytes());
            }
            if child.wait().is_ok_and(|s| s.success()) {
                return true;
            }
        }
    }
    false
}

async fn cache_account_avatar_bytes<F>(http: &reqwest::Client, url: &str, emit: &Arc<F>)
where
    F: Fn(UiEvent) + Send + Sync + 'static,
{
    let trimmed = url.trim();
    if trimmed.is_empty() {
        return;
    }
    let resp = http
        .get(trimmed)
        .header(
            reqwest::header::USER_AGENT,
            "Mozilla/5.0 (X11; Linux x86_64; rv:134.0) Gecko/20100101 Firefox/134.0",
        )
        .timeout(std::time::Duration::from_secs(10))
        .send()
        .await;
    if let Ok(r) = resp
        && r.status().is_success()
        && let Ok(bytes) = r.bytes().await
        && !bytes.is_empty()
    {
        auth::save_cached_account_avatar(&bytes);
        emit(UiEvent::AccountAvatarCached);
    }
}

fn dispatch_resolved_stream(
    audio: &AudioEngine,
    video_id: String,
    stream: ResolvedStream,
    fallback_duration_secs: Option<u32>,
    attempt: u8,
    start_at_secs: f32,
    crossfade_in: bool,
) {
    let duration_secs = stream.duration_secs.or(fallback_duration_secs);
    if let Some(segments) = stream.hls_segments {
        audio.send(AudioCommand::PlayHls {
            video_id,
            segments,
            first_segment: stream.first_segment,
            headers: stream.headers,
            duration_secs,
            start_at_secs,
            crossfade_in,
        });
    } else {
        audio.send(AudioCommand::PlayUrl {
            video_id,
            url: stream.url,
            ext: stream.ext,
            headers: stream.headers,
            content_length: stream.content_length,
            duration_secs,
            attempt,
            start_at_secs,
            crossfade_in,
        });
    }
}

fn shuffle_with_fresh_entropy<T>(slice: &mut [T]) {
    use std::sync::atomic::{AtomicU64, Ordering as AtomOrd};
    static NONCE: AtomicU64 = AtomicU64::new(0x9e37_79b9_7f4a_7c15);

    if slice.len() <= 1 {
        return;
    }
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(0);
    let bump = NONCE.fetch_add(0x6c62_272e_07bb_0142, AtomOrd::Relaxed);
    let mut state = nanos ^ bump ^ u64::from(std::process::id()).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    if state == 0 {
        state = 0x517c_c1b7_2722_0a95;
    }
    for i in (1..slice.len()).rev() {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        let j = (state as usize) % (i + 1);
        slice.swap(i, j);
    }
}

/// Fetches fresh, non-static song recommendations matching the average vibe of a playlist
/// by picking up to 2 random seed tracks from the playlist, blending their YouTube Music
/// radio mixes, excluding tracks already in the playlist, and shuffling the result.
async fn fetch_randomized_playlist_suggestions(
    client: &InnertubeClient,
    mut seed_ids: Vec<String>,
    exclude_ids: &[String],
    limit: usize,
) -> Vec<Track> {
    use std::collections::HashSet;

    if seed_ids.is_empty() || limit == 0 {
        return Vec::new();
    }
    shuffle_with_fresh_entropy(&mut seed_ids);
    let mut exclude: HashSet<String> = exclude_ids.iter().cloned().collect();
    let mut pool: Vec<Track> = Vec::new();

    for seed in seed_ids.into_iter().take(3) {
        if let Ok(radio_tracks) = client.radio(&seed).await {
            for t in radio_tracks {
                if !t.video_id.is_empty() && exclude.insert(t.video_id.clone()) {
                    pool.push(t);
                }
            }
        }
    }

    shuffle_with_fresh_entropy(&mut pool);
    pool.truncate(limit);
    pool
}

/// Spawns the async background controller on the 2-worker Tokio runtime.
/// All network, thumbnail decoding, yt-dlp subprocess, and audio streaming run off the UI thread.
pub fn spawn_core<F>(
    rt: &Handle,
    initial_config: &AppConfig,
    on_event: F,
) -> mpsc::UnboundedSender<AppCommand>
where
    F: Fn(UiEvent) + Send + Sync + 'static,
{
    let (tx, mut rx) = mpsc::unbounded_channel::<AppCommand>();
    let emit = Arc::new(on_event);
    let worker_handle = rt.clone();
    let initial_volume = initial_config.volume;
    let initial_yt_dlp = initial_config.yt_dlp_path.clone();
    let initial_browser = initial_config.cookies_from_browser.clone();
    let initial_cookies_file = initial_config.cookies_file.clone();
    let initial_page_id = initial_config.account_page_id.clone();
    let initial_prefer_hls = initial_config.prefer_hls;
    let initial_crossfade_secs = initial_config.crossfade_secs;
    let initial_auto_vibe_enabled = initial_config.auto_vibe_enabled;
    let initial_auto_vibe_rules = initial_config.auto_vibe_rules.clone();
    let initial_duck_cfg = crate::audio::AutoDuckConfig {
        enabled: initial_config.auto_duck_enabled,
        duck_level: initial_config.auto_duck_level,
        mode: crate::audio::DuckTriggerMode::from_config(&initial_config.auto_duck_mode),
    };

    rt.spawn(async move {
        // Single shared rustls-tls HTTP client with balanced keep-alive pool across
        // InnerTube, /player, HLS manifest, and thumbnail CDN hosts (fast playback, low TLS RAM).
        let shared_http = reqwest::Client::builder()
            .connect_timeout(std::time::Duration::from_secs(10))
            .tcp_nodelay(true)
            .pool_max_idle_per_host(1)
            .pool_idle_timeout(std::time::Duration::from_secs(10))
            .build()
            .unwrap_or_else(|_| reqwest::Client::new());

        let client = Arc::new(InnertubeClient::with_http(shared_http.clone()));
        client.set_page_id(initial_page_id.clone());
        let resolver = Arc::new(StreamResolver::new(
            shared_http.clone(),
            Some(Arc::clone(&client)),
            initial_yt_dlp.clone(),
            initial_browser.clone(),
            initial_cookies_file.clone(),
            initial_prefer_hls,
        ));
        let emit_dl = Arc::clone(&emit);
        let downloader = Arc::new(DownloadManager::spawn(
            &worker_handle,
            initial_yt_dlp.clone(),
            initial_browser.clone(),
            initial_cookies_file.clone(),
            move |ev| match ev {
                DownloadEvent::Status(msg) => emit_dl(UiEvent::DownloadStatus(msg)),
                DownloadEvent::Updated(list) => emit_dl(UiEvent::DownloadsUpdated(list)),
            },
        ));
        emit(UiEvent::DownloadsUpdated(downloader.list_entries()));

        let mut last_auth_settings = (
            initial_yt_dlp.clone(),
            initial_browser.clone(),
            initial_cookies_file.clone(),
        );

        // Synchronous local cookie bootstrap (< 0.1 ms) so `client` is ALREADY authenticated
        // before the UI's first `LoadHome` arrives, eliminating duplicate startup Home fetches
        // and avoiding eager 5 MB VLLM JSON parsing before the user opens Library.
        if let Some(cookies) = auth::load_local_cookies_sync(&initial_cookies_file) {
            client.set_auth(cookies);
            emit(UiEvent::AuthUpdated {
                authenticated: true,
                message: None,
                cookies_file: None,
            });
            let cached_profile = auth::load_cached_account_profile();
            let has_cached_avatar = auth::account_avatar_cache_path().is_some_and(|p| p.is_file());
            if let Some(ref prof) = cached_profile {
                emit(UiEvent::AccountProfileLoaded(Some(prof.clone())));
            }
            if has_cached_avatar {
                emit(UiEvent::AccountAvatarCached);
            }

            let client_init = Arc::clone(&client);
            let http_init = shared_http.clone();
            let emit_init = Arc::clone(&emit);
            let need_profile = cached_profile.is_none();
            let cached_avatar_url = cached_profile.and_then(|p| p.avatar_url);
            worker_handle.spawn(async move {
                // Lightweight sidebar playlist list only (LibraryLiked + History load lazily on tab click).
                if let Ok(pls) = client_init.browse_library_playlists().await {
                    emit_init(UiEvent::SidebarPlaylistsLoaded(pls));
                }
                let avatar_url = if need_profile {
                    if let Ok(prof) = client_init.fetch_account_profile().await {
                        auth::save_cached_account_profile(&prof);
                        let url = prof.avatar_url.clone();
                        emit_init(UiEvent::AccountProfileLoaded(Some(prof)));
                        url
                    } else {
                        None
                    }
                } else {
                    cached_avatar_url
                };
                if !has_cached_avatar
                    && let Some(url) = avatar_url
                {
                    cache_account_avatar_bytes(&http_init, &url, &emit_init).await;
                }
                crate::core::mem::trim_heap_now();
            });
        } else if !initial_browser.trim().is_empty() {
            let client_init = Arc::clone(&client);
            let http_init = shared_http.clone();
            let emit_init = Arc::clone(&emit);
            let (yt, br, cf) = last_auth_settings.clone();
            worker_handle.spawn(async move {
                match auth::load_auth_cookies(&yt, &br, &cf).await {
                    Ok(cookies) => {
                        let authenticated = cookies.is_authenticated();
                        client_init.set_auth(cookies);
                        emit_init(UiEvent::AuthUpdated {
                            authenticated,
                            message: None,
                            cookies_file: None,
                        });
                        if authenticated {
                            if let Ok(prof) = client_init.fetch_account_profile().await {
                                auth::save_cached_account_profile(&prof);
                                let url = prof.avatar_url.clone();
                                emit_init(UiEvent::AccountProfileLoaded(Some(prof)));
                                if let Some(u) = url {
                                    cache_account_avatar_bytes(&http_init, &u, &emit_init).await;
                                }
                            }
                            if let Ok(pls) = client_init.browse_library_playlists().await {
                                emit_init(UiEvent::SidebarPlaylistsLoaded(pls));
                            }
                        }
                    }
                    Err(err) => {
                        emit_init(UiEvent::AuthUpdated {
                            authenticated: false,
                            message: Some(err),
                            cookies_file: None,
                        });
                    }
                }
                crate::core::mem::trim_heap_now();
            });
        }

        // Restore saved Spotify session from local disk cache with 0 startup HTTP calls.
        if let Some(sp_session) = spotify_account::load_spotify_session() {
            let connected = sp_session.is_connected();
            let name = sp_session.effective_display_name();
            emit(UiEvent::SpotifyAuthUpdated {
                signed_in: connected,
                user_name: name,
                message: None,
            });
            if !sp_session.cached_library.is_empty() {
                emit(UiEvent::SpotifyLibraryLoaded(Ok(sp_session.cached_library)));
            }
        }

        let thumb_loader = Arc::new(ThumbnailLoader::new(shared_http.clone()));
        let lyrics_fetcher = Arc::new(LyricsFetcher::new(
            shared_http.clone(),
            Some(Arc::clone(&client)),
        ));
        let mut active_play_task: Option<tokio::task::JoinHandle<()>> = None;
        let mut active_lyrics_task: Option<tokio::task::JoinHandle<()>> = None;
        let mut active_romanize_task: Option<tokio::task::JoinHandle<()>> = None;
        let mut active_radio_task: Option<tokio::task::JoinHandle<()>> = None;
        let mut active_prefetch_task: Option<tokio::task::JoinHandle<()>> = None;
        let mut hover_prefetch_task: Option<tokio::task::JoinHandle<()>> = None;
        let mut active_login_task: Option<tokio::task::JoinHandle<()>> = None;
        let mut active_transfer_task: Option<tokio::task::JoinHandle<()>> = None;
        let mut active_suggest_task: Option<tokio::task::JoinHandle<()>> = None;
        let mut active_col_suggest_task: Option<tokio::task::JoinHandle<()>> = None;
        let mut last_play_at: Option<std::time::Instant> = None;

        let (audio_ev_tx, mut audio_ev_rx) = mpsc::unbounded_channel::<AudioEvent>();
        let audio = Arc::new(AudioEngine::spawn(
            worker_handle.clone(),
            shared_http.clone(),
            initial_volume,
            move |ev| {
                let _ = audio_ev_tx.send(ev);
            },
        ));
        audio.set_crossfade_secs(initial_crossfade_secs);
        let auto_vibe = {
            let emit_trig = Arc::clone(&emit);
            let emit_app = Arc::clone(&emit);
            let mon = crate::integrations::auto_vibe::AutoVibeMonitor::new(
                move |trigger| emit_trig(UiEvent::AutoVibeTriggered(trigger)),
                move |app_name| emit_app(UiEvent::AutoVibeActiveApp(app_name)),
            );
            mon.configure(initial_auto_vibe_enabled, initial_auto_vibe_rules);
            mon
        };
        let mut auto_duck = {
            let audio_duck = Arc::clone(&audio);
            let emit_duck = Arc::clone(&emit);
            crate::audio::AutoDuckController::new(initial_duck_cfg, move |factor, active, source| {
                audio_duck.set_duck_factor(factor);
                emit_duck(UiEvent::AutoDuckStatus { active, source });
            })
        };
        type ActivePlaySlot = Arc<RwLock<Option<(String, Option<u32>)>>>;
        let active_play: ActivePlaySlot = Arc::new(RwLock::new(None));

        // Forward audio thread events to UI (and auto-refresh once on HTTP 403)
        {
            let resolver_403 = Arc::clone(&resolver);
            let audio_403 = Arc::clone(&audio);
            let emit_audio = Arc::clone(&emit);
            let handle_403 = worker_handle.clone();
            let active_403 = Arc::clone(&active_play);
            worker_handle.spawn(async move {
                while let Some(ev) = audio_ev_rx.recv().await {
                    match ev {
                        AudioEvent::Position {
                            video_id,
                            elapsed_ms,
                            elapsed_secs,
                            duration_secs,
                            ratio,
                        } => emit_audio(UiEvent::PlaybackPosition {
                            video_id,
                            elapsed_ms,
                            elapsed_secs,
                            duration_secs,
                            ratio,
                        }),
                        AudioEvent::Ended { video_id } => {
                            emit_audio(UiEvent::PlaybackEnded { video_id });
                        }
                        AudioEvent::CrossfadeHandover { video_id } => {
                            emit_audio(UiEvent::PlaybackCrossfadeHandover { video_id });
                        }
                        AudioEvent::Error(msg) => emit_audio(UiEvent::PlaybackError(msg)),
                        AudioEvent::NeedRefresh403 {
                            video_id,
                            attempt,
                            resume_secs,
                        } => {
                            let res = Arc::clone(&resolver_403);
                            let aud = Arc::clone(&audio_403);
                            let em = Arc::clone(&emit_audio);
                            let active_check = Arc::clone(&active_403);
                            let known_dur = active_403
                                .read()
                                .ok()
                                .and_then(|g| g.as_ref().filter(|(id, _)| id == &video_id).and_then(|(_, d)| *d));
                            handle_403.spawn(async move {
                                tokio::time::sleep(std::time::Duration::from_millis(
                                    250 * u64::from(attempt),
                                ))
                                .await;
                                match res.refresh_after_403(&video_id).await {
                                    Ok(stream) => {
                                        if res.prefer_hls() {
                                            em(UiEvent::PreferHlsEnabled);
                                        }
                                        let still_selected = active_check
                                            .read()
                                            .ok()
                                            .and_then(|g| g.as_ref().map(|(id, _)| id == &video_id))
                                            .unwrap_or(false);
                                        if still_selected {
                                            dispatch_resolved_stream(
                                                &aud,
                                                video_id,
                                                stream,
                                                known_dur,
                                                attempt,
                                                resume_secs,
                                                false,
                                            );
                                        }
                                    }
                                    Err(err) => {
                                        let still_selected = active_check
                                            .read()
                                            .ok()
                                            .and_then(|g| g.as_ref().map(|(id, _)| id == &video_id))
                                            .unwrap_or(false);
                                        if still_selected {
                                            em(UiEvent::PlaybackError(err.to_string()));
                                        }
                                    }
                                }
                            });
                        }
                    }
                }
            });
        }

        while let Some(cmd) = rx.recv().await {
            match cmd {
                AppCommand::LoadHome { mood_params } => {
                    let client = Arc::clone(&client);
                    let emit = Arc::clone(&emit);
                    worker_handle.spawn(async move {
                        let res = client
                            .browse_home(mood_params.as_deref())
                            .await
                            .map_err(|e| e.to_string());
                        emit(UiEvent::HomeLoaded(res));
                        crate::core::mem::trim_heap_now();
                    });
                }
                AppCommand::LoadMoreHome { continuation } => {
                    let client = Arc::clone(&client);
                    let emit = Arc::clone(&emit);
                    worker_handle.spawn(async move {
                        let res = client
                            .browse_home_continuation(&continuation)
                            .await
                            .map_err(|e| e.to_string());
                        emit(UiEvent::HomeMoreLoaded(res));
                        crate::core::mem::trim_heap_now();
                    });
                }
                AppCommand::PickPlaylistCover { playlist_id } => {
                    if FILE_PICKER_BUSY.swap(true, Ordering::AcqRel) {
                        continue;
                    }
                    let emit_picker = Arc::clone(&emit);
                    // Run interactive OS file picker on a dedicated short-lived thread so it
                    // never blocks Tokio's single blocking thread or thumbnail decodes.
                    let spawned = std::thread::Builder::new()
                        .name("lyra-file-picker".into())
                        .spawn(move || {
                            let res = pick_and_save_playlist_cover(&playlist_id);
                            FILE_PICKER_BUSY.store(false, Ordering::Release);
                            match res {
                                Ok(true) => emit_picker(UiEvent::PlaylistCoverUpdated {
                                    playlist_id,
                                    notice: "Updated custom playlist cover.".to_string(),
                                }),
                                Ok(false) => {}
                                Err(err) => emit_picker(UiEvent::Notice(format!(
                                    "Could not change playlist photo: {err}"
                                ))),
                            }
                            crate::core::mem::trim_heap_now();
                        });
                    if spawned.is_err() {
                        FILE_PICKER_BUSY.store(false, Ordering::Release);
                        emit(UiEvent::Notice("Could not launch file picker.".to_string()));
                    }
                }
                AppCommand::LoadExplore => {
                    let client = Arc::clone(&client);
                    let emit = Arc::clone(&emit);
                    worker_handle.spawn(async move {
                        let res = client.browse_explore().await.map_err(|e| e.to_string());
                        emit(UiEvent::ExploreLoaded(res));
                        crate::core::mem::trim_heap();
                    });
                }
                AppCommand::LoadLibrary => {
                    let client = Arc::clone(&client);
                    let emit = Arc::clone(&emit);
                    worker_handle.spawn(async move {
                        if !client.is_authenticated() {
                            emit(UiEvent::LibraryLoaded(Err(
                                "Connect YouTube cookies in Settings to view your Library."
                                    .to_string(),
                            )));
                            return;
                        }
                        let res = client.browse_library().await.map_err(|e| e.to_string());
                        emit(UiEvent::LibraryLoaded(res));
                        crate::core::mem::trim_heap_now();
                    });
                }
                AppCommand::Search { query, filter } => {
                    if let Some(prev) = active_suggest_task.take() {
                        prev.abort();
                    }
                    let client = Arc::clone(&client);
                    let emit = Arc::clone(&emit);
                    worker_handle.spawn(async move {
                        let result = client
                            .search(&query, filter)
                            .await
                            .map_err(|e| e.to_string());
                        emit(UiEvent::SearchLoaded { query, result });
                        crate::core::mem::trim_heap_now();
                    });
                }
                AppCommand::RemoteSearch { request_id, query } => {
                    let client = Arc::clone(&client);
                    let emit = Arc::clone(&emit);
                    worker_handle.spawn(async move {
                        let result = client
                            .search(&query, SearchFilter::Songs)
                            .await
                            .map(|page| page.tracks.into_iter().take(20).collect())
                            .map_err(|e| e.to_string());
                        emit(UiEvent::RemoteSearchLoaded {
                            request_id,
                            query,
                            result,
                        });
                        crate::core::mem::trim_heap_now();
                    });
                }
                AppCommand::CancelSearchSuggestions => {
                    if let Some(prev) = active_suggest_task.take() {
                        prev.abort();
                    }
                }
                AppCommand::FetchSearchSuggestions { query } => {
                    if let Some(prev) = active_suggest_task.take() {
                        prev.abort();
                    }
                    let trimmed = query.trim().to_string();
                    if trimmed.is_empty() {
                        continue;
                    }
                    let client = Arc::clone(&client);
                    let emit = Arc::clone(&emit);
                    active_suggest_task = Some(worker_handle.spawn(async move {
                        if let Ok(suggestions) = client.search_suggestions(&trimmed).await {
                            emit(UiEvent::SearchSuggestionsLoaded {
                                query: trimmed,
                                suggestions,
                            });
                        }
                    }));
                }
                AppCommand::OpenCollection { browse_id } => {
                    if let Some(prev) = active_col_suggest_task.take() {
                        prev.abort();
                    }
                    let client = Arc::clone(&client);
                    let emit = Arc::clone(&emit);
                    worker_handle.spawn(async move {
                        let mut res = client
                            .browse_collection_detail(&browse_id)
                            .await
                            .map_err(|e| e.to_string());
                        // Brand-new YouTube Music playlists can take ~400ms to finish indexing
                        // right after `playlist/create`; retry once cleanly if empty or transient error.
                        if browse_id.starts_with("VLPL")
                            && (res.is_err()
                                || res.as_ref().is_ok_and(|d| d.tracks.is_empty()))
                        {
                            tokio::time::sleep(std::time::Duration::from_millis(550)).await;
                            let retry = client
                                .browse_collection_detail(&browse_id)
                                .await
                                .map_err(|e| e.to_string());
                            if retry.is_ok() {
                                res = retry;
                            }
                        }
                        emit(UiEvent::CollectionLoaded(res));
                        crate::core::mem::trim_heap_now();
                    });
                }
                AppCommand::OpenArtist { browse_id } => {
                    let client = Arc::clone(&client);
                    let emit = Arc::clone(&emit);
                    worker_handle.spawn(async move {
                        let res = client
                            .browse_artist(&browse_id)
                            .await
                            .map(Box::new)
                            .map_err(|e| e.to_string());
                        emit(UiEvent::ArtistLoaded(res));
                        crate::core::mem::trim_heap_now();
                    });
                }
                AppCommand::OpenArtistByName { name } => {
                    let client = Arc::clone(&client);
                    let emit = Arc::clone(&emit);
                    worker_handle.spawn(async move {
                        match client.resolve_artist_browse_id(&name).await {
                            Ok(Some(browse_id)) => {
                                let res = client
                                    .browse_artist(&browse_id)
                                    .await
                                    .map(Box::new)
                                    .map_err(|e| e.to_string());
                                emit(UiEvent::ArtistLoaded(res));
                            }
                            Ok(None) => {
                                emit(UiEvent::ArtistLoaded(Err(format!(
                                    "Could not find an artist page for \"{name}\"."
                                ))));
                            }
                            Err(err) => {
                                emit(UiEvent::ArtistLoaded(Err(err.to_string())));
                            }
                        }
                        crate::core::mem::trim_heap_now();
                    });
                }
                AppCommand::SetArtistSubscribed {
                    channel_id,
                    subscribe,
                } => {
                    let client = Arc::clone(&client);
                    let emit = Arc::clone(&emit);
                    worker_handle.spawn(async move {
                        let err = if client.is_authenticated() {
                            client
                                .set_artist_subscribed(&channel_id, subscribe)
                                .await
                                .err()
                                .map(|e| e.to_string())
                        } else {
                            Some("Sign in to YouTube Music to subscribe to artists.".to_string())
                        };
                        emit(UiEvent::ArtistSubscribeUpdated {
                            channel_id,
                            subscribed: subscribe,
                            error: err,
                        });
                    });
                }
                AppCommand::LoadCollectionSuggestions {
                    browse_id,
                    seed_ids,
                    exclude_ids,
                } => {
                    if let Some(prev) = active_col_suggest_task.take() {
                        prev.abort();
                    }
                    let client = Arc::clone(&client);
                    let emit = Arc::clone(&emit);
                    active_col_suggest_task = Some(worker_handle.spawn(async move {
                        let tracks = fetch_randomized_playlist_suggestions(
                            &client,
                            seed_ids,
                            &exclude_ids,
                            crate::ui::state::COLLECTION_SUGGESTIONS_LIMIT,
                        )
                        .await;
                        emit(UiEvent::CollectionSuggestionsLoaded { browse_id, tracks });
                        crate::core::mem::trim_heap_now();
                    }));
                }
                AppCommand::PlayCollectionNow { browse_id, shuffle } => {
                    let client = Arc::clone(&client);
                    let emit = Arc::clone(&emit);
                    worker_handle.spawn(async move {
                        let tracks = client
                            .browse_collection(&browse_id)
                            .await
                            .map_err(|e| e.to_string());
                        emit(UiEvent::CollectionPlayNowLoaded { tracks, shuffle });
                        crate::core::mem::trim_heap_now();
                    });
                }
                AppCommand::QueueCollection {
                    browse_id,
                    play_next,
                } => {
                    let client = Arc::clone(&client);
                    let emit = Arc::clone(&emit);
                    worker_handle.spawn(async move {
                        let tracks = client
                            .browse_collection(&browse_id)
                            .await
                            .map_err(|e| e.to_string());
                        emit(UiEvent::CollectionQueueLoaded { tracks, play_next });
                        crate::core::mem::trim_heap_now();
                    });
                }
                AppCommand::AddTrackToPlaylist {
                    playlist_id,
                    playlist_title,
                    video_id,
                    track_title,
                } => {
                    let client = Arc::clone(&client);
                    let emit = Arc::clone(&emit);
                    worker_handle.spawn(async move {
                        let msg = match client.add_playlist_videos(&playlist_id, &[video_id]).await {
                            Ok(()) => format!("Added \"{track_title}\" to {playlist_title}."),
                            Err(err) => format!("Could not add to {playlist_title}: {err}"),
                        };
                        emit(UiEvent::Notice(msg));
                        crate::core::mem::trim_heap();
                    });
                }
                AppCommand::CreatePlaylistWithTrack {
                    title,
                    video_id,
                    track_title,
                    thumbnail_url,
                } => {
                    let client = Arc::clone(&client);
                    let emit = Arc::clone(&emit);
                    worker_handle.spawn(async move {
                        match client
                            .create_playlist(&title, "", "PRIVATE", &[video_id])
                            .await
                        {
                            Ok(new_pl_id) => {
                                let browse_id = if new_pl_id.starts_with("VL") {
                                    new_pl_id
                                } else {
                                    format!("VL{new_pl_id}")
                                };
                                let card = crate::innertube::ShelfCard {
                                    id: browse_id,
                                    is_video: false,
                                    title: title.clone(),
                                    subtitle: "Playlist • 1 song".to_string(),
                                    thumbnail_url,
                                };
                                emit(UiEvent::PlaylistCreated {
                                    card,
                                    notice: format!(
                                        "Created playlist \"{title}\" with \"{track_title}\"."
                                    ),
                                });
                            }
                            Err(err) => {
                                emit(UiEvent::Notice(format!(
                                    "Could not create playlist: {err}"
                                )));
                            }
                        }
                        crate::core::mem::trim_heap_now();
                    });
                }
                AppCommand::RemoveTrackFromPlaylist {
                    playlist_id,
                    video_id,
                    set_video_id,
                    track_title,
                } => {
                    let client = Arc::clone(&client);
                    let emit = Arc::clone(&emit);
                    worker_handle.spawn(async move {
                        let msg = match client
                            .remove_playlist_video(&playlist_id, &video_id, &set_video_id)
                            .await
                        {
                            Ok(()) => format!("Removed \"{track_title}\" from playlist."),
                            Err(err) => format!("Could not remove from playlist: {err}"),
                        };
                        emit(UiEvent::Notice(msg));
                        crate::core::mem::trim_heap();
                    });
                }
                AppCommand::DeletePlaylist { playlist_id, title } => {
                    let client = Arc::clone(&client);
                    let emit = Arc::clone(&emit);
                    worker_handle.spawn(async move {
                        match client.delete_playlist(&playlist_id).await {
                            Ok(()) => {
                                delete_custom_playlist_cover(&playlist_id);
                                emit(UiEvent::PlaylistDeleted {
                                    playlist_id,
                                    notice: format!("Deleted playlist \"{title}\"."),
                                });
                            }
                            Err(err) => emit(UiEvent::Notice(format!(
                                "Could not delete playlist \"{title}\": {err}"
                            ))),
                        }
                        crate::core::mem::trim_heap_now();
                    });
                }
                AppCommand::RenamePlaylist {
                    playlist_id,
                    new_title,
                } => {
                    let client = Arc::clone(&client);
                    let emit = Arc::clone(&emit);
                    worker_handle.spawn(async move {
                        let clean = new_title.trim().to_string();
                        match client.rename_playlist(&playlist_id, &clean).await {
                            Ok(()) => emit(UiEvent::PlaylistRenamed {
                                playlist_id,
                                new_title: clean.clone(),
                                notice: format!("Renamed playlist to \"{clean}\"."),
                            }),
                            Err(err) => emit(UiEvent::Notice(format!(
                                "Could not rename playlist: {err}"
                            ))),
                        }
                        crate::core::mem::trim_heap();
                    });
                }
                AppCommand::LoadLyrics { track } => {
                    if let Some(prev) = active_lyrics_task.take() {
                        prev.abort();
                    }
                    let lyrics = Arc::clone(&lyrics_fetcher);
                    let emit_lyrics = Arc::clone(&emit);
                    active_lyrics_task = Some(worker_handle.spawn(async move {
                        // Brief debounce skips lyrics network/JSON churn when user spams Next.
                        tokio::time::sleep(std::time::Duration::from_millis(120)).await;
                        let state = lyrics.fetch(&track).await;
                        emit_lyrics(UiEvent::LyricsLoaded {
                            video_id: track.video_id,
                            state,
                        });
                        crate::core::mem::trim_heap_now();
                    }));
                }
                AppCommand::CancelLyrics => {
                    if let Some(prev) = active_lyrics_task.take() {
                        prev.abort();
                    }
                    if let Some(prev) = active_romanize_task.take() {
                        prev.abort();
                    }
                }
                AppCommand::RomanizeLyrics { video_id, lines } => {
                    if let Some(prev) = active_romanize_task.take() {
                        prev.abort();
                    }
                    let http = shared_http.clone();
                    let emit = Arc::clone(&emit);
                    active_romanize_task = Some(worker_handle.spawn(async move {
                        let rom = crate::lyrics::romanize::romanize_lines(&http, &lines).await;
                        emit(UiEvent::LyricsRomanized {
                            video_id,
                            lines: rom,
                        });
                        crate::core::mem::trim_heap();
                    }));
                }
                AppCommand::SaveStartupHome(feed) => {
                    worker_handle.spawn(async move {
                        let _ = tokio::task::spawn_blocking(move || {
                            StartupCache::save_home(&feed);
                        })
                        .await;
                        crate::core::mem::trim_heap();
                    });
                }
                AppCommand::SaveStartupPlaylists(playlists) => {
                    worker_handle.spawn(async move {
                        let _ = tokio::task::spawn_blocking(move || {
                            StartupCache::save_playlists(&playlists);
                        })
                        .await;
                        crate::core::mem::trim_heap();
                    });
                }
                AppCommand::SetTrackDisliked { video_id, disliked } => {
                    let client = Arc::clone(&client);
                    worker_handle.spawn(async move {
                        let _ = client.set_track_disliked(&video_id, disliked).await;
                    });
                }
                AppCommand::CopyToClipboard { text, label } => {
                    let emit = Arc::clone(&emit);
                    worker_handle.spawn(async move {
                        let ok = tokio::task::spawn_blocking(move || copy_text_to_clipboard(&text))
                            .await
                            .unwrap_or(false);
                        if ok {
                            emit(UiEvent::Notice(format!("Copied {label} to clipboard.")));
                        } else {
                            emit(UiEvent::Notice(format!("Clipboard unavailable ({label}).")));
                        }
                    });
                }
                AppCommand::FetchThumb { url, kind } => {
                    let loader = Arc::clone(&thumb_loader);
                    let emit = Arc::clone(&emit);
                    worker_handle.spawn(async move {
                        if let Some(thumb) = loader.fetch(url.clone(), kind).await {
                            emit(UiEvent::ThumbLoaded { url, kind, thumb });
                        } else {
                            emit(UiEvent::ThumbFailed { url, kind });
                        }
                    });
                }
                AppCommand::SaveSession(session) => {
                    worker_handle.spawn(async move {
                        let _ = tokio::task::spawn_blocking(move || {
                            SavedSession::save_or_clear(session.as_ref());
                        })
                        .await;
                    });
                }
                AppCommand::PlayTrack { track } => {
                    auto_duck.set_playing(true);
                    let start_at_secs = 0.0f32;
                    let rapid_switch = last_play_at
                        .is_some_and(|t| t.elapsed() < std::time::Duration::from_millis(90));
                    last_play_at = Some(std::time::Instant::now());

                    if let Ok(mut guard) = active_play.write() {
                        *guard = Some((track.video_id.clone(), track.duration_secs));
                    }
                    // Abort in-flight tasks from previous clicks so rapid track-switching
                    // never piles up concurrent JSON/HTTP allocations on the heap.
                    if let Some(prev) = active_play_task.take() {
                        prev.abort();
                    }
                    if let Some(prev) = active_lyrics_task.take() {
                        prev.abort();
                    }
                    if let Some(prev) = active_romanize_task.take() {
                        prev.abort();
                    }
                    if let Some(prev) = active_prefetch_task.take() {
                        prev.abort();
                    }
                    if let Some(prev) = hover_prefetch_task.take() {
                        prev.abort();
                    }
                    // Immediately silence & abort the previous track while resolving the new one.
                    audio.send(AudioCommand::Stop);

                    // Play immediately from local offline file when available (0 network I/O).
                    if let Some(local_path) = downloader.local_file_for(&track.video_id) {
                        audio.send(AudioCommand::PlayFile {
                            video_id: track.video_id,
                            path: local_path,
                            duration_secs: track.duration_secs,
                            start_at_secs,
                            crossfade_in: false,
                        });
                        continue;
                    }

                    let resolver = Arc::clone(&resolver);
                    let audio = Arc::clone(&audio);
                    let emit = Arc::clone(&emit);
                    let active_check = Arc::clone(&active_play);
                    active_play_task = Some(worker_handle.spawn(async move {
                        // Normal clicks resolve with 0 ms delay; only key-repeat spam (< 90 ms)
                        // coalesces briefly so aborted repeats skip /player JSON allocations.
                        if rapid_switch {
                            tokio::time::sleep(std::time::Duration::from_millis(30)).await;
                        }
                        match resolver.resolve(&track.video_id).await {
                            Ok(stream) => {
                                let still_selected = active_check
                                    .read()
                                    .ok()
                                    .and_then(|g| g.as_ref().map(|(id, _)| id == &track.video_id))
                                    .unwrap_or(false);
                                if still_selected {
                                    dispatch_resolved_stream(
                                        &audio,
                                        track.video_id,
                                        stream,
                                        track.duration_secs,
                                        0,
                                        start_at_secs,
                                        false,
                                    );
                                }
                            }
                            Err(err) => {
                                let still_selected = active_check
                                    .read()
                                    .ok()
                                    .and_then(|g| g.as_ref().map(|(id, _)| id == &track.video_id))
                                    .unwrap_or(false);
                                if still_selected {
                                    emit(UiEvent::PlaybackError(err.to_string()));
                                }
                            }
                        }
                        crate::core::mem::trim_heap();
                        tokio::time::sleep(std::time::Duration::from_millis(450)).await;
                        crate::core::mem::trim_heap_now();
                    }));
                }
                AppCommand::PlayTrackCrossfade { track } => {
                    auto_duck.set_playing(true);
                    last_play_at = Some(std::time::Instant::now());

                    if let Ok(mut guard) = active_play.write() {
                        *guard = Some((track.video_id.clone(), track.duration_secs));
                    }
                    if let Some(prev) = active_play_task.take() {
                        prev.abort();
                    }
                    if let Some(prev) = active_lyrics_task.take() {
                        prev.abort();
                    }
                    if let Some(prev) = active_romanize_task.take() {
                        prev.abort();
                    }
                    if let Some(prev) = active_prefetch_task.take() {
                        prev.abort();
                    }
                    if let Some(prev) = hover_prefetch_task.take() {
                        prev.abort();
                    }
                    // Intentionally do NOT send AudioCommand::Stop: the outgoing track's bounded
                    // fade-out tail continues playing seamlessly in the audio callback while
                    // this track fades in.
                    if let Some(local_path) = downloader.local_file_for(&track.video_id) {
                        audio.send(AudioCommand::PlayFile {
                            video_id: track.video_id,
                            path: local_path,
                            duration_secs: track.duration_secs,
                            start_at_secs: 0.0,
                            crossfade_in: true,
                        });
                        continue;
                    }

                    let resolver = Arc::clone(&resolver);
                    let audio = Arc::clone(&audio);
                    let emit = Arc::clone(&emit);
                    let active_check = Arc::clone(&active_play);
                    active_play_task = Some(worker_handle.spawn(async move {
                        match resolver.resolve(&track.video_id).await {
                            Ok(stream) => {
                                let still_selected = active_check
                                    .read()
                                    .ok()
                                    .and_then(|g| g.as_ref().map(|(id, _)| id == &track.video_id))
                                    .unwrap_or(false);
                                if still_selected {
                                    dispatch_resolved_stream(
                                        &audio,
                                        track.video_id,
                                        stream,
                                        track.duration_secs,
                                        0,
                                        0.0,
                                        true,
                                    );
                                }
                            }
                            Err(err) => {
                                let still_selected = active_check
                                    .read()
                                    .ok()
                                    .and_then(|g| g.as_ref().map(|(id, _)| id == &track.video_id))
                                    .unwrap_or(false);
                                if still_selected {
                                    emit(UiEvent::PlaybackError(err.to_string()));
                                }
                            }
                        }
                        crate::core::mem::trim_heap();
                        tokio::time::sleep(std::time::Duration::from_millis(450)).await;
                        crate::core::mem::trim_heap_now();
                    }));
                }
                AppCommand::PlayTrackAt {
                    track,
                    start_at_secs,
                } => {
                    auto_duck.set_playing(true);
                    last_play_at = Some(std::time::Instant::now());

                    if let Ok(mut guard) = active_play.write() {
                        *guard = Some((track.video_id.clone(), track.duration_secs));
                    }
                    if let Some(prev) = active_play_task.take() {
                        prev.abort();
                    }
                    if let Some(prev) = active_lyrics_task.take() {
                        prev.abort();
                    }
                    if let Some(prev) = active_romanize_task.take() {
                        prev.abort();
                    }
                    if let Some(prev) = active_prefetch_task.take() {
                        prev.abort();
                    }
                    if let Some(prev) = hover_prefetch_task.take() {
                        prev.abort();
                    }
                    audio.send(AudioCommand::Stop);

                    if let Some(local_path) = downloader.local_file_for(&track.video_id) {
                        audio.send(AudioCommand::PlayFile {
                            video_id: track.video_id,
                            path: local_path,
                            duration_secs: track.duration_secs,
                            start_at_secs,
                            crossfade_in: false,
                        });
                        continue;
                    }

                    let resolver = Arc::clone(&resolver);
                    let audio = Arc::clone(&audio);
                    let emit = Arc::clone(&emit);
                    let active_check = Arc::clone(&active_play);
                    active_play_task = Some(worker_handle.spawn(async move {
                        match resolver.resolve(&track.video_id).await {
                            Ok(stream) => {
                                let still_selected = active_check
                                    .read()
                                    .ok()
                                    .and_then(|g| g.as_ref().map(|(id, _)| id == &track.video_id))
                                    .unwrap_or(false);
                                if still_selected {
                                    dispatch_resolved_stream(
                                        &audio,
                                        track.video_id,
                                        stream,
                                        track.duration_secs,
                                        0,
                                        start_at_secs,
                                        false,
                                    );
                                }
                            }
                            Err(err) => {
                                let still_selected = active_check
                                    .read()
                                    .ok()
                                    .and_then(|g| g.as_ref().map(|(id, _)| id == &track.video_id))
                                    .unwrap_or(false);
                                if still_selected {
                                    emit(UiEvent::PlaybackError(err.to_string()));
                                }
                            }
                        }
                        crate::core::mem::trim_heap();
                        tokio::time::sleep(std::time::Duration::from_millis(450)).await;
                        crate::core::mem::trim_heap_now();
                    }));
                }
                AppCommand::LoadAutoplayRadio { seed_video_id } => {
                    if let Some(prev) = active_radio_task.take() {
                        prev.abort();
                    }
                    let client = Arc::clone(&client);
                    let emit = Arc::clone(&emit);
                    active_radio_task = Some(worker_handle.spawn(async move {
                        // Stagger behind track resolve + lyrics so playing a song does not
                        // build 4 concurrent serde_json::Value DOM trees at once.
                        tokio::time::sleep(std::time::Duration::from_millis(2200)).await;
                        if let Ok(tracks) = client.radio(&seed_video_id).await
                            && !tracks.is_empty()
                        {
                            emit(UiEvent::AutoplayLoaded {
                                seed_video_id,
                                tracks,
                                replace_upcoming: false,
                                vibe: String::new(),
                            });
                        }
                        crate::core::mem::trim_heap_now();
                    }));
                }
                AppCommand::SteerAutoplayVibe {
                    seed_video_id,
                    seed_title,
                    seed_artist,
                    vibe,
                    replace_upcoming,
                } => {
                    if let Some(prev) = active_radio_task.take() {
                        prev.abort();
                    }
                    let client = Arc::clone(&client);
                    let emit = Arc::clone(&emit);
                    active_radio_task = Some(worker_handle.spawn(async move {
                        if !replace_upcoming {
                            tokio::time::sleep(std::time::Duration::from_millis(1600)).await;
                        }
                        match client
                            .radio_with_vibe(&seed_video_id, &seed_title, &seed_artist, &vibe)
                            .await
                        {
                            Ok(tracks) if !tracks.is_empty() => {
                                emit(UiEvent::AutoplayLoaded {
                                    seed_video_id,
                                    tracks,
                                    replace_upcoming,
                                    vibe,
                                });
                            }
                            Ok(_) if replace_upcoming => {
                                emit(UiEvent::Notice(
                                    "Could not find matching vibe tracks right now.".to_string(),
                                ));
                            }
                            Err(err) if replace_upcoming => {
                                emit(UiEvent::Notice(format!("Vibe steering failed: {err}")));
                            }
                            _ => {}
                        }
                        crate::core::mem::trim_heap_now();
                    }));
                }
                AppCommand::SetTrackLiked { video_id, liked } => {
                    let client = Arc::clone(&client);
                    worker_handle.spawn(async move {
                        if client.is_authenticated()
                            && let Err(err) = client.set_track_liked(&video_id, liked).await
                        {
                            eprintln!("[lyra-auth] failed to sync like state: {err}");
                        }
                    });
                }
                AppCommand::DownloadTrack { track } => {
                    if !downloader.enqueue(track) {
                        emit(UiEvent::DownloadStatus(
                            "Track is already saved offline or queued.".to_string(),
                        ));
                    }
                }
                AppCommand::RemoveDownload { video_id } => {
                    match downloader.remove(&video_id) {
                        Ok(updated) => {
                            emit(UiEvent::DownloadsUpdated(updated));
                            emit(UiEvent::DownloadStatus(String::new()));
                        }
                        Err(err) => emit(UiEvent::DownloadStatus(err)),
                    }
                }
                AppCommand::RefreshAuth => {
                    let client = Arc::clone(&client);
                    let http = shared_http.clone();
                    let emit = Arc::clone(&emit);
                    let (yt, br, cf) = last_auth_settings.clone();
                    worker_handle.spawn(async move {
                        match auth::load_auth_cookies(&yt, &br, &cf).await {
                            Ok(cookies) => {
                                let authenticated = cookies.is_authenticated();
                                client.set_auth(cookies);
                                emit(UiEvent::AuthUpdated {
                                    authenticated,
                                    message: Some(if authenticated {
                                        "Connected to your YouTube Music account.".to_string()
                                    } else {
                                        "Signed out (browsing without an account).".to_string()
                                    }),
                                    cookies_file: None,
                                });
                                if authenticated {
                                    if let Ok(prof) = client.fetch_account_profile().await {
                                        auth::save_cached_account_profile(&prof);
                                        let url = prof.avatar_url.clone();
                                        emit(UiEvent::AccountProfileLoaded(Some(prof)));
                                        if let Some(u) = url {
                                            cache_account_avatar_bytes(&http, &u, &emit).await;
                                        }
                                    }
                                    let home = client
                                        .browse_home(None)
                                        .await
                                        .map_err(|e| e.to_string());
                                    emit(UiEvent::HomeLoaded(home));
                                    if let Ok(pls) = client.browse_library_playlists().await {
                                        emit(UiEvent::SidebarPlaylistsLoaded(pls));
                                    }
                                } else {
                                    emit(UiEvent::AccountProfileLoaded(None));
                                }
                            }
                            Err(err) => {
                                client.set_auth(auth::AuthCookies::default());
                                emit(UiEvent::AccountProfileLoaded(None));
                                emit(UiEvent::AuthUpdated {
                                    authenticated: false,
                                    message: Some(err),
                                    cookies_file: None,
                                });
                            }
                        }
                        crate::core::mem::trim_heap_now();
                    });
                }
                AppCommand::StartGoogleLogin => {
                    if let Some(prev) = active_login_task.take() {
                        prev.abort();
                    }
                    let client = Arc::clone(&client);
                    let http = shared_http.clone();
                    let resolver = Arc::clone(&resolver);
                    let downloader = Arc::clone(&downloader);
                    let emit = Arc::clone(&emit);
                    let yt_path = last_auth_settings.0.clone();
                    active_login_task = Some(worker_handle.spawn(async move {
                        match auth::login_with_google_webview().await {
                            Ok((cookie_path, cookies)) => {
                                let path_str = cookie_path.to_string_lossy().to_string();
                                client.set_auth(cookies);
                                resolver.update_settings(
                                    yt_path.clone(),
                                    String::new(),
                                    path_str.clone(),
                                );
                                downloader.update_settings(
                                    yt_path,
                                    String::new(),
                                    path_str.clone(),
                                );
                                emit(UiEvent::AuthUpdated {
                                    authenticated: true,
                                    message: Some("Signed in with Google.".to_string()),
                                    cookies_file: Some(path_str),
                                });
                                if let Ok(prof) = client.fetch_account_profile().await {
                                    auth::save_cached_account_profile(&prof);
                                    let url = prof.avatar_url.clone();
                                    emit(UiEvent::AccountProfileLoaded(Some(prof)));
                                    if let Some(u) = url {
                                        cache_account_avatar_bytes(&http, &u, &emit).await;
                                    }
                                }
                                let home = client
                                    .browse_home(None)
                                    .await
                                    .map_err(|e| e.to_string());
                                emit(UiEvent::HomeLoaded(home));
                                if let Ok(pls) = client.browse_library_playlists().await {
                                    emit(UiEvent::SidebarPlaylistsLoaded(pls));
                                }
                            }
                            Err(err) => {
                                emit(UiEvent::AuthUpdated {
                                    authenticated: client.is_authenticated(),
                                    message: Some(err),
                                    cookies_file: None,
                                });
                            }
                        }
                        crate::core::mem::trim_heap_now();
                    }));
                }
                AppCommand::SaveCookieInput {
                    raw_cookie_or_path,
                    browser,
                } => {
                    let client = Arc::clone(&client);
                    let http = shared_http.clone();
                    let resolver = Arc::clone(&resolver);
                    let downloader = Arc::clone(&downloader);
                    let emit = Arc::clone(&emit);
                    let yt_path = last_auth_settings.0.clone();
                    worker_handle.spawn(async move {
                        let raw = raw_cookie_or_path.trim();
                        let br = browser.trim();
                        let looks_like_inline_cookie = !raw.is_empty()
                            && !std::path::Path::new(raw).is_file()
                            && (raw.contains('=') || raw.contains('\t'));

                        let result = if looks_like_inline_cookie {
                            auth::save_pasted_cookie_input(raw).map(|(p, c)| {
                                (Some(p.to_string_lossy().to_string()), c)
                            })
                        } else {
                            auth::load_auth_cookies(&yt_path, br, raw)
                                .await
                                .map(|c| (Some(raw.to_string()), c))
                        };

                        match result {
                            Ok((saved_file, cookies)) => {
                                let authenticated = cookies.is_authenticated();
                                client.set_auth(cookies);
                                let cf_val = saved_file.clone().unwrap_or_default();
                                resolver.update_settings(
                                    yt_path.clone(),
                                    br.to_string(),
                                    cf_val.clone(),
                                );
                                downloader.update_settings(yt_path, br.to_string(), cf_val);
                                emit(UiEvent::AuthUpdated {
                                    authenticated,
                                    message: Some(if authenticated {
                                        "Connected to your YouTube Music account.".to_string()
                                    } else {
                                        "Cookies cleared (browsing signed out).".to_string()
                                    }),
                                    cookies_file: saved_file,
                                });
                                if authenticated {
                                    if let Ok(prof) = client.fetch_account_profile().await {
                                        auth::save_cached_account_profile(&prof);
                                        let url = prof.avatar_url.clone();
                                        emit(UiEvent::AccountProfileLoaded(Some(prof)));
                                        if let Some(u) = url {
                                            cache_account_avatar_bytes(&http, &u, &emit).await;
                                        }
                                    }
                                    let home = client
                                        .browse_home(None)
                                        .await
                                        .map_err(|e| e.to_string());
                                    emit(UiEvent::HomeLoaded(home));
                                    if let Ok(pls) = client.browse_library_playlists().await {
                                        emit(UiEvent::SidebarPlaylistsLoaded(pls));
                                    }
                                } else {
                                    emit(UiEvent::AccountProfileLoaded(None));
                                }
                            }
                            Err(err) => {
                                emit(UiEvent::AuthUpdated {
                                    authenticated: client.is_authenticated(),
                                    message: Some(err),
                                    cookies_file: None,
                                });
                            }
                        }
                        crate::core::mem::trim_heap();
                    });
                }
                AppCommand::SignOutAccount => {
                    if let Some(prev) = active_login_task.take() {
                        prev.abort();
                    }
                    auth::clear_saved_auth_files();
                    client.set_auth(auth::AuthCookies::default());
                    client.set_page_id(String::new());
                    last_auth_settings.1.clear();
                    last_auth_settings.2.clear();
                    resolver.update_settings(
                        last_auth_settings.0.clone(),
                        String::new(),
                        String::new(),
                    );
                    downloader.update_settings(
                        last_auth_settings.0.clone(),
                        String::new(),
                        String::new(),
                    );
                    emit(UiEvent::AccountProfileLoaded(None));
                    emit(UiEvent::AuthUpdated {
                        authenticated: false,
                        message: Some("Signed out of Google / YouTube Music.".to_string()),
                        cookies_file: Some(String::new()),
                    });
                    let client_home = Arc::clone(&client);
                    let emit_home = Arc::clone(&emit);
                    worker_handle.spawn(async move {
                        let home = client_home
                            .browse_home(None)
                            .await
                            .map_err(|e| e.to_string());
                        emit_home(UiEvent::HomeLoaded(home));
                        crate::core::mem::trim_heap();
                    });
                }
                AppCommand::SelectAccountChannel { page_id } => {
                    client.set_page_id(page_id);
                    let client = Arc::clone(&client);
                    let http = shared_http.clone();
                    let emit = Arc::clone(&emit);
                    worker_handle.spawn(async move {
                        if let Ok(prof) = client.fetch_account_profile().await {
                            auth::save_cached_account_profile(&prof);
                            let url = prof.avatar_url.clone();
                            emit(UiEvent::AccountProfileLoaded(Some(prof)));
                            if let Some(u) = url {
                                cache_account_avatar_bytes(&http, &u, &emit).await;
                            }
                        }
                        let home = client
                            .browse_home(None)
                            .await
                            .map_err(|e| e.to_string());
                        emit(UiEvent::HomeLoaded(home));
                        if let Ok(pls) = client.browse_library_playlists().await {
                            emit(UiEvent::SidebarPlaylistsLoaded(pls));
                        }
                        crate::core::mem::trim_heap_now();
                    });
                }
                AppCommand::ConnectSpotifySpDc { sp_dc } => {
                    if let Some(prev) = active_login_task.take() {
                        prev.abort();
                    }
                    let http = shared_http.clone();
                    let emit = Arc::clone(&emit);
                    active_login_task = Some(worker_handle.spawn(async move {
                        match spotify_account::connect_spotify_with_sp_dc(&http, &sp_dc).await {
                            Ok(session) => {
                                let name = session.effective_display_name();
                                emit(UiEvent::SpotifyAuthUpdated {
                                    signed_in: true,
                                    user_name: name,
                                    message: Some("Signed in to Spotify via sp_dc cookie.".to_string()),
                                });
                                let lib =
                                    spotify_account::fetch_spotify_library(&http, &session).await;
                                emit(UiEvent::SpotifyLibraryLoaded(lib));
                            }
                            Err(err) => {
                                emit(UiEvent::SpotifyAuthUpdated {
                                    signed_in: false,
                                    user_name: String::new(),
                                    message: Some(err),
                                });
                            }
                        }
                        crate::core::mem::trim_heap_now();
                    }));
                }
                AppCommand::StartSpotifyLogin => {
                    if let Some(prev) = active_login_task.take() {
                        prev.abort();
                    }
                    let http = shared_http.clone();
                    let emit = Arc::clone(&emit);
                    active_login_task = Some(worker_handle.spawn(async move {
                        match spotify_account::login_with_spotify_webview(&http).await {
                            Ok(session) => {
                                let name = session.effective_display_name();
                                emit(UiEvent::SpotifyAuthUpdated {
                                    signed_in: true,
                                    user_name: name,
                                    message: Some("Signed in to Spotify.".to_string()),
                                });
                                let lib =
                                    spotify_account::fetch_spotify_library(&http, &session).await;
                                emit(UiEvent::SpotifyLibraryLoaded(lib));
                            }
                            Err(err) => {
                                emit(UiEvent::SpotifyAuthUpdated {
                                    signed_in: false,
                                    user_name: String::new(),
                                    message: Some(err),
                                });
                            }
                        }
                        crate::core::mem::trim_heap_now();
                    }));
                }
                AppCommand::SignOutSpotify => {
                    spotify_account::clear_spotify_session();
                    emit(UiEvent::SpotifyAuthUpdated {
                        signed_in: false,
                        user_name: String::new(),
                        message: Some("Signed out of Spotify.".to_string()),
                    });
                }
                AppCommand::RefreshSpotifyLibrary => {
                    if let Some(prev) = active_login_task.take() {
                        prev.abort();
                    }
                    let http = shared_http.clone();
                    let emit = Arc::clone(&emit);
                    active_login_task = Some(worker_handle.spawn(async move {
                        match spotify_account::refresh_spotify_library(&http).await {
                            Ok((session, list)) => {
                                let count = list.len();
                                emit(UiEvent::SpotifyAuthUpdated {
                                    signed_in: true,
                                    user_name: session.effective_display_name(),
                                    message: Some(format!(
                                        "Synced {count} Spotify playlists and Liked Songs."
                                    )),
                                });
                                emit(UiEvent::SpotifyLibraryLoaded(Ok(list)));
                            }
                            Err(err) => {
                                let existing_name = spotify_account::load_spotify_session()
                                    .map(|s| s.effective_display_name())
                                    .unwrap_or_default();
                                emit(UiEvent::SpotifyAuthUpdated {
                                    signed_in: !existing_name.is_empty(),
                                    user_name: existing_name,
                                    message: Some(err),
                                });
                            }
                        }
                        crate::core::mem::trim_heap_now();
                    }));
                }
                AppCommand::SearchTransferCustomCandidate {
                    row_index,
                    source,
                    query,
                } => {
                    let client = Arc::clone(&client);
                    let emit = Arc::clone(&emit);
                    worker_handle.spawn(async move {
                        let candidates = custom_search_for_source(&client, &source, &query).await;
                        emit(UiEvent::TransferCustomCandidatesLoaded {
                            row_index,
                            candidates,
                        });
                        crate::core::mem::trim_heap();
                    });
                }
                AppCommand::StartPlaylistTransfer { input } => {
                    if let Some(prev) = active_transfer_task.take() {
                        prev.abort();
                    }
                    let http = shared_http.clone();
                    let client = Arc::clone(&client);
                    let emit = Arc::clone(&emit);
                    active_transfer_task = Some(worker_handle.spawn(async move {
                        let emit_prog = Arc::clone(&emit);
                        let res = run_playlist_lookup_and_match(
                            &http,
                            &client,
                            &input,
                            move |done, total, title, current_song| {
                                emit_prog(UiEvent::TransferProgress {
                                    done,
                                    total,
                                    title,
                                    current_song,
                                });
                            },
                        )
                        .await;
                        emit(UiEvent::TransferReady(res));
                        crate::core::mem::trim_heap();
                    }));
                }
                AppCommand::CancelPlaylistTransfer => {
                    if let Some(prev) = active_transfer_task.take() {
                        prev.abort();
                    }
                    emit(UiEvent::TransferReady(Err(
                        "Playlist matching canceled.".to_string(),
                    )));
                    crate::core::mem::trim_heap();
                }
                AppCommand::CommitPlaylistTransfer {
                    title,
                    destination,
                    video_ids,
                } => {
                    let client = Arc::clone(&client);
                    let emit = Arc::clone(&emit);
                    worker_handle.spawn(async move {
                        if video_ids.is_empty() {
                            emit(UiEvent::TransferCommitted(Err(
                                "No matched songs selected to import.".to_string(),
                            )));
                            return;
                        }
                        if destination == "liked" {
                            if !client.is_authenticated() {
                                emit(UiEvent::TransferCommitted(Err(
                                    "Sign in with Google first to add songs to Liked Music."
                                        .to_string(),
                                )));
                                return;
                            }
                            let mut liked_ok = 0usize;
                            for vid in &video_ids {
                                if client.set_track_liked(vid, true).await.is_ok() {
                                    liked_ok += 1;
                                }
                                tokio::time::sleep(std::time::Duration::from_millis(80)).await;
                            }
                            emit(UiEvent::TransferCommitted(Ok(TransferCommitOutcome {
                                message: format!(
                                    "Added {liked_ok} songs to your YouTube Music Liked Music."
                                ),
                                playlist_id: None,
                                playlist_title: "Liked Music".to_string(),
                                track_count: liked_ok,
                            })));
                            let lib = client.browse_library().await.map_err(|e| e.to_string());
                            emit(UiEvent::LibraryLoaded(lib));
                        } else {
                            let desc = "Imported via Lyra";
                            match client
                                .create_playlist(&title, desc, "PRIVATE", &video_ids)
                                .await
                            {
                                Ok(pl_id) => {
                                    let clean_title = title.trim().to_string();
                                    emit(UiEvent::TransferCommitted(Ok(TransferCommitOutcome {
                                        message: format!(
                                            "Created private YouTube Music playlist \"{clean_title}\" with {} songs.",
                                            video_ids.len()
                                        ),
                                        playlist_id: Some(pl_id),
                                        playlist_title: clean_title,
                                        track_count: video_ids.len(),
                                    })));
                                    // Brief delay lets YouTube Music index the newly created playlist
                                    // before refreshing Sidebar and Library in the background.
                                    tokio::time::sleep(std::time::Duration::from_millis(500)).await;
                                    if let Ok(pls) = client.browse_library_playlists().await {
                                        emit(UiEvent::SidebarPlaylistsLoaded(pls));
                                    }
                                    let lib =
                                        client.browse_library().await.map_err(|e| e.to_string());
                                    emit(UiEvent::LibraryLoaded(lib));
                                }
                                Err(err) => emit(UiEvent::TransferCommitted(Err(err.to_string()))),
                            }
                        }
                        crate::core::mem::trim_heap();
                    });
                }
                AppCommand::ExportTracksCsv { name, tracks } => {
                    let emit = Arc::clone(&emit);
                    worker_handle.spawn(async move {
                        let res = tokio::task::spawn_blocking(move || {
                            export_tracks_to_csv_and_m3u(&name, &tracks)
                        })
                        .await
                        .map_err(|e| e.to_string())
                        .and_then(|r| r)
                        .map(|path| format!("Exported CSV and M3U to {}", path.display()));
                        emit(UiEvent::ExportCompleted(res));
                    });
                }
                AppCommand::ResolveExternalMusicLink { url } => {
                    let http = shared_http.clone();
                    let client = Arc::clone(&client);
                    let emit = Arc::clone(&emit);
                    worker_handle.spawn(async move {
                        match crate::transfer::sources::load_source_playlist(&http, &url).await {
                            Ok(source) => {
                                if let Some(first) = source.tracks.first() {
                                    let query = if first.artists.is_empty() {
                                        first.title.clone()
                                    } else {
                                        format!("{} {}", first.title, first.primary_artist())
                                    };
                                    emit(UiEvent::ExternalLinkResolved {
                                        query: query.clone(),
                                        notice: format!(
                                            "Resolved {} link: {}",
                                            source.source_name, query
                                        ),
                                    });
                                    let result = client
                                        .search(&query, SearchFilter::All)
                                        .await
                                        .map_err(|e| e.to_string());
                                    emit(UiEvent::SearchLoaded { query, result });
                                }
                            }
                            Err(err) => emit(UiEvent::PlaybackError(err)),
                        }
                        crate::core::mem::trim_heap();
                    });
                }
                AppCommand::PrefetchTrack { video_id } => {
                    if let Some(prev) = active_prefetch_task.take() {
                        prev.abort();
                    }
                    let resolver = Arc::clone(&resolver);
                    active_prefetch_task = Some(worker_handle.spawn(async move {
                        tokio::time::sleep(std::time::Duration::from_millis(1200)).await;
                        resolver.prefetch_fast(&video_id).await;
                    }));
                }
                AppCommand::HoverPrefetchTrack { video_id } => {
                    if let Some(prev) = hover_prefetch_task.take() {
                        prev.abort();
                    }
                    let resolver = Arc::clone(&resolver);
                    hover_prefetch_task = Some(worker_handle.spawn(async move {
                        tokio::time::sleep(std::time::Duration::from_millis(45)).await;
                        resolver.prefetch_fast(&video_id).await;
                    }));
                }
                AppCommand::AudioPause => {
                    auto_duck.set_playing(false);
                    audio.send(AudioCommand::Pause);
                }
                AppCommand::AudioResume => {
                    auto_duck.set_playing(true);
                    audio.send(AudioCommand::Resume);
                }
                AppCommand::AudioStop => {
                    auto_duck.set_playing(false);
                    if let Ok(mut guard) = active_play.write() {
                        *guard = None;
                    }
                    if let Some(prev) = active_play_task.take() {
                        prev.abort();
                    }
                    if let Some(prev) = active_lyrics_task.take() {
                        prev.abort();
                    }
                    if let Some(prev) = active_romanize_task.take() {
                        prev.abort();
                    }
                    audio.send(AudioCommand::Stop);
                }
                AppCommand::AudioSeek(ratio) => audio.send(AudioCommand::SeekRatio(ratio)),
                AppCommand::AudioVolume { volume, muted } => {
                    audio.send(AudioCommand::SetVolume(volume));
                    audio.send(AudioCommand::SetMuted(muted));
                }
                AppCommand::SetTickIntervalMs(ms) => audio.set_tick_interval_ms(ms),
                AppCommand::CheckForUpdates { channel, manual } => {
                    let http = shared_http.clone();
                    let emit = Arc::clone(&emit);
                    worker_handle.spawn(async move {
                        let result = updater::check_for_update(&http, &channel).await;
                        emit(UiEvent::UpdateChecked { manual, result });
                        crate::core::mem::trim_heap();
                    });
                }
                AppCommand::InstallUpdate(info) => {
                    let http = shared_http.clone();
                    let emit = Arc::clone(&emit);
                    worker_handle.spawn(async move {
                        let emit_prog = Arc::clone(&emit);
                        let res = updater::install_update(&http, &info, move |ratio| {
                            emit_prog(UiEvent::UpdateDownloadProgress(ratio));
                        })
                        .await;
                        if let Ok(updater::InstallOutcome::SystemPackage { ref command, .. }) = res
                        {
                            let cmd_copy = command.clone();
                            let _ = tokio::task::spawn_blocking(move || {
                                copy_text_to_clipboard(&cmd_copy)
                            })
                            .await;
                        }
                        emit(UiEvent::UpdateInstallFinished(res));
                        crate::core::mem::trim_heap_now();
                    });
                }
                AppCommand::OpenExternalUrl(url) => {
                    let _ = open_external_url(&url);
                }
                AppCommand::UpdateConfig(cfg) => {
                    let cfg = *cfg;
                    audio.set_crossfade_secs(cfg.crossfade_secs);
                    auto_vibe.configure(cfg.auto_vibe_enabled, cfg.auto_vibe_rules.clone());
                    auto_duck.update_config(crate::audio::AutoDuckConfig {
                        enabled: cfg.auto_duck_enabled,
                        duck_level: cfg.auto_duck_level,
                        mode: crate::audio::DuckTriggerMode::from_config(&cfg.auto_duck_mode),
                    });
                    let next_auth_settings = (
                        cfg.yt_dlp_path.clone(),
                        cfg.cookies_from_browser.clone(),
                        cfg.cookies_file.clone(),
                    );
                    let auth_changed = next_auth_settings != last_auth_settings;
                    last_auth_settings = next_auth_settings.clone();

                    resolver.update_settings(
                        cfg.yt_dlp_path.clone(),
                        cfg.cookies_from_browser.clone(),
                        cfg.cookies_file.clone(),
                    );
                    resolver.set_prefer_hls(cfg.prefer_hls);
                    downloader.update_settings(
                        cfg.yt_dlp_path.clone(),
                        cfg.cookies_from_browser.clone(),
                        cfg.cookies_file.clone(),
                    );
                    let emit_save = Arc::clone(&emit);
                    worker_handle.spawn(async move {
                        let res = tokio::task::spawn_blocking(move || cfg.save())
                            .await
                            .map_err(|e| e.to_string())
                            .and_then(|io_res| io_res.map_err(|e| e.to_string()));
                        emit_save(UiEvent::ConfigSaved(res));
                    });

                    if auth_changed {
                        let client = Arc::clone(&client);
                        let http = shared_http.clone();
                        let emit = Arc::clone(&emit);
                        let (yt, br, cf) = next_auth_settings;
                        worker_handle.spawn(async move {
                            match auth::load_auth_cookies(&yt, &br, &cf).await {
                                Ok(cookies) => {
                                    let authenticated = cookies.is_authenticated();
                                    client.set_auth(cookies);
                                    emit(UiEvent::AuthUpdated {
                                        authenticated,
                                        message: Some(if authenticated {
                                            "Connected to your YouTube Music account.".to_string()
                                        } else {
                                            "Cookies cleared (browsing signed out).".to_string()
                                        }),
                                        cookies_file: None,
                                    });
                                    if authenticated {
                                        let profile = client.fetch_account_profile().await.ok();
                                        if let Some(p) = &profile {
                                            auth::save_cached_account_profile(p);
                                        }
                                        let avatar_url =
                                            profile.as_ref().and_then(|p| p.avatar_url.clone());
                                        emit(UiEvent::AccountProfileLoaded(profile));
                                        if let Some(url) = avatar_url {
                                            cache_account_avatar_bytes(&http, &url, &emit).await;
                                        }
                                        let home = client
                                            .browse_home(None)
                                            .await
                                            .map_err(|e| e.to_string());
                                        emit(UiEvent::HomeLoaded(home));
                                        if let Ok(pls) = client.browse_library_playlists().await {
                                            emit(UiEvent::SidebarPlaylistsLoaded(pls));
                                        }
                                    } else {
                                        emit(UiEvent::AccountProfileLoaded(None));
                                    }
                                }
                                Err(err) => {
                                    client.set_auth(auth::AuthCookies::default());
                                    emit(UiEvent::AccountProfileLoaded(None));
                                    emit(UiEvent::AuthUpdated {
                                        authenticated: false,
                                        message: Some(err),
                                        cookies_file: None,
                                    });
                                }
                            }
                            crate::core::mem::trim_heap_now();
                        });
                    }
                }
            }
        }
    });

    tx
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_percent_encoded_file_uris_from_xdg_portal() {
        let p = decode_file_uri_to_path("file:///home/sho/Pictures/my%20cat%20%231.png")
            .expect("valid file uri");
        assert_eq!(
            p,
            std::path::PathBuf::from("/home/sho/Pictures/my cat #1.png")
        );
        assert!(decode_file_uri_to_path("https://example.com/a.png").is_none());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn xdg_portal_image_filters_match_exact_dbus_signature() {
        let val = portal_image_filters_value();
        assert_eq!(val.value_signature().to_string(), "a(sa(us))");
    }

    #[test]
    fn playlist_suggestion_shuffle_preserves_elements_and_varies_order() {
        let base: Vec<u32> = (0..12).collect();
        let mut a = base.clone();
        let mut b = base.clone();
        shuffle_with_fresh_entropy(&mut a);
        shuffle_with_fresh_entropy(&mut b);
        assert_ne!(a, b, "consecutive shuffles should produce distinct orders");
        a.sort_unstable();
        assert_eq!(a, base);
    }
}
