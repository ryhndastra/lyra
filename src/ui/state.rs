use std::collections::HashSet;

use crate::core::config::AppConfig;
use crate::core::queue::{PlaybackQueue, RepeatMode};
use crate::core::session::SavedSession;
use crate::downloader::{DownloadEntry, format_bytes};
use crate::innertube::{AccountProfile, MoodChipModel, ShelfCard, Track};
use crate::lyrics::{LyricLine, LyricsState};
use crate::transfer::TransferSession;
use crate::transfer::spotify_account::SpotifyPlaylistSummary;

pub const MIXES_COLS: usize = 3;
pub const MIXES_ROWS: usize = 4;
pub const MIXES_PAGE_SIZE: usize = MIXES_COLS * MIXES_ROWS; // 12 tracks per shelf page
pub const HOME_CARD_SHELF_LIMIT: usize = 9; // 9 cards per Home carousel (9*210=1890px overflows 1080p for < > chevrons while keeping Slint widget RAM tight)
pub const MAX_HOME_CARD_SHELVES: usize = 6; // 1 Listen again + up to 5 extra dynamic shelves (caps mounted Slint widgets cleanly)
pub const EXPLORE_CARD_SHELF_LIMIT: usize = 9; // up to 9 cards per Explore carousel
pub const SEARCH_CARD_SHELF_LIMIT: usize = 18; // up to 18 cards in Search carousel (windowed thumbs)
pub const COLLECTION_PAGE_SIZE: usize = 16; // 16 tracks + 12 suggestions + 1 hero cover = 29 <= 29 LRU budget
pub const COLLECTION_SUGGESTIONS_LIMIT: usize = 12; // 12 dynamic random playlist suggestions
pub const CARD_SHELF_FETCH_WINDOW: usize = 8; // max 8 horizontally visible cards fetch thumbs at once
pub const LISTEN_PAGE_SIZE: usize = 6; // max 6 visible square cards for Library playlists
pub const DOWNLOADS_PAGE_SIZE: usize = 12; // max 12 visible offline rows
pub const TRANSFER_PAGE_SIZE: usize = 8; // max 8 visible transfer review rows
pub const SPOTIFY_PL_PAGE_SIZE: usize = 6; // max 6 visible Spotify playlist checklist rows
pub const INSPECT_LIST_PAGE_SIZE: usize = 12; // max 12 visible split-pane master rows (scrollable)
pub const QUEUE_PAGE_SIZE: usize = 8; // max 8 visible queue drawer rows (all fetch thumbs)
pub const SIDEBAR_PLAYLIST_LIMIT: usize = 5;
pub const THUMBNAIL_LRU_CAP: usize = 32;
/// Hard per-frame budget for main-LRU thumbnail fetches (reserves 3 slots for Now Playing small/large).
pub const MAX_STAGE_THUMB_BUDGET: usize = THUMBNAIL_LRU_CAP - 3;

// Compile-time guards: Home top viewport & per-frame fetch budget stay strictly below the 32-entry LRU cap.
const _: () = assert!(MAX_STAGE_THUMB_BUDGET + 2 < THUMBNAIL_LRU_CAP);
const _: () = assert!(MIXES_PAGE_SIZE + CARD_SHELF_FETCH_WINDOW + 8 <= MAX_STAGE_THUMB_BUDGET);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NavHistory {
    current: String,
    back_stack: Vec<String>,
    forward_stack: Vec<String>,
}

impl NavHistory {
    pub fn new(initial: &str) -> Self {
        Self {
            current: initial.to_string(),
            back_stack: Vec::new(),
            forward_stack: Vec::new(),
        }
    }

    pub fn current(&self) -> &str {
        &self.current
    }

    pub fn can_go_back(&self) -> bool {
        !self.back_stack.is_empty()
    }

    pub fn can_go_forward(&self) -> bool {
        !self.forward_stack.is_empty()
    }

    pub fn navigate(&mut self, target: &str) -> &str {
        if self.current != target {
            self.back_stack.push(self.current.clone());
            self.current = target.to_string();
            self.forward_stack.clear();
        }
        &self.current
    }

    pub fn go_back(&mut self) -> &str {
        if let Some(prev) = self.back_stack.pop() {
            self.forward_stack.push(self.current.clone());
            self.current = prev;
        }
        &self.current
    }

    pub fn go_forward(&mut self) -> &str {
        if let Some(next) = self.forward_stack.pop() {
            self.back_stack.push(self.current.clone());
            self.current = next;
        }
        &self.current
    }
}

/// Paginate items into a 3-column x `rows` grid.
pub fn paginate_shelf_3x_rows<T: Clone>(
    items: &[T],
    rows: usize,
    requested_page: usize,
) -> ([Vec<T>; 3], usize, usize) {
    let rows = rows.max(1);
    let page_size = MIXES_COLS * rows;
    let total_pages = items.len().div_ceil(page_size).max(1);
    let page = requested_page.clamp(1, total_pages);
    let start = (page - 1) * page_size;
    let end = (start + page_size).min(items.len());
    let slice = if start < items.len() {
        &items[start..end]
    } else {
        &[]
    };

    let mut cols: [Vec<T>; 3] = [Vec::new(), Vec::new(), Vec::new()];
    for (idx, item) in slice.iter().enumerate() {
        let col_idx = idx / rows;
        if col_idx < MIXES_COLS {
            cols[col_idx].push(item.clone());
        }
    }
    (cols, page, total_pages)
}

/// Paginate items into a 4-column x `rows` grid.
pub fn paginate_shelf_4x_rows<T: Clone>(
    items: &[T],
    rows: usize,
    requested_page: usize,
) -> ([Vec<T>; 4], usize, usize) {
    let rows = rows.max(1);
    let page_size = 4 * rows;
    let total_pages = items.len().div_ceil(page_size).max(1);
    let page = requested_page.clamp(1, total_pages);
    let start = (page - 1) * page_size;
    let end = (start + page_size).min(items.len());
    let slice = if start < items.len() {
        &items[start..end]
    } else {
        &[]
    };

    let mut cols: [Vec<T>; 4] = [Vec::new(), Vec::new(), Vec::new(), Vec::new()];
    for (idx, item) in slice.iter().enumerate() {
        let col_idx = idx / rows;
        if col_idx < 4 {
            cols[col_idx].push(item.clone());
        }
    }
    (cols, page, total_pages)
}

/// Paginate items into a 4-column x 3-row grid (12 items per page, spans wide screens cleanly).
pub fn paginate_shelf_4x3<T: Clone>(
    items: &[T],
    requested_page: usize,
) -> ([Vec<T>; 4], usize, usize) {
    paginate_shelf_4x_rows(items, 3, requested_page)
}

/// Paginate items into a 3-column x 4-row grid (max 12 items per page).
pub fn paginate_shelf_3x4<T: Clone>(
    items: &[T],
    requested_page: usize,
) -> ([Vec<T>; 3], usize, usize) {
    paginate_shelf_3x_rows(items, MIXES_ROWS, requested_page)
}

/// Paginate a flat slice for horizontal card shelves (max 6 visible cards).
pub fn paginate_flat<T: Clone>(
    items: &[T],
    page_size: usize,
    requested_page: usize,
) -> (Vec<T>, usize, usize) {
    let size = page_size.max(1);
    let total_pages = items.len().div_ceil(size).max(1);
    let page = requested_page.clamp(1, total_pages);
    let start = (page - 1) * size;
    let end = (start + size).min(items.len());
    let out = if start < items.len() {
        items[start..end].to_vec()
    } else {
        Vec::new()
    };
    (out, page, total_pages)
}

pub fn format_secs(total_secs: u32) -> String {
    let mins = total_secs / 60;
    let secs = total_secs % 60;
    format!("{mins}:{secs:02}")
}

#[derive(Debug, Clone)]
pub struct PreviewPlaylist {
    pub id: String,
    pub title: String,
    pub subtitle: String,
    pub mood: String,
}

pub struct PlaceholderCatalog {
    pub tracks: Vec<(Track, String)>, // (track, mood)
    pub cards: Vec<(ShelfCard, String)>,
    pub playlists: Vec<PreviewPlaylist>,
}

pub fn build_placeholder_catalog() -> PlaceholderCatalog {
    let specs: &[(&str, &str, &str, &str, u32)] = &[
        ("Midnight Transit", "Placeholder Artist 01", "Night Session", "Focus", 204),
        ("Morning Static", "Placeholder Artist 02", "Warm Tape", "Feel good", 192),
        ("Low Tide Study", "Placeholder Artist 03", "Quiet Room", "Relax", 238),
        ("Pulse Runner", "Placeholder Artist 04", "Tempo Kit", "Workout", 176),
        ("City Rain Walk", "Placeholder Artist 05", "Evening Lines", "Commute", 215),
        ("Soft Horizon", "Placeholder Artist 06", "Drift Suite", "Sleep", 264),
        ("Copper Skyline", "Placeholder Artist 07", "Studio Draft", "Energize", 188),
        ("Paper Lanterns", "Placeholder Artist 08", "Acoustic Set", "Sad", 229),
        ("Glass Elevator", "Placeholder Artist 09", "Daylight Loop", "Feel good", 198),
        ("Analog Drift", "Placeholder Artist 10", "Tape Echo", "Focus", 242),
        ("Harbor Lights", "Placeholder Artist 11", "Late Ferry", "Relax", 211),
        ("Sprint Interval", "Placeholder Artist 12", "Cadence Vol. 1", "Workout", 169),
        ("Subway Window", "Placeholder Artist 13", "Line 4", "Commute", 205),
        ("Starlight Hum", "Placeholder Artist 14", "Deep Rest", "Sleep", 275),
        ("Voltage Rise", "Placeholder Artist 15", "Peak Hour", "Energize", 184),
        ("Grey Sunday", "Placeholder Artist 16", "Solo Piano", "Sad", 233),
        ("Sunlit Desk", "Placeholder Artist 17", "Clear Notes", "Focus", 201),
        ("Open Road", "Placeholder Artist 18", "Weekend Mix", "Feel good", 195),
    ];

    let tracks = specs
        .iter()
        .enumerate()
        .map(|(i, (title, artist, album, mood, secs))| {
            (
                Track {
                    video_id: format!("placeholder-track-{:02}", i + 1),
                    title: format!("[Placeholder] {title}"),
                    artists: vec![(*artist).to_string()],
                    album: Some((*album).to_string()),
                    duration_secs: Some(*secs),
                    thumbnail_url: None,
                    is_video: false,
                },
                (*mood).to_string(),
            )
        })
        .collect();

    let card_specs: &[(&str, &str, &str)] = &[
        ("[Placeholder] Focus Mix", "Sample Shelf Card", "Focus"),
        ("[Placeholder] Evening Chill", "Sample Shelf Card", "Relax"),
        ("[Placeholder] Commute Loop", "Sample Shelf Card", "Commute"),
        ("[Placeholder] Feel Good Set", "Sample Shelf Card", "Feel good"),
        ("[Placeholder] Workout Pace", "Sample Shelf Card", "Workout"),
        ("[Placeholder] Night Rest", "Sample Shelf Card", "Sleep"),
        ("[Placeholder] Acoustic Draft", "Sample Shelf Card", "Sad"),
        ("[Placeholder] Energy Boost", "Sample Shelf Card", "Energize"),
    ];

    let cards = card_specs
        .iter()
        .enumerate()
        .map(|(i, (title, subtitle, mood))| {
            (
                ShelfCard {
                    id: format!("placeholder-card-{:02}", i + 1),
                    is_video: false,
                    title: (*title).to_string(),
                    subtitle: (*subtitle).to_string(),
                    thumbnail_url: None,
                },
                (*mood).to_string(),
            )
        })
        .collect();

    let playlists = vec![
        PreviewPlaylist {
            id: "placeholder-pl-01".to_string(),
            title: "[Placeholder] Focus Desk".to_string(),
            subtitle: "Sample playlist".to_string(),
            mood: "Focus".to_string(),
        },
        PreviewPlaylist {
            id: "placeholder-pl-02".to_string(),
            title: "[Placeholder] Night Walk".to_string(),
            subtitle: "Sample playlist".to_string(),
            mood: "Relax".to_string(),
        },
        PreviewPlaylist {
            id: "placeholder-pl-03".to_string(),
            title: "[Placeholder] High Tempo".to_string(),
            subtitle: "Sample playlist".to_string(),
            mood: "Energize".to_string(),
        },
    ];

    PlaceholderCatalog {
        tracks,
        cards,
        playlists,
    }
}

pub fn build_placeholder_lyrics(track_title: &str) -> Vec<LyricLine> {
    vec![
        LyricLine {
            timestamp_ms: Some(0),
            text: format!("[Placeholder] Intro for {track_title}"),
            is_instrumental: false,
            words: Vec::new(),
        },
        LyricLine {
            timestamp_ms: Some(28_000),
            text: "[Placeholder] First synced line - click any line to seek".to_string(),
            is_instrumental: false,
            words: Vec::new(),
        },
        LyricLine {
            timestamp_ms: Some(64_000),
            text: "[Placeholder] Synced lyrics highlight automatically during playback".to_string(),
            is_instrumental: false,
            words: Vec::new(),
        },
        LyricLine {
            timestamp_ms: Some(108_000),
            text: "[Placeholder] Fallback order: LRCLIB synced -> YouTube Music -> plain".to_string(),
            is_instrumental: false,
            words: Vec::new(),
        },
        LyricLine {
            timestamp_ms: Some(152_000),
            text: "[Placeholder] Outro fade".to_string(),
            is_instrumental: false,
            words: Vec::new(),
        },
    ]
}

pub fn filter_placeholder_by_mood<'a>(
    tracks: &'a [(Track, String)],
    mood: &str,
) -> Vec<&'a Track> {
    let trimmed = mood.trim();
    if trimmed.is_empty() {
        tracks.iter().map(|(t, _)| t).collect()
    } else {
        tracks
            .iter()
            .filter(|(_, m)| m.eq_ignore_ascii_case(trimmed))
            .map(|(t, _)| t)
            .collect()
    }
}

pub fn filter_placeholder_by_query<'a>(
    tracks: &'a [(Track, String)],
    query: &str,
) -> Vec<&'a Track> {
    let q = query.trim().to_lowercase();
    if q.is_empty() {
        return Vec::new();
    }
    tracks
        .iter()
        .filter(|(t, m)| {
            t.title.to_lowercase().contains(&q)
                || t.subtitle().to_lowercase().contains(&q)
                || m.to_lowercase().contains(&q)
        })
        .map(|(t, _)| t)
        .collect()
}

pub struct ShellState {
    pub config: AppConfig,
    pub history: NavHistory,
    pub preview_enabled: bool,
    placeholder: Option<PlaceholderCatalog>,

    // Live InnerTube state
    pub content_state: String,
    pub error_message: String,
    pub status_notice: String,
    pub live_moods: Vec<MoodChipModel>,
    pub live_home_tracks: Vec<Track>,
    pub live_home_track_shelves: Vec<crate::innertube::HomeTrackShelf>,
    pub live_home_cards: Vec<ShelfCard>,
    pub live_home_card_shelves: Vec<crate::innertube::HomeCardShelf>,
    pub home_continuation: Option<String>,
    pub home_loading_more: bool,
    pub home_scroll_px: f32,
    pub home_last_synced_scroll_px: f32,
    pub home_scroll_gen: u64,
    pub home_card_shelf_scroll_px: std::collections::HashMap<usize, f32>,
    pub explore_card_shelf_scroll_px: std::collections::HashMap<usize, f32>,
    pub search_card_shelf_scroll_px: f32,
    pub live_explore_cards: Vec<ShelfCard>,
    pub live_explore_card_shelves: Vec<crate::innertube::HomeCardShelf>,
    pub live_explore_tracks: Vec<Track>,
    pub live_explore_tracks_title: String,
    pub live_search_tracks: Vec<Track>,
    pub live_search_cards: Vec<ShelfCard>,
    pub live_search_top_is_card: bool,
    pub suggestions_open: bool,
    pub suggestions_input: String,
    pub suggestions_debounce_gen: u64,
    pub live_suggestions: crate::innertube::SearchSuggestions,
    pub suggestions_cache: lru::LruCache<String, crate::innertube::SearchSuggestions>,

    // Collection (Playlist / Album / Mix) detail page state
    pub collection_state: String,
    pub collection_error: String,
    pub collection_browse_id: String,
    pub live_collection: Option<crate::innertube::CollectionDetail>,
    pub live_collection_suggestions: Vec<Track>,
    pub collection_suggestions_loading: bool,
    pub collection_filter: String,
    pub collection_page: usize,

    // Dedicated Artist Page state
    pub artist_state: String,
    pub artist_error: String,
    pub artist_browse_id: String,
    pub live_artist: Option<crate::innertube::ArtistDetail>,
    pub artist_top_songs_expanded: bool,
    pub artist_shelf_scroll_px: std::collections::HashMap<usize, f32>,

    // Floating Track & Playlist Context Menu state
    pub track_menu_track: Option<Track>,
    pub playlist_menu_id: Option<String>,
    pub rename_playlist_id: Option<String>,

    // Account Auth & Library state
    pub is_authenticated: bool,
    pub google_login_busy: bool,
    pub auth_status_note: String,
    pub account_profile: Option<AccountProfile>,
    pub library_state: String,
    pub library_error: String,
    pub library_dirty: bool,
    pub live_liked_tracks: Vec<Track>,
    pub live_library_playlists: Vec<ShelfCard>,
    pub live_history_tracks: Vec<Track>,
    pub library_page: usize,
    pub library_pl_page: usize,
    pub history_page: usize,

    // Spotify Account & Full-Stage Playlist Transfer state (cleared on demand for 0 MB idle RAM)
    pub spotify_signed_in: bool,
    pub spotify_login_busy: bool,
    pub spotify_account_name: String,
    pub spotify_playlists: Vec<SpotifyPlaylistSummary>,
    pub spotify_pl_page: usize,
    pub selected_spotify_id: String,
    pub transfer_session: Option<TransferSession>,
    pub transfer_status: String,
    pub transfer_message: String,
    pub transfer_current_song: String,
    pub transfer_done: usize,
    pub transfer_total: usize,
    pub transfer_filter: String,
    pub transfer_destination: String,
    pub transfer_page: usize,
    pub transfer_autofilled_name: Option<String>,
    pub created_playlist_id: String,
    pub inspect_row_index: Option<usize>,
    pub inspect_tab: String,
    pub inspect_list_page: usize,
    pub inspect_searching: bool,

    // Offline Downloads state
    pub downloads: Vec<DownloadEntry>,
    pub downloaded_ids: HashSet<String>,
    pub downloads_page: usize,
    pub download_status: String,

    // Window / Tray visibility state
    pub window_hidden: bool,
    pub window_minimized: bool,
    pub last_tick_interval_ms: u64,
    pub queue_vibe: crate::core::queue::RadioVibe,
    pub vibe_steering: bool,
    pub auto_vibe_active_app: String,
    pub auto_vibe_draft_playlist_idx: usize,
    pub auto_vibe_draft_shuffle: bool,

    // Auto-Updater & What's New state (0 bytes when idle)
    pub update_checking: bool,
    pub update_installing: bool,
    pub update_ready_to_restart: bool,
    pub update_download_progress: f32,
    pub update_status_note: String,
    pub pending_update: Option<crate::core::updater::UpdateInfo>,
    pub restart_after_exit: Option<std::path::PathBuf>,
    pub whats_new_open: bool,
    pub whats_new_for_update: bool,

    pub active_mood: String,
    pub submitted_query: String,
    pub search_filter: String,
    pub mixes_page: usize,
    pub listen_page: usize,
    pub home_tracks_2_page: usize,
    pub home_shelf_2_page: usize,
    pub last_synced_view: String,

    // Playback & Queue state
    pub liked_ids: HashSet<String>,
    pub disliked_ids: HashSet<String>,
    pub hidden_track_ids: HashSet<String>,
    pub hidden_artists: HashSet<String>,
    pub last_synced_notice: String,
    pub queue: PlaybackQueue,
    pub queue_page: usize,
    pub now_track: Option<Track>,
    pub lyrics_state: LyricsState,
    /// Video ID whose lyrics were requested or loaded (lazy on-demand when Lyrics view/drawer opens).
    pub lyrics_loaded_video_id: String,
    pub romanized_video_id: String,
    pub romanized_lines: Vec<String>,
    pub romanize_loading: bool,
    pub romanize_cache: lru::LruCache<String, Vec<String>>,
    pub last_active_lyric_idx: Option<usize>,
    pub last_active_lyric_progress: f32,
    pub autoplay_inflight_seed: Option<String>,
    pub is_playing: bool,
    pub is_buffering: bool,
    pub buffering_since: Option<std::time::Instant>,
    pub buffering_timer_armed: bool,
    pub stream_active: bool,
    pub progress_ratio: f32,
    pub elapsed_ms: u64,
    pub elapsed_secs: u32,
    pub live_duration_secs: Option<u32>,
    pub last_ui_elapsed_secs: Option<u32>,
    pub last_ui_duration_secs: Option<u32>,
    pub last_ui_progress_ratio: f32,
    pub muted: bool,
    /// After a user seek, ignore stale position events until the engine catches up.
    pub seek_hold_until: Option<std::time::Instant>,
    last_saved_session: Option<SavedSession>,
    last_session_save_at: Option<std::time::Instant>,
}

impl ShellState {
    pub fn new(config: AppConfig) -> Self {
        let disliked_ids: HashSet<String> = config.disliked_track_ids.iter().cloned().collect();
        let hidden_track_ids: HashSet<String> = config.hidden_track_ids.iter().cloned().collect();
        let hidden_artists: HashSet<String> = config
            .hidden_artists
            .iter()
            .map(|a| a.trim().to_ascii_lowercase())
            .filter(|a| !a.is_empty())
            .collect();
        Self {
            config,
            history: NavHistory::new("home"),
            preview_enabled: false,
            placeholder: None,
            content_state: "loading".to_string(),
            error_message: String::new(),
            status_notice: String::new(),
            live_moods: Vec::new(),
            live_home_tracks: Vec::new(),
            live_home_track_shelves: Vec::new(),
            live_home_cards: Vec::new(),
            live_home_card_shelves: Vec::new(),
            home_continuation: None,
            home_loading_more: false,
            home_scroll_px: 0.0,
            home_last_synced_scroll_px: 0.0,
            home_scroll_gen: 0,
            home_card_shelf_scroll_px: std::collections::HashMap::new(),
            explore_card_shelf_scroll_px: std::collections::HashMap::new(),
            search_card_shelf_scroll_px: 0.0,
            live_explore_cards: Vec::new(),
            live_explore_card_shelves: Vec::new(),
            live_explore_tracks: Vec::new(),
            live_explore_tracks_title: "Trending & top songs".to_string(),
            live_search_tracks: Vec::new(),
            live_search_cards: Vec::new(),
            live_search_top_is_card: false,
            suggestions_open: false,
            suggestions_input: String::new(),
            suggestions_debounce_gen: 0,
            live_suggestions: crate::innertube::SearchSuggestions::default(),
            suggestions_cache: lru::LruCache::new(
                std::num::NonZeroUsize::new(16).expect("non-zero cap"),
            ),
            collection_state: "loading".to_string(),
            collection_error: String::new(),
            collection_browse_id: String::new(),
            live_collection: None,
            live_collection_suggestions: Vec::new(),
            collection_suggestions_loading: false,
            collection_filter: String::new(),
            collection_page: 1,
            artist_state: "loading".to_string(),
            artist_error: String::new(),
            artist_browse_id: String::new(),
            live_artist: None,
            artist_top_songs_expanded: false,
            artist_shelf_scroll_px: std::collections::HashMap::new(),
            track_menu_track: None,
            playlist_menu_id: None,
            rename_playlist_id: None,
            is_authenticated: false,
            google_login_busy: false,
            auth_status_note: String::new(),
            account_profile: None,
            library_state: "empty".to_string(),
            library_error: String::new(),
            library_dirty: false,
            live_liked_tracks: Vec::new(),
            live_library_playlists: Vec::new(),
            live_history_tracks: Vec::new(),
            library_page: 1,
            library_pl_page: 1,
            history_page: 1,
            spotify_signed_in: false,
            spotify_login_busy: false,
            spotify_account_name: String::new(),
            spotify_playlists: Vec::new(),
            spotify_pl_page: 1,
            selected_spotify_id: String::new(),
            transfer_session: None,
            transfer_status: "idle".to_string(),
            transfer_message: String::new(),
            transfer_current_song: String::new(),
            transfer_done: 0,
            transfer_total: 0,
            transfer_filter: "all".to_string(),
            transfer_destination: "playlist".to_string(),
            transfer_page: 1,
            transfer_autofilled_name: None,
            created_playlist_id: String::new(),
            inspect_row_index: None,
            inspect_tab: "review".to_string(),
            inspect_list_page: 1,
            inspect_searching: false,
            downloads: Vec::new(),
            downloaded_ids: HashSet::new(),
            downloads_page: 1,
            download_status: String::new(),
            window_hidden: false,
            window_minimized: false,
            last_tick_interval_ms: crate::audio::player::TICK_INTERVAL_NORMAL_MS,
            queue_vibe: crate::core::queue::RadioVibe::Normal,
            vibe_steering: false,
            auto_vibe_active_app: String::new(),
            auto_vibe_draft_playlist_idx: 0,
            auto_vibe_draft_shuffle: true,
            update_checking: false,
            update_installing: false,
            update_ready_to_restart: false,
            update_download_progress: 0.0,
            update_status_note: String::new(),
            pending_update: None,
            restart_after_exit: None,
            whats_new_open: false,
            whats_new_for_update: false,
            active_mood: String::new(),
            submitted_query: String::new(),
            search_filter: "All".to_string(),
            mixes_page: 1,
            listen_page: 1,
            home_tracks_2_page: 1,
            home_shelf_2_page: 1,
            last_synced_view: String::new(),
            liked_ids: HashSet::new(),
            disliked_ids,
            hidden_track_ids,
            hidden_artists,
            last_synced_notice: String::new(),
            queue: PlaybackQueue::new(),
            queue_page: 1,
            now_track: None,
            lyrics_state: LyricsState::Idle,
            lyrics_loaded_video_id: String::new(),
            romanized_video_id: String::new(),
            romanized_lines: Vec::new(),
            romanize_loading: false,
            romanize_cache: lru::LruCache::new(
                std::num::NonZeroUsize::new(4).expect("non-zero cap"),
            ),
            last_active_lyric_idx: None,
            last_active_lyric_progress: -1.0,
            autoplay_inflight_seed: None,
            is_playing: false,
            is_buffering: false,
            buffering_since: None,
            buffering_timer_armed: false,
            stream_active: false,
            progress_ratio: 0.0,
            elapsed_ms: 0,
            elapsed_secs: 0,
            live_duration_secs: None,
            last_ui_elapsed_secs: None,
            last_ui_duration_secs: None,
            last_ui_progress_ratio: -1.0,
            muted: false,
            seek_hold_until: None,
            last_saved_session: None,
            last_session_save_at: None,
        }
    }

    /// Restores the last saved playback session (paused, ready to resume at saved position).
    pub fn restore_saved_session(&mut self, saved: SavedSession) {
        let repeat = RepeatMode::from_str_lossy(&saved.repeat_mode);
        let Some(track) = self.queue.restore_session(
            saved.queue,
            saved.current_index,
            saved.shuffle,
            repeat,
        ) else {
            return;
        };
        let dur = saved.duration_secs.or(track.duration_secs);
        let clamped_elapsed = match dur {
            Some(d) if d > 0 => saved.elapsed_secs.min(d),
            _ => saved.elapsed_secs,
        };
        let ratio = dur
            .filter(|&d| d > 0)
            .map(|d| (clamped_elapsed as f32 / d as f32).clamp(0.0, 1.0))
            .unwrap_or(0.0);

        self.now_track = Some(track);
        self.live_duration_secs = dur;
        self.elapsed_secs = clamped_elapsed;
        self.elapsed_ms = u64::from(clamped_elapsed) * 1000;
        self.progress_ratio = ratio;
        self.queue_page = self
            .queue
            .current_index()
            .map(|i| (i / QUEUE_PAGE_SIZE) + 1)
            .unwrap_or(1);
        self.is_playing = false;
        self.stream_active = false;
        self.set_buffering(false);
        self.lyrics_state = LyricsState::Idle;
        self.lyrics_loaded_video_id.clear();
        self.romanized_video_id.clear();
        self.romanized_lines.clear();
        self.romanize_loading = false;
        self.last_active_lyric_idx = None;
        self.last_active_lyric_progress = -1.0;
        self.last_ui_elapsed_secs = None;
        self.last_ui_duration_secs = None;
        self.last_ui_progress_ratio = -1.0;
        self.last_saved_session = self.snapshot_session();
        self.last_session_save_at = Some(std::time::Instant::now());
    }

    /// True whenever the main window is hidden in the system tray OR minimized to the taskbar.
    pub fn is_window_backgrounded(&self) -> bool {
        self.window_hidden || self.window_minimized
    }

    /// Hydrates cached Home shelves & sidebar playlists synchronously at startup (< 0.5 ms)
    /// so the window opens directly with real songs and shelves instead of flashing skeletons.
    pub fn restore_startup_cache(
        &mut self,
        cache: crate::core::session::StartupCache,
        has_local_cookies: bool,
    ) {
        if has_local_cookies {
            self.is_authenticated = true;
            if !cache.playlists.is_empty() {
                self.live_library_playlists = cache.playlists;
            }
        }
        if let Some(feed) = cache.home {
            if !feed.moods.is_empty() {
                self.live_moods = feed.moods;
            }
            self.live_home_tracks = feed.tracks;
            self.live_home_track_shelves = feed.track_shelves;
            self.live_home_cards = feed.cards;
            self.live_home_card_shelves = feed.card_shelves;
            if !self.live_home_tracks.is_empty()
                || !self.live_home_track_shelves.is_empty()
                || !self.live_home_cards.is_empty()
                || !self.live_home_card_shelves.is_empty()
            {
                self.content_state = "ready".to_string();
            }
        }
    }

    pub fn strip_vl(id: &str) -> &str {
        id.trim().strip_prefix("VL").unwrap_or(id.trim())
    }

    pub fn is_deletable_playlist(id: &str) -> bool {
        let bare = Self::strip_vl(id);
        !bare.is_empty() && bare != "LM" && !bare.starts_with("RD")
    }

    /// Collects `(seed_ids, exclude_ids)` for dynamic playlist suggestions.
    /// Uses the playlist's own songs when non-empty (so recommendations reflect its average vibe)
    /// and falls back to Home/Liked/History tracks for brand-new empty playlists.
    pub fn playlist_suggestion_seeds(
        &self,
        col: &crate::innertube::CollectionDetail,
    ) -> (Vec<String>, Vec<String>) {
        let exclude_ids: Vec<String> = col.tracks.iter().map(|t| t.video_id.clone()).collect();
        let mut seed_ids = exclude_ids.clone();
        if seed_ids.is_empty() {
            let mut seen = HashSet::new();
            for t in self
                .live_liked_tracks
                .iter()
                .chain(self.live_home_track_shelves.iter().flat_map(|s| s.tracks.iter()))
                .chain(self.live_home_tracks.iter())
                .chain(self.live_history_tracks.iter())
            {
                if !t.video_id.is_empty() && seen.insert(t.video_id.clone()) {
                    seed_ids.push(t.video_id.clone());
                    if seed_ids.len() >= 12 {
                        break;
                    }
                }
            }
        }
        (seed_ids, exclude_ids)
    }

    pub fn is_playlist_pinned(&self, id: &str) -> bool {
        let needle = Self::strip_vl(id);
        self.config
            .pinned_playlist_ids
            .iter()
            .any(|p| Self::strip_vl(p) == needle)
    }

    pub fn is_playlist_hidden(&self, id: &str) -> bool {
        let needle = Self::strip_vl(id);
        self.config
            .hidden_sidebar_playlist_ids
            .iter()
            .any(|p| Self::strip_vl(p) == needle)
    }

    pub fn is_track_hidden(&self, track: &Track) -> bool {
        if self.hidden_track_ids.contains(&track.video_id) {
            return true;
        }
        if !self.hidden_artists.is_empty() {
            for artist in &track.artists {
                if self
                    .hidden_artists
                    .contains(&artist.trim().to_ascii_lowercase())
                {
                    return true;
                }
            }
        }
        false
    }

    pub fn snapshot_session(&self) -> Option<SavedSession> {
        if self.preview_enabled {
            return None;
        }
        let repeat_str = self.queue.repeat_mode().as_str();
        SavedSession::from_playback(
            self.queue.items(),
            self.queue.current_index(),
            self.now_track.as_ref(),
            self.elapsed_secs,
            self.live_duration_secs,
            self.queue.is_shuffle(),
            repeat_str,
        )
    }

    /// Returns `Some(snapshot)` when the persisted `session.json` should be updated:
    /// immediately on track/queue/mode changes (or when `force` is true on Pause/Hide),
    /// and at most once every 15 seconds while playing to checkpoint elapsed time.
    pub fn take_session_to_save(&mut self, force: bool) -> Option<Option<SavedSession>> {
        if self.preview_enabled {
            return None;
        }
        let snap = self.snapshot_session();
        if snap == self.last_saved_session {
            return None;
        }
        let structural_change = match (&snap, &self.last_saved_session) {
            (Some(a), Some(b)) => {
                a.current_index != b.current_index
                    || a.shuffle != b.shuffle
                    || a.repeat_mode != b.repeat_mode
                    || a.queue.len() != b.queue.len()
                    || a.queue.get(a.current_index).map(|t| t.video_id.as_str())
                        != b.queue.get(b.current_index).map(|t| t.video_id.as_str())
            }
            _ => true,
        };
        let elapsed_due = self
            .last_session_save_at
            .is_none_or(|t| t.elapsed() >= std::time::Duration::from_secs(15));
        if force || structural_change || elapsed_due {
            self.last_saved_session = snap.clone();
            self.last_session_save_at = Some(std::time::Instant::now());
            Some(snap)
        } else {
            None
        }
    }

    /// Lazily constructs the sample catalog only when placeholder preview is enabled (0 B idle).
    pub fn placeholder_catalog(&mut self) -> &PlaceholderCatalog {
        self.placeholder.get_or_insert_with(build_placeholder_catalog)
    }

    pub fn is_video_shelf_card(&self, id: &str) -> bool {
        self.live_home_cards.iter().any(|c| c.id == id && c.is_video)
            || self
                .live_home_card_shelves
                .iter()
                .any(|sh| sh.cards.iter().any(|c| c.id == id && c.is_video))
            || self
                .live_explore_cards
                .iter()
                .any(|c| c.id == id && c.is_video)
            || self
                .live_explore_card_shelves
                .iter()
                .any(|sh| sh.cards.iter().any(|c| c.id == id && c.is_video))
    }

    pub fn local_suggestion_matches(&self, query: &str) -> Vec<crate::innertube::SearchSuggestionItem> {
        let q = query.trim().to_ascii_lowercase();
        if q.is_empty() {
            return Vec::new();
        }
        let mut prefix_hits = Vec::new();
        let mut contains_hits = Vec::new();
        let mut seen = HashSet::new();
        for track in self
            .live_home_tracks
            .iter()
            .chain(self.live_home_track_shelves.iter().flat_map(|s| s.tracks.iter()))
            .chain(self.live_liked_tracks.iter())
            .chain(self.live_history_tracks.iter())
        {
            let title_low = track.title.to_ascii_lowercase();
            let sub_low = track.subtitle().to_ascii_lowercase();
            if title_low.starts_with(&q) || sub_low.starts_with(&q) {
                if seen.insert(track.video_id.clone()) {
                    prefix_hits.push(crate::innertube::SearchSuggestionItem::Track(track.clone()));
                }
            } else if q.len() >= 2 && (title_low.contains(&q) || sub_low.contains(&q))
                && seen.insert(track.video_id.clone())
            {
                contains_hits.push(crate::innertube::SearchSuggestionItem::Track(track.clone()));
            }
            if prefix_hits.len() >= 4 {
                break;
            }
        }
        prefix_hits.extend(contains_hits);
        prefix_hits.truncate(4);
        prefix_hits
    }

    /// Reuses already-cached query completions matching the current prefix so every single
    /// character typed shows responsive suggestions without waiting on or spamming HTTP.
    pub fn cached_prefix_queries(
        &self,
        query: &str,
    ) -> Vec<crate::innertube::models::SearchQuerySuggestion> {
        let q = query.trim().to_ascii_lowercase();
        if q.is_empty() {
            return Vec::new();
        }
        let mut out = Vec::new();
        let mut seen = HashSet::new();
        for qs in self
            .live_suggestions
            .queries
            .iter()
            .chain(self.suggestions_cache.iter().flat_map(|(_, v)| v.queries.iter()))
        {
            let low = qs.query.to_ascii_lowercase();
            if low.contains(&q) && seen.insert(low) {
                out.push(qs.clone());
                if out.len() >= 6 {
                    break;
                }
            }
        }
        out
    }

    pub fn find_track(&self, id: &str) -> Option<Track> {
        if let Some(t) = self.queue.items().iter().find(|t| t.video_id == id) {
            return Some(t.clone());
        }
        if let Some(t) = self.live_home_tracks.iter().find(|t| t.video_id == id) {
            return Some(t.clone());
        }
        for sh in &self.live_home_track_shelves {
            if let Some(t) = sh.tracks.iter().find(|t| t.video_id == id) {
                return Some(t.clone());
            }
        }
        if let Some(t) = self.live_explore_tracks.iter().find(|t| t.video_id == id) {
            return Some(t.clone());
        }
        for item in &self.live_suggestions.items {
            if let crate::innertube::SearchSuggestionItem::Track(t) = item
                && t.video_id == id
            {
                return Some(t.clone());
            }
        }
        if let Some(t) = self.live_search_tracks.iter().find(|t| t.video_id == id) {
            return Some(t.clone());
        }
        if let Some(t) = self.live_liked_tracks.iter().find(|t| t.video_id == id) {
            return Some(t.clone());
        }
        if let Some(col) = &self.live_collection
            && let Some(t) = col.tracks.iter().find(|t| t.video_id == id)
        {
            return Some(t.clone());
        }
        if let Some(art) = &self.live_artist {
            if let Some(t) = art.top_songs.iter().find(|t| t.video_id == id) {
                return Some(t.clone());
            }
            if let Some(t) = art.videos.iter().find(|t| t.video_id == id) {
                return Some(t.clone());
            }
        }
        if let Some(t) = self
            .live_collection_suggestions
            .iter()
            .find(|t| t.video_id == id)
        {
            return Some(t.clone());
        }
        if let Some(t) = self.live_history_tracks.iter().find(|t| t.video_id == id) {
            return Some(t.clone());
        }
        if let Some(dl) = self.downloads.iter().find(|d| d.video_id == id) {
            return Some(dl.to_track());
        }
        for c in self
            .live_home_cards
            .iter()
            .chain(self.live_home_card_shelves.iter().flat_map(|s| s.cards.iter()))
            .chain(self.live_explore_cards.iter())
            .chain(self.live_explore_card_shelves.iter().flat_map(|s| s.cards.iter()))
        {
            if c.is_video && c.id == id {
                return Some(Track {
                    video_id: c.id.clone(),
                    title: c.title.clone(),
                    artists: if c.subtitle.trim().is_empty() {
                        Vec::new()
                    } else {
                        vec![c.subtitle.clone()]
                    },
                    album: None,
                    duration_secs: None,
                    thumbnail_url: c.thumbnail_url.clone(),
                    is_video: true,
                });
            }
        }
        self.placeholder
            .as_ref()
            .and_then(|p| p.tracks.iter().find(|(t, _)| t.video_id == id))
            .map(|(t, _)| t.clone())
    }

    pub fn find_transfer_track(&self, video_id: &str) -> Option<Track> {
        let session = self.transfer_session.as_ref()?;
        for row in &session.rows {
            if let Some(cand) = row
                .candidates
                .iter()
                .find(|c| c.track.video_id == video_id)
            {
                return Some(cand.track.clone());
            }
        }
        None
    }

    pub fn transfer_sidebar_badge(&self) -> String {
        match self.transfer_status.as_str() {
            "matching" => {
                if self.transfer_total > 0 {
                    format!("{}/{}", self.transfer_done, self.transfer_total)
                } else {
                    "Reading...".to_string()
                }
            }
            "committing" => "Adding...".to_string(),
            "ready" => {
                if let Some(sess) = &self.transfer_session {
                    let unrev = sess.unreviewed_doubtful_indices().len();
                    if unrev > 0 {
                        format!("Review ({unrev})")
                    } else {
                        "Ready".to_string()
                    }
                } else {
                    String::new()
                }
            }
            _ => String::new(),
        }
    }

    pub fn transfer_progress_ratio(&self) -> f32 {
        match self.transfer_status.as_str() {
            "matching" => {
                if self.transfer_total > 0 {
                    (self.transfer_done as f32 / self.transfer_total as f32).clamp(0.05, 1.0)
                } else {
                    0.12
                }
            }
            "ready" | "committing" | "done" => 1.0,
            _ => 0.0,
        }
    }

    pub fn set_downloads(&mut self, entries: Vec<DownloadEntry>) {
        self.downloaded_ids = entries.iter().map(|e| e.video_id.clone()).collect();
        self.downloads = entries;
    }

    pub fn downloads_summary(&self) -> String {
        if self.downloads.is_empty() {
            return String::new();
        }
        let count = self.downloads.len();
        let total_bytes: u64 = self.downloads.iter().map(|d| d.file_size_bytes).sum();
        let noun = if count == 1 { "track" } else { "tracks" };
        format!("{count} {noun} saved offline ({})", format_bytes(total_bytes))
    }

    pub fn set_buffering(&mut self, buffering: bool) {
        self.is_buffering = buffering;
        self.buffering_since = if buffering {
            Some(std::time::Instant::now())
        } else {
            None
        };
        if !buffering {
            self.buffering_timer_armed = false;
        }
    }

    /// Delays showing "Loading audio stream..." for 400 ms so fast/prefetched starts
    /// never flash over the artist subtitle.
    pub fn show_buffering_indicator(&self) -> bool {
        self.is_buffering
            && self
                .buffering_since
                .is_some_and(|t| t.elapsed() >= std::time::Duration::from_millis(400))
    }

    fn activate_track_state(&mut self, track: Track) {
        if self.preview_enabled {
            self.lyrics_state = LyricsState::Synced {
                lines: build_placeholder_lyrics(&track.title),
                source: "Placeholder",
            };
            self.lyrics_loaded_video_id = track.video_id.clone();
        } else {
            self.lyrics_state = LyricsState::Idle;
            self.lyrics_loaded_video_id.clear();
        }
        self.romanized_video_id.clear();
        self.romanized_lines.clear();
        self.romanize_loading = false;
        self.last_active_lyric_idx = None;
        self.last_active_lyric_progress = -1.0;
        self.live_duration_secs = track.duration_secs;
        self.last_ui_elapsed_secs = None;
        self.last_ui_duration_secs = None;
        self.last_ui_progress_ratio = -1.0;
        self.now_track = Some(track);
        self.queue_page = self
            .queue
            .current_index()
            .map(|i| (i / QUEUE_PAGE_SIZE) + 1)
            .unwrap_or(1);
        self.progress_ratio = 0.0;
        self.elapsed_ms = 0;
        self.elapsed_secs = 0;
        self.is_playing = true;
        self.set_buffering(!self.preview_enabled);
        self.stream_active = true;
        self.seek_hold_until = None;
        self.status_notice.clear();
    }

    /// Plays a clicked track: jumps within the queue if already queued, otherwise starts
    /// a fresh single-track queue so Up Next radio fills automatically.
    pub fn select_track(&mut self, track: Track) {
        let replaced = self.queue.play_or_replace(track.clone());
        if replaced {
            self.autoplay_inflight_seed = None;
        }
        self.activate_track_state(track);
    }

    /// Plays a full collection/album/mix tracklist starting at `start_idx`.
    pub fn play_track_list(&mut self, tracks: Vec<Track>, start_idx: usize) -> Option<Track> {
        self.autoplay_inflight_seed = None;
        let first = self.queue.play_list(tracks, start_idx)?;
        self.activate_track_state(first.clone());
        Some(first)
    }

    pub fn next_queue_video_id(&self) -> Option<String> {
        self.queue.next_video_id()
    }

    /// Transitions cleanly into the dedicated Artist Page loading state.
    pub fn start_loading_artist(&mut self, browse_id: String) {
        self.artist_browse_id = browse_id;
        self.artist_state = "loading".to_string();
        self.artist_error.clear();
        self.live_artist = None;
        self.artist_top_songs_expanded = false;
        self.artist_shelf_scroll_px.clear();
        self.history.navigate("artist");
    }

    /// Returns available playlist choices (`(browse_id, title)`) for Auto-Vibe rule mapping.
    pub fn auto_vibe_playlist_choices(&self) -> Vec<(String, String)> {
        let mut out = vec![("VLLM".to_string(), "Liked Music".to_string())];
        let mut seen = HashSet::new();
        seen.insert("VLLM".to_string());
        for card in &self.live_library_playlists {
            if !card.id.trim().is_empty() && seen.insert(card.id.clone()) {
                out.push((card.id.clone(), card.title.clone()));
            }
        }
        out
    }

    pub fn current_auto_vibe_draft_playlist(&self) -> (String, String) {
        let choices = self.auto_vibe_playlist_choices();
        let idx = self.auto_vibe_draft_playlist_idx % choices.len().max(1);
        choices
            .get(idx)
            .cloned()
            .unwrap_or_else(|| ("VLLM".to_string(), "Liked Music".to_string()))
    }

    /// Returns a radio seed when autoplay is enabled, Up Next has <= 2 remaining tracks,
    /// and no identical fetch is in flight.
    pub fn take_autoplay_seed_if_needed(&mut self) -> Option<String> {
        if self.preview_enabled || !self.config.autoplay_enabled {
            return None;
        }
        let seed = self.queue.autoplay_seed()?;
        if self.autoplay_inflight_seed.as_deref() == Some(seed.as_str()) {
            return None;
        }
        self.autoplay_inflight_seed = Some(seed.clone());
        Some(seed)
    }

    /// Builds either a normal autoplay radio command or a vibe-steered radio command when
    /// the user has active `"More Chill"` / `"More Hype"` steering enabled.
    pub fn autoplay_command_for_seed(&self, seed_video_id: String) -> crate::core::AppCommand {
        if self.queue_vibe == crate::core::queue::RadioVibe::Normal {
            crate::core::AppCommand::LoadAutoplayRadio { seed_video_id }
        } else {
            let (seed_title, seed_artist) = self
                .now_track
                .as_ref()
                .map(|t| (t.title.clone(), t.artists.join(" ")))
                .unwrap_or_default();
            crate::core::AppCommand::SteerAutoplayVibe {
                seed_video_id,
                seed_title,
                seed_artist,
                vibe: self.queue_vibe.as_str().to_string(),
                replace_upcoming: false,
            }
        }
    }

    pub fn advance_after_end(&mut self) -> Option<Track> {
        if let Some(next) = self.queue.advance_after_end() {
            self.activate_track_state(next.clone());
            Some(next)
        } else {
            self.is_playing = false;
            self.set_buffering(false);
            self.stream_active = false;
            self.progress_ratio = 0.0;
            self.elapsed_ms = 0;
            self.elapsed_secs = 0;
            None
        }
    }

    pub fn step_queue(&mut self, delta: isize) -> Option<Track> {
        let next = self.queue.step(delta)?;
        self.activate_track_state(next.clone());
        Some(next)
    }

    /// Auto-fills the playlist transfer name input with `source_title` only when the input
    /// is empty or still matches the last auto-filled value. Any custom user-typed name is
    /// strictly preserved.
    pub fn maybe_autofill_transfer_name(
        &mut self,
        current_input: &str,
        source_title: &str,
    ) -> Option<String> {
        let current = current_input.trim();
        let next = source_title.trim();
        let can_replace = current.is_empty()
            || self
                .transfer_autofilled_name
                .as_deref()
                .is_some_and(|auto| auto == current);
        if !can_replace {
            return None;
        }
        if next.is_empty() {
            self.transfer_autofilled_name = None;
            if !current.is_empty() {
                return Some(String::new());
            }
            return None;
        }
        self.transfer_autofilled_name = Some(next.to_string());
        if current == next {
            None
        } else {
            Some(next.to_string())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nav_history_back_and_forward_works() {
        let mut h = NavHistory::new("home");
        assert_eq!(h.current(), "home");
        assert!(!h.can_go_back());
        assert!(!h.can_go_forward());

        h.navigate("home");
        assert!(!h.can_go_back());

        h.navigate("explore");
        h.navigate("search");
        assert_eq!(h.go_back(), "explore");
        assert!(h.can_go_forward());
        assert_eq!(h.go_back(), "home");
        assert!(!h.can_go_back());

        assert_eq!(h.go_forward(), "explore");
        h.navigate("settings");
        assert!(!h.can_go_forward());
        assert_eq!(h.current(), "settings");
    }

    #[test]
    fn shelf_pagination_caps_at_12_items_in_3x4_columns() {
        let catalog = build_placeholder_catalog();
        assert_eq!(catalog.tracks.len(), 18);

        let (cols_p1, page1, total_pages) = paginate_shelf_3x4(&catalog.tracks, 1);
        assert_eq!(page1, 1);
        assert_eq!(total_pages, 2);
        assert_eq!(cols_p1[0].len(), 4);
        assert_eq!(cols_p1[1].len(), 4);
        assert_eq!(cols_p1[2].len(), 4);

        let (cols_p2, page2, _) = paginate_shelf_3x4(&catalog.tracks, 2);
        assert_eq!(page2, 2);
        assert_eq!(cols_p2[0].len(), 4);
        assert_eq!(cols_p2[1].len(), 2);
        assert_eq!(cols_p2[2].len(), 0);

        let max_visible_thumbs = MIXES_PAGE_SIZE + LISTEN_PAGE_SIZE + 1 + SIDEBAR_PLAYLIST_LIMIT;
        assert!(max_visible_thumbs <= 24);
        assert!(max_visible_thumbs < THUMBNAIL_LRU_CAP);
    }

    #[test]
    fn placeholder_search_and_mood_filtering_works() {
        let catalog = build_placeholder_catalog();
        let focus_tracks = filter_placeholder_by_mood(&catalog.tracks, "Focus");
        assert!(!focus_tracks.is_empty());

        let query_matches = filter_placeholder_by_query(&catalog.tracks, "midnight");
        assert_eq!(query_matches.len(), 1);
        assert!(query_matches[0].title.starts_with("[Placeholder]"));
        assert!(filter_placeholder_by_query(&catalog.tracks, "   ").is_empty());
    }

    #[test]
    fn transfer_autofill_preserves_custom_playlist_name() {
        let mut s = ShellState::new(AppConfig::default());

        // 1. Blank input auto-fills from source playlist title.
        assert_eq!(
            s.maybe_autofill_transfer_name("", "Spotify Chill"),
            Some("Spotify Chill".to_string())
        );

        // 2. Switching to another source playlist while unmodified updates the auto-fill.
        assert_eq!(
            s.maybe_autofill_transfer_name("Spotify Chill", "Spotify Gym"),
            Some("Spotify Gym".to_string())
        );

        // 3. Once the user types a custom name, source progress/ready events must NOT overwrite it.
        assert_eq!(
            s.maybe_autofill_transfer_name("My Custom YTM Mix", "Spotify Gym"),
            None
        );

        // 4. Deselecting a playlist must NOT wipe a custom name either.
        assert_eq!(
            s.maybe_autofill_transfer_name("My Custom YTM Mix", ""),
            None
        );

        // 5. Deselecting when still matching auto-fill clears back to blank.
        assert_eq!(
            s.maybe_autofill_transfer_name("Spotify Gym", ""),
            Some(String::new())
        );
        assert!(s.transfer_autofilled_name.is_none());
    }
}
