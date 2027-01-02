mod callbacks;
pub mod cat_assets;
mod island;
mod island_platform;
mod pet;
mod settings_callbacks;
pub mod state;
pub mod thumbnails;
mod transfer_callbacks;

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::num::NonZeroUsize;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use lru::LruCache;
use slint::{Color, ComponentHandle, Image, ModelRc, SharedString, VecModel};
use tokio::runtime::Handle;
use tokio::sync::mpsc::UnboundedSender;

use crate::audio::player::{
    TICK_INTERVAL_FAST_MS, TICK_INTERVAL_NORMAL_MS, TICK_INTERVAL_TRAY_MS,
};
use crate::core::config::AppConfig;
use crate::core::session::{SavedSession, StartupCache};
use crate::core::{AppCommand, UiEvent, spawn_core};
use crate::innertube::{SearchFilter, ShelfCard, Track};
use crate::integrations::discord_rpc::{DiscordRpcBridge, DiscordRpcConfig};
use crate::integrations::hotkey::{
    GlobalHotkeyBridge, format_hotkey_label, format_hyprland_bind,
};
use crate::integrations::media_controls::{MediaAction, MediaControlsBridge};
use crate::integrations::remote::{
    RemoteAction, RemoteBridge, RemoteLyricLine, RemoteLyricsSnapshot, RemoteQueueEntry,
    RemoteSnapshot, RemoteTrackItem, encode_slint_cover_to_png, generate_pairing_token,
};
use crate::integrations::single_instance::{InstanceCommand, SingleInstanceGuard};
use crate::integrations::tray::{TrayAction, TrayBridge};
use crate::lyrics::{
    LYRIC_TIMING_LEAD_MS, LyricLine, LyricsState, active_line_index, active_line_progress,
};
use crate::ui::callbacks::wire_callbacks;
use crate::ui::island::{
    ActionSink as IslandActionSink, IslandAction, IslandController, sync_island,
    toggle_manual_summon, trigger_track_change_peek,
};
use crate::ui::pet::{DesktopPetController, PetAction, PetActionSink, sync_desktop_pet};
use crate::ui::state::{
    CARD_SHELF_FETCH_WINDOW, COLLECTION_PAGE_SIZE, DOWNLOADS_PAGE_SIZE, EXPLORE_CARD_SHELF_LIMIT,
    HOME_CARD_SHELF_LIMIT, INSPECT_LIST_PAGE_SIZE, LISTEN_PAGE_SIZE, MAX_HOME_CARD_SHELVES,
    MAX_STAGE_THUMB_BUDGET, SEARCH_CARD_SHELF_LIMIT, SIDEBAR_PLAYLIST_LIMIT,
    SPOTIFY_PL_PAGE_SIZE, ShellState, TRANSFER_PAGE_SIZE, filter_placeholder_by_mood,
    filter_placeholder_by_query, format_secs, paginate_flat, paginate_shelf_3x_rows,
    paginate_shelf_3x4, paginate_shelf_4x_rows, paginate_shelf_4x3,
};
use crate::ui::thumbnails::{THUMB_CACHE_CAP, ThumbSize, derive_dynamic_palette};

slint::include_modules!();

const THUMB_RETRY_COOLDOWN: Duration = Duration::from_secs(6);

struct CachedUiImage {
    image: Image,
    ambient_rgb: [u8; 3],
    backdrop: Option<Image>,
}

/// Per-frame hard guard ensuring at most `cap` unique `(url, kind)` keys call
/// `lookup_or_request` against the 32-entry main LRU in any `sync_ui` pass.
/// Because `cap <= THUMB_CACHE_CAP - 3`, an LRU eviction/re-fetch blink loop is
/// mathematically impossible regardless of screen size, scroll position, or drawers.
struct ThumbFetchBudget {
    cap: usize,
    seen: HashSet<(String, ThumbSize)>,
}

impl ThumbFetchBudget {
    fn new(cap: usize) -> Self {
        Self {
            cap,
            seen: HashSet::with_capacity(cap),
        }
    }

    fn allow(&mut self, url: Option<&str>, kind: ThumbSize, allowed: bool) -> bool {
        if !allowed {
            return false;
        }
        let Some(url) = url.map(str::trim).filter(|u| !u.is_empty()) else {
            return false;
        };
        let key = (url.to_string(), kind);
        if self.seen.contains(&key) {
            return true;
        }
        if self.seen.len() < self.cap {
            self.seen.insert(key);
            true
        } else {
            false
        }
    }
}

/// Computes the inclusive-exclusive card index window (`[start, end)`) currently visible
/// horizontally in a `CardCarouselShelf` (`card-width: 196px + 14px spacing = 210px/card`).
fn card_shelf_fetch_window(total_cards: usize, scroll_x_px: f32) -> std::ops::Range<usize> {
    if total_cards <= CARD_SHELF_FETCH_WINDOW {
        return 0..total_cards;
    }
    let raw_start = (scroll_x_px.max(0.0) / 210.0).floor() as usize;
    let start = raw_start.min(total_cards - CARD_SHELF_FETCH_WINDOW);
    start..(start + CARD_SHELF_FETCH_WINDOW)
}

/// UI-thread cache of decoded `slint::Image` handles strictly capped at 32 entries.
pub(super) struct UiImageCache {
    images: LruCache<(String, ThumbSize), CachedUiImage>,
    requested: HashSet<(String, ThumbSize)>,
    failed_until: HashMap<(String, ThumbSize), Instant>,
    /// Local user-set playlist covers (`~/.config/lyra/playlist_covers/<id>.png`), cached
    /// separately so they never compete with the 32-entry thumbnail LRU or re-read disk.
    custom_playlist_covers: HashMap<(String, ThumbSize), Option<Image>>,
    /// Remote YouTube Music covers for the <= 5 pinned sidebar playlists (`~46 KB` total),
    /// kept outside the 32-entry stage LRU so sidebar icons never evict Home/Explore cards.
    sidebar_remote_covers: HashMap<(String, ThumbSize), Image>,
    sidebar_requested: HashSet<(String, ThumbSize)>,
}

impl UiImageCache {
    fn new() -> Self {
        let cap = NonZeroUsize::new(THUMB_CACHE_CAP).expect("non-zero cap");
        Self {
            images: LruCache::new(cap),
            requested: HashSet::new(),
            failed_until: HashMap::new(),
            custom_playlist_covers: HashMap::new(),
            sidebar_remote_covers: HashMap::new(),
            sidebar_requested: HashSet::new(),
        }
    }

    fn lookup_or_request_sidebar_cover(
        &mut self,
        url: Option<&str>,
        kind: ThumbSize,
        fetch_missing: bool,
        cmd_tx: &UnboundedSender<AppCommand>,
    ) -> Option<Image> {
        let url = url?.trim();
        if url.is_empty() {
            return None;
        }
        let key = (url.to_string(), kind);
        if let Some(img) = self.sidebar_remote_covers.get(&key) {
            return Some(img.clone());
        }
        if let Some(entry) = self.images.peek(&key) {
            if self.sidebar_remote_covers.len() < SIDEBAR_PLAYLIST_LIMIT + 2 {
                self.sidebar_remote_covers
                    .insert(key, entry.image.clone());
            }
            return Some(entry.image.clone());
        }
        if !fetch_missing {
            return None;
        }
        let now = Instant::now();
        if let Some(&until) = self.failed_until.get(&key) {
            if now < until {
                return None;
            }
            self.failed_until.remove(&key);
        }
        if self.sidebar_requested.insert(key.clone()) && !self.requested.contains(&key) {
            let _ = cmd_tx.send(AppCommand::FetchThumb {
                url: key.0,
                kind: key.1,
            });
        }
        None
    }

    fn has_pending_requests(&self) -> bool {
        !self.requested.is_empty() || !self.sidebar_requested.is_empty()
    }

    fn lookup_custom_playlist_cover(&mut self, playlist_id: &str, kind: ThumbSize) -> Option<Image> {
        let key = (playlist_id.to_string(), kind);
        if let Some(cached) = self.custom_playlist_covers.get(&key) {
            return cached.clone();
        }
        let decoded = crate::core::load_custom_playlist_cover_bytes(playlist_id)
            .and_then(|bytes| thumbnails::decode_and_downscale(&bytes, kind).ok())
            .map(|t| t.to_slint_image());
        self.custom_playlist_covers.insert(key, decoded.clone());
        decoded
    }

    fn invalidate_custom_playlist_cover(&mut self, playlist_id: &str) {
        self.custom_playlist_covers
            .retain(|(id, _), _| id != playlist_id);
    }

    /// Reads an already-decoded thumbnail without mutating LRU recency so off-screen
    /// views/queues never evict visible thumbnails.
    fn lookup_cached_only(&self, url: Option<&str>, kind: ThumbSize) -> Option<Image> {
        let url = url?.trim();
        if url.is_empty() {
            return None;
        }
        let key = (url.to_string(), kind);
        self.images.peek(&key).map(|entry| entry.image.clone())
    }

    fn lookup_ambient_rgb(&self, url: Option<&str>, kind: ThumbSize) -> Option<[u8; 3]> {
        let url = url?.trim();
        if url.is_empty() {
            return None;
        }
        let key = (url.to_string(), kind);
        self.images.peek(&key).map(|entry| entry.ambient_rgb)
    }

    fn lookup_backdrop(&self, url: Option<&str>, kind: ThumbSize) -> Option<Image> {
        let url = url?.trim();
        if url.is_empty() {
            return None;
        }
        let key = (url.to_string(), kind);
        self.images
            .peek(&key)
            .and_then(|entry| entry.backdrop.clone())
    }

    fn lookup_or_request(
        &mut self,
        url: Option<&str>,
        kind: ThumbSize,
        cmd_tx: &UnboundedSender<AppCommand>,
    ) -> Option<Image> {
        let url = url?.trim();
        if url.is_empty() {
            return None;
        }
        let key = (url.to_string(), kind);
        if let Some(entry) = self.images.get(&key) {
            return Some(entry.image.clone());
        }
        let now = Instant::now();
        if let Some(&until) = self.failed_until.get(&key) {
            if now < until {
                return None;
            }
            self.failed_until.remove(&key);
        }
        if self.requested.insert(key.clone()) {
            let _ = cmd_tx.send(AppCommand::FetchThumb {
                url: key.0,
                kind: key.1,
            });
        }
        None
    }

    fn insert(
        &mut self,
        url: String,
        kind: ThumbSize,
        image: Image,
        ambient_rgb: [u8; 3],
        backdrop: Option<Image>,
    ) {
        let key = (url, kind);
        let for_stage = self.requested.remove(&key);
        let for_sidebar = self.sidebar_requested.remove(&key);
        self.failed_until.remove(&key);
        if for_sidebar {
            if self.sidebar_remote_covers.len() >= SIDEBAR_PLAYLIST_LIMIT + 2
                && !self.sidebar_remote_covers.contains_key(&key)
            {
                self.sidebar_remote_covers.clear();
            }
            self.sidebar_remote_covers.insert(key.clone(), image.clone());
        }
        if for_stage || !for_sidebar {
            self.images.put(
                key,
                CachedUiImage {
                    image,
                    ambient_rgb,
                    backdrop,
                },
            );
        }
    }

    fn mark_failed(&mut self, url: String, kind: ThumbSize) {
        let key = (url, kind);
        self.requested.remove(&key);
        self.sidebar_requested.remove(&key);
        self.failed_until
            .insert(key, Instant::now() + THUMB_RETRY_COOLDOWN);
    }

    fn clear_inflight(&mut self, url: String, kind: ThumbSize) {
        let key = (url, kind);
        self.requested.remove(&key);
        self.sidebar_requested.remove(&key);
    }

    pub(super) fn clear_failures(&mut self) {
        self.failed_until.clear();
    }

    /// Drops every cached decoded `slint::Image` (invoked when hiding to the system tray).
    pub(super) fn clear_all(&mut self) {
        self.images.clear();
        self.requested.clear();
        self.failed_until.clear();
        self.custom_playlist_covers.clear();
        self.sidebar_remote_covers.clear();
        self.sidebar_requested.clear();
    }

    /// Evicts Spicy Lyrics cover buffers when leaving Lyrics or toggling HD covers
    /// so past song covers never accumulate inside the 32-entry LRU.
    pub(super) fn evict_large_covers(&mut self) -> bool {
        let large_keys: Vec<(String, ThumbSize)> = self
            .images
            .iter()
            .filter(|((_, kind), _)| kind.is_lyrics_cover())
            .map(|(k, _)| k.clone())
            .collect();
        let evicted = !large_keys.is_empty();
        for key in large_keys {
            self.images.pop(&key);
        }
        evicted
    }

    /// Evicts card shelf cover buffers when switching views or toggling HD thumbnails so
    /// off-screen Home/Explore/Library album cards never linger in RAM.
    pub(super) fn evict_card_thumbs(&mut self) -> bool {
        let card_keys: Vec<(String, ThumbSize)> = self
            .images
            .iter()
            .filter(|((_, kind), _)| {
                matches!(kind, ThumbSize::Cover(_)) && !kind.is_lyrics_cover()
            })
            .map(|(k, _)| k.clone())
            .collect();
        let evicted = !card_keys.is_empty();
        for key in card_keys {
            self.images.pop(&key);
        }
        evicted
    }

    /// Evicts Spotify/Apple transfer source covers when leaving Transfer Studio so they
    /// never occupy LRU slots or resident RAM during regular playback.
    fn evict_transfer_covers(&mut self) -> bool {
        let transfer_keys: Vec<(String, ThumbSize)> = self
            .images
            .iter()
            .filter(|((url, _), _)| {
                url.contains("scdn.co")
                    || url.contains("spotifycdn.com")
                    || url.contains("mzstatic.com")
            })
            .map(|(k, _)| k.clone())
            .collect();
        let evicted = !transfer_keys.is_empty();
        for key in transfer_keys {
            self.images.pop(&key);
        }
        evicted
    }
}

/// Persistent Slint `VecModel` handles bound once to `AppWindow` so rows update in-place
/// via `set_row_data` without tearing down `TouchArea`s mid-click or blinking.
pub(super) struct UiModels {
    mood_labels: Rc<VecModel<SharedString>>,
    mixes_col_1: Rc<VecModel<TrackItem>>,
    mixes_col_2: Rc<VecModel<TrackItem>>,
    mixes_col_3: Rc<VecModel<TrackItem>>,
    mixes_col_4: Rc<VecModel<TrackItem>>,
    listen_again_cards: Rc<VecModel<ShelfCardItem>>,
    home_tracks_2_col_1: Rc<VecModel<TrackItem>>,
    home_tracks_2_col_2: Rc<VecModel<TrackItem>>,
    home_tracks_2_col_3: Rc<VecModel<TrackItem>>,
    home_tracks_2_col_4: Rc<VecModel<TrackItem>>,
    home_extra_shelves: Rc<VecModel<HomeCardShelfItem>>,
    /// Persistent per-shelf inner `VecModel`s so thumbnail arrivals update cards in-place
    /// without replacing `HomeCardShelfItem` / tearing down `CardCarouselShelf` widgets or
    /// resetting horizontal `scroll-x`.
    home_extra_card_models: RefCell<Vec<Rc<VecModel<ShelfCardItem>>>>,
    explore_cards: Rc<VecModel<ShelfCardItem>>,
    explore_col_1: Rc<VecModel<TrackItem>>,
    explore_col_2: Rc<VecModel<TrackItem>>,
    explore_col_3: Rc<VecModel<TrackItem>>,
    explore_cards_2: Rc<VecModel<ShelfCardItem>>,
    suggestion_queries: Rc<VecModel<SearchSuggestionQueryItem>>,
    suggestion_entities: Rc<VecModel<SearchSuggestionEntityItem>>,
    library_col_1: Rc<VecModel<TrackItem>>,
    library_col_2: Rc<VecModel<TrackItem>>,
    library_col_3: Rc<VecModel<TrackItem>>,
    library_playlists: Rc<VecModel<ShelfCardItem>>,
    history_col_1: Rc<VecModel<TrackItem>>,
    history_col_2: Rc<VecModel<TrackItem>>,
    history_col_3: Rc<VecModel<TrackItem>>,
    download_items: Rc<VecModel<TrackItem>>,
    collection_tracks: Rc<VecModel<TrackItem>>,
    collection_suggestions: Rc<VecModel<TrackItem>>,
    artist_top_songs: Rc<VecModel<TrackItem>>,
    artist_albums: Rc<VecModel<ShelfCardItem>>,
    artist_singles: Rc<VecModel<ShelfCardItem>>,
    artist_videos: Rc<VecModel<TrackItem>>,
    artist_featured_on: Rc<VecModel<ShelfCardItem>>,
    artist_related: Rc<VecModel<ShelfCardItem>>,
    sidebar_playlists: Rc<VecModel<PlaylistNavItem>>,
    menu_playlists: Rc<VecModel<PlaylistNavItem>>,
    search_top_songs: Rc<VecModel<TrackItem>>,
    search_more_col_1: Rc<VecModel<TrackItem>>,
    search_more_col_2: Rc<VecModel<TrackItem>>,
    search_cards: Rc<VecModel<ShelfCardItem>>,
    queue_items: Rc<VecModel<TrackItem>>,
    lyric_lines: Rc<VecModel<LyricLineItem>>,
    account_channels: Rc<VecModel<AccountChannelItem>>,
    transfer_rows: Rc<VecModel<TransferRowItem>>,
    inspect_master_rows: Rc<VecModel<TransferRowItem>>,
    inspect_candidates: Rc<VecModel<TransferCandidateItem>>,
    spotify_playlists: Rc<VecModel<SpotifyPlaylistItem>>,
    pub(super) settings_tab_vis: Rc<VecModel<bool>>,
    whats_new_notes: Rc<VecModel<SharedString>>,
}

impl UiModels {
    fn attach(app: &AppWindow) -> Rc<Self> {
        let m = Rc::new(Self {
            mood_labels: Rc::new(VecModel::default()),
            mixes_col_1: Rc::new(VecModel::default()),
            mixes_col_2: Rc::new(VecModel::default()),
            mixes_col_3: Rc::new(VecModel::default()),
            mixes_col_4: Rc::new(VecModel::default()),
            listen_again_cards: Rc::new(VecModel::default()),
            home_tracks_2_col_1: Rc::new(VecModel::default()),
            home_tracks_2_col_2: Rc::new(VecModel::default()),
            home_tracks_2_col_3: Rc::new(VecModel::default()),
            home_tracks_2_col_4: Rc::new(VecModel::default()),
            home_extra_shelves: Rc::new(VecModel::default()),
            home_extra_card_models: RefCell::new(Vec::new()),
            explore_cards: Rc::new(VecModel::default()),
            explore_col_1: Rc::new(VecModel::default()),
            explore_col_2: Rc::new(VecModel::default()),
            explore_col_3: Rc::new(VecModel::default()),
            explore_cards_2: Rc::new(VecModel::default()),
            suggestion_queries: Rc::new(VecModel::default()),
            suggestion_entities: Rc::new(VecModel::default()),
            library_col_1: Rc::new(VecModel::default()),
            library_col_2: Rc::new(VecModel::default()),
            library_col_3: Rc::new(VecModel::default()),
            library_playlists: Rc::new(VecModel::default()),
            history_col_1: Rc::new(VecModel::default()),
            history_col_2: Rc::new(VecModel::default()),
            history_col_3: Rc::new(VecModel::default()),
            download_items: Rc::new(VecModel::default()),
            collection_tracks: Rc::new(VecModel::default()),
            collection_suggestions: Rc::new(VecModel::default()),
            artist_top_songs: Rc::new(VecModel::default()),
            artist_albums: Rc::new(VecModel::default()),
            artist_singles: Rc::new(VecModel::default()),
            artist_videos: Rc::new(VecModel::default()),
            artist_featured_on: Rc::new(VecModel::default()),
            artist_related: Rc::new(VecModel::default()),
            sidebar_playlists: Rc::new(VecModel::default()),
            menu_playlists: Rc::new(VecModel::default()),
            search_top_songs: Rc::new(VecModel::default()),
            search_more_col_1: Rc::new(VecModel::default()),
            search_more_col_2: Rc::new(VecModel::default()),
            search_cards: Rc::new(VecModel::default()),
            queue_items: Rc::new(VecModel::default()),
            lyric_lines: Rc::new(VecModel::default()),
            account_channels: Rc::new(VecModel::default()),
            transfer_rows: Rc::new(VecModel::default()),
            inspect_master_rows: Rc::new(VecModel::default()),
            inspect_candidates: Rc::new(VecModel::default()),
            spotify_playlists: Rc::new(VecModel::default()),
            settings_tab_vis: Rc::new(VecModel::from(vec![true; 14])),
            whats_new_notes: Rc::new(VecModel::default()),
        });
        app.set_mood_labels(ModelRc::from(m.mood_labels.clone()));
        app.set_mixes_col_1(ModelRc::from(m.mixes_col_1.clone()));
        app.set_mixes_col_2(ModelRc::from(m.mixes_col_2.clone()));
        app.set_mixes_col_3(ModelRc::from(m.mixes_col_3.clone()));
        app.set_mixes_col_4(ModelRc::from(m.mixes_col_4.clone()));
        app.set_listen_again_cards(ModelRc::from(m.listen_again_cards.clone()));
        app.set_home_tracks_2_col_1(ModelRc::from(m.home_tracks_2_col_1.clone()));
        app.set_home_tracks_2_col_2(ModelRc::from(m.home_tracks_2_col_2.clone()));
        app.set_home_tracks_2_col_3(ModelRc::from(m.home_tracks_2_col_3.clone()));
        app.set_home_tracks_2_col_4(ModelRc::from(m.home_tracks_2_col_4.clone()));
        app.set_home_extra_shelves(ModelRc::from(m.home_extra_shelves.clone()));
        app.set_explore_cards(ModelRc::from(m.explore_cards.clone()));
        app.set_explore_col_1(ModelRc::from(m.explore_col_1.clone()));
        app.set_explore_col_2(ModelRc::from(m.explore_col_2.clone()));
        app.set_explore_col_3(ModelRc::from(m.explore_col_3.clone()));
        app.set_explore_cards_2(ModelRc::from(m.explore_cards_2.clone()));
        app.set_suggestion_queries(ModelRc::from(m.suggestion_queries.clone()));
        app.set_suggestion_entities(ModelRc::from(m.suggestion_entities.clone()));
        app.set_library_col_1(ModelRc::from(m.library_col_1.clone()));
        app.set_library_col_2(ModelRc::from(m.library_col_2.clone()));
        app.set_library_col_3(ModelRc::from(m.library_col_3.clone()));
        app.set_library_playlists(ModelRc::from(m.library_playlists.clone()));
        app.set_history_col_1(ModelRc::from(m.history_col_1.clone()));
        app.set_history_col_2(ModelRc::from(m.history_col_2.clone()));
        app.set_history_col_3(ModelRc::from(m.history_col_3.clone()));
        app.set_download_items(ModelRc::from(m.download_items.clone()));
        app.set_collection_tracks(ModelRc::from(m.collection_tracks.clone()));
        app.set_collection_suggestions(ModelRc::from(m.collection_suggestions.clone()));
        app.set_artist_top_songs(ModelRc::from(m.artist_top_songs.clone()));
        app.set_artist_albums(ModelRc::from(m.artist_albums.clone()));
        app.set_artist_singles(ModelRc::from(m.artist_singles.clone()));
        app.set_artist_videos(ModelRc::from(m.artist_videos.clone()));
        app.set_artist_featured_on(ModelRc::from(m.artist_featured_on.clone()));
        app.set_artist_related(ModelRc::from(m.artist_related.clone()));
        app.set_sidebar_playlists(ModelRc::from(m.sidebar_playlists.clone()));
        app.set_menu_playlists(ModelRc::from(m.menu_playlists.clone()));
        app.set_search_top_songs(ModelRc::from(m.search_top_songs.clone()));
        app.set_search_more_col_1(ModelRc::from(m.search_more_col_1.clone()));
        app.set_search_more_col_2(ModelRc::from(m.search_more_col_2.clone()));
        app.set_search_cards(ModelRc::from(m.search_cards.clone()));
        app.set_queue_items(ModelRc::from(m.queue_items.clone()));
        app.set_lyric_lines(ModelRc::from(m.lyric_lines.clone()));
        app.set_account_channels(ModelRc::from(m.account_channels.clone()));
        app.set_transfer_rows(ModelRc::from(m.transfer_rows.clone()));
        app.set_inspect_master_rows(ModelRc::from(m.inspect_master_rows.clone()));
        app.set_inspect_candidates(ModelRc::from(m.inspect_candidates.clone()));
        app.set_spotify_playlists(ModelRc::from(m.spotify_playlists.clone()));
        app.set_settings_tab_vis(ModelRc::from(m.settings_tab_vis.clone()));
        app.set_whats_new_notes(ModelRc::from(m.whats_new_notes.clone()));
        m
    }

    fn clear_all_for_tray(&self) {
        clear_vec_model_if_nonempty(&self.mixes_col_1);
        clear_vec_model_if_nonempty(&self.mixes_col_2);
        clear_vec_model_if_nonempty(&self.mixes_col_3);
        clear_vec_model_if_nonempty(&self.mixes_col_4);
        clear_vec_model_if_nonempty(&self.listen_again_cards);
        clear_vec_model_if_nonempty(&self.home_tracks_2_col_1);
        clear_vec_model_if_nonempty(&self.home_tracks_2_col_2);
        clear_vec_model_if_nonempty(&self.home_tracks_2_col_3);
        clear_vec_model_if_nonempty(&self.home_tracks_2_col_4);
        clear_vec_model_if_nonempty(&self.home_extra_shelves);
        self.home_extra_card_models.borrow_mut().clear();
        clear_vec_model_if_nonempty(&self.explore_cards);
        clear_vec_model_if_nonempty(&self.explore_col_1);
        clear_vec_model_if_nonempty(&self.explore_col_2);
        clear_vec_model_if_nonempty(&self.explore_col_3);
        clear_vec_model_if_nonempty(&self.explore_cards_2);
        clear_vec_model_if_nonempty(&self.suggestion_queries);
        clear_vec_model_if_nonempty(&self.suggestion_entities);
        clear_vec_model_if_nonempty(&self.library_col_1);
        clear_vec_model_if_nonempty(&self.library_col_2);
        clear_vec_model_if_nonempty(&self.library_col_3);
        clear_vec_model_if_nonempty(&self.library_playlists);
        clear_vec_model_if_nonempty(&self.history_col_1);
        clear_vec_model_if_nonempty(&self.history_col_2);
        clear_vec_model_if_nonempty(&self.history_col_3);
        clear_vec_model_if_nonempty(&self.download_items);
        clear_vec_model_if_nonempty(&self.collection_tracks);
        clear_vec_model_if_nonempty(&self.collection_suggestions);
        clear_vec_model_if_nonempty(&self.artist_top_songs);
        clear_vec_model_if_nonempty(&self.artist_albums);
        clear_vec_model_if_nonempty(&self.artist_singles);
        clear_vec_model_if_nonempty(&self.artist_videos);
        clear_vec_model_if_nonempty(&self.artist_featured_on);
        clear_vec_model_if_nonempty(&self.artist_related);
        clear_vec_model_if_nonempty(&self.sidebar_playlists);
        clear_vec_model_if_nonempty(&self.menu_playlists);
        clear_vec_model_if_nonempty(&self.search_top_songs);
        clear_vec_model_if_nonempty(&self.search_more_col_1);
        clear_vec_model_if_nonempty(&self.search_more_col_2);
        clear_vec_model_if_nonempty(&self.search_cards);
        clear_vec_model_if_nonempty(&self.queue_items);
        clear_vec_model_if_nonempty(&self.lyric_lines);
        clear_vec_model_if_nonempty(&self.account_channels);
        clear_vec_model_if_nonempty(&self.transfer_rows);
        clear_vec_model_if_nonempty(&self.inspect_master_rows);
        clear_vec_model_if_nonempty(&self.inspect_candidates);
        clear_vec_model_if_nonempty(&self.spotify_playlists);
        clear_vec_model_if_nonempty(&self.whats_new_notes);
    }
}

fn clear_vec_model_if_nonempty<T: Clone + 'static>(model: &VecModel<T>) -> bool {
    use slint::Model;
    let count = model.row_count();
    if count == 0 {
        return false;
    }
    for i in (0..count).rev() {
        model.remove(i);
    }
    true
}

fn sync_vec_model<T: Clone + PartialEq + 'static>(model: &VecModel<T>, next: &[T]) -> bool {
    use slint::Model;
    let old_len = model.row_count();
    let new_len = next.len();
    let shared = old_len.min(new_len);
    let mut changed = old_len != new_len;
    for (i, item) in next.iter().take(shared).enumerate() {
        if model.row_data(i).as_ref() != Some(item) {
            model.set_row_data(i, item.clone());
            changed = true;
        }
    }
    for item in next.iter().skip(old_len) {
        model.push(item.clone());
    }
    for _ in new_len..old_len {
        let last = model.row_count() - 1;
        model.remove(last);
    }
    changed
}

pub fn run(
    rt: &Handle,
    initial_config: AppConfig,
    mut instance_guard: SingleInstanceGuard,
) -> Result<(), Box<dyn std::error::Error>> {
    let _ = island_platform::install_platform();
    let app = AppWindow::new()?;
    let mut initial_state = ShellState::new(initial_config.clone());
    if let Some(saved) = SavedSession::load() {
        initial_state.restore_saved_session(saved);
    }
    let has_local_cookies =
        crate::auth::load_local_cookies_sync(&initial_config.cookies_file).is_some();
    initial_state.restore_startup_cache(StartupCache::load(), has_local_cookies);
    if has_local_cookies {
        reload_cached_account_avatar(&app, true);
    }
    let state = Rc::new(RefCell::new(initial_state));
    let img_cache = Rc::new(RefCell::new(UiImageCache::new()));
    let models = UiModels::attach(&app);

    app.set_dark_mode(initial_config.dark_mode);
    app.set_glass_mode(initial_config.glass_mode);
    app.set_sidebar_collapsed(initial_config.sidebar_collapsed);
    app.set_nav_layout(SharedString::from(&initial_config.nav_layout));
    app.set_app_icon_pack(SharedString::from(&initial_config.app_icon_pack));
    app.set_dynamic_color(initial_config.dynamic_color);
    app.set_cat_icons(initial_config.cat_icons);
    app.set_hq_thumbnails(initial_config.hq_thumbnails);
    app.set_smooth_scrolling(initial_config.smooth_scrolling);
    app.set_device_profile_note(SharedString::from(
        crate::core::config::device_profile_summary(),
    ));
    app.set_yt_dlp_path(SharedString::from(&initial_config.yt_dlp_path));
    app.set_cookies_from_browser(SharedString::from(&initial_config.cookies_from_browser));
    app.set_cookies_file(SharedString::from(&initial_config.cookies_file));
    app.set_autoplay_enabled(initial_config.autoplay_enabled);
    app.set_prefer_hls(initial_config.prefer_hls);
    app.set_crossfade_secs(i32::from(initial_config.crossfade_secs));
    app.set_auto_vibe_enabled(initial_config.auto_vibe_enabled);
    let initial_av_rules: Vec<AutoVibeRuleItem> = initial_config
        .auto_vibe_rules
        .iter()
        .map(|r| AutoVibeRuleItem {
            app_match: SharedString::from(&r.app_match),
            playlist_id: SharedString::from(&r.playlist_id),
            playlist_title: SharedString::from(&r.playlist_title),
            shuffle: r.shuffle,
        })
        .collect();
    app.set_auto_vibe_rules(ModelRc::new(VecModel::from(initial_av_rules)));
    app.set_auto_duck_enabled(initial_config.auto_duck_enabled);
    app.set_auto_duck_level(initial_config.auto_duck_level);
    app.set_auto_duck_mode(SharedString::from(&initial_config.auto_duck_mode));
    app.set_lyrics_autoscroll(initial_config.lyrics_autoscroll);
    app.set_lyrics_show_instrumental(initial_config.lyrics_show_instrumental);
    app.set_lyrics_romanize(initial_config.lyrics_romanize);
    app.set_close_to_tray(initial_config.close_to_tray);
    app.set_island_enabled(initial_config.island_enabled);
    app.set_island_floating(initial_config.island_floating);
    app.set_island_smart_hide(initial_config.island_smart_hide);
    app.set_island_game_mode(SharedString::from(&initial_config.island_game_mode));
    app.set_island_hotkey(SharedString::from(&initial_config.island_hotkey));
    app.set_island_hotkey_label(SharedString::from(format_hotkey_label(
        &initial_config.island_hotkey,
    )));
    app.set_island_hyprland_bind(SharedString::from(format_hyprland_bind(
        &initial_config.island_hotkey,
    )));
    app.set_island_show_linux_bind(cfg!(target_os = "linux"));
    app.set_island_track_peek(initial_config.island_track_peek);
    app.set_island_game_click_through(initial_config.island_game_click_through);
    app.set_island_auto_hide_paused(initial_config.island_auto_hide_paused);
    app.set_island_position(SharedString::from(&initial_config.island_position));
    app.set_island_theme(SharedString::from(&initial_config.island_theme));
    app.set_island_glass_style(SharedString::from(&initial_config.island_glass_style));
    app.set_island_opacity(initial_config.island_opacity);
    app.set_island_scale(initial_config.island_scale);
    app.set_island_blur_mode(SharedString::from(&initial_config.island_blur_mode));
    app.set_pet_enabled(initial_config.pet_enabled);
    app.set_pet_coat(SharedString::from(&initial_config.pet_coat));
    app.set_pet_mode(SharedString::from(&initial_config.pet_mode));
    app.set_pet_corner(SharedString::from(&initial_config.pet_corner));
    app.set_pet_size(SharedString::from(&initial_config.pet_size));
    app.set_pet_hide_in_games(initial_config.pet_hide_in_games);
    app.set_pet_click_through(initial_config.pet_click_through);
    app.set_remote_enabled(initial_config.remote_enabled);
    app.set_remote_port_text(SharedString::from(initial_config.remote_port.to_string()));
    app.set_app_version(SharedString::from(crate::core::updater::CURRENT_VERSION));
    app.set_auto_check_updates(initial_config.auto_check_updates);
    app.set_update_channel(SharedString::from(&initial_config.update_channel));
    app.set_update_channel_hint(SharedString::from(
        crate::core::updater::update_channel_hint(),
    ));
    app.set_update_default_summary(SharedString::from(
        crate::core::updater::default_update_summary(),
    ));
    app.set_discord_rpc_enabled(initial_config.discord_rpc_enabled);
    app.set_discord_show_paused(initial_config.discord_show_paused);
    app.set_discord_hide_details(initial_config.discord_hide_details);
    app.set_discord_show_logo(initial_config.discord_show_logo);
    app.set_discord_logo_url(SharedString::from(&initial_config.discord_logo_url));
    app.set_discord_show_button(initial_config.discord_show_button);
    app.set_discord_app_name_mode(SharedString::from(&initial_config.discord_app_name_mode));
    app.set_discord_custom_app_name(SharedString::from(&initial_config.discord_custom_app_name));
    app.set_discord_status_text(SharedString::from(&initial_config.discord_status_text));
    app.set_discord_client_id(SharedString::from(&initial_config.discord_client_id));
    app.set_volume_ratio(initial_config.volume);

    let initial_scale = app.window().scale_factor().max(1.0);
    cat_assets::load_cat_assets(&app, initial_scale, &initial_config.app_icon_pack);

    let (ui_tx, ui_rx) = tokio::sync::mpsc::unbounded_channel::<UiEvent>();
    let drain_scheduled = Arc::new(AtomicBool::new(false));

    #[cfg(not(target_os = "windows"))]
    let media_controls = {
        let ui_tx_media = ui_tx.clone();
        let weak_for_media = app.as_weak();
        let sched_media = Arc::clone(&drain_scheduled);
        Rc::new(RefCell::new(MediaControlsBridge::try_new(
            None,
            move |action| {
                let _ = ui_tx_media.send(UiEvent::MediaControl(action));
                if !sched_media.swap(true, Ordering::AcqRel) {
                    let weak = weak_for_media.clone();
                    let _ = slint::invoke_from_event_loop(move || {
                        if let Some(app) = weak.upgrade() {
                            app.invoke_drain_ui_events();
                        }
                    });
                }
            },
        )))
    };

    #[cfg(target_os = "windows")]
    let (media_controls, ui_tx_media_win, sched_media_win) = (
        Rc::new(RefCell::new(None::<MediaControlsBridge>)),
        ui_tx.clone(),
        Arc::clone(&drain_scheduled),
    );

    let discord_rpc = Rc::new(RefCell::new(DiscordRpcBridge::new(
        DiscordRpcConfig::from_app_config(&initial_config),
    )));

    let ui_tx_instance = ui_tx.clone();
    let weak_for_instance = app.as_weak();
    let sched_instance = Arc::clone(&drain_scheduled);
    instance_guard.start_listener(move |cmd| {
        let ev = match cmd {
            InstanceCommand::ShowWindow => UiEvent::ActivateWindow,
            InstanceCommand::ToggleIsland => UiEvent::ToggleIslandHotkey,
        };
        let _ = ui_tx_instance.send(ev);
        if !sched_instance.swap(true, Ordering::AcqRel) {
            let weak = weak_for_instance.clone();
            let _ = slint::invoke_from_event_loop(move || {
                if let Some(app) = weak.upgrade() {
                    app.invoke_drain_ui_events();
                }
            });
        }
    });

    let ui_tx_remote = ui_tx.clone();
    let weak_for_remote = app.as_weak();
    let sched_remote = Arc::clone(&drain_scheduled);
    let remote_bridge = Rc::new(RefCell::new(RemoteBridge::new(move |action| {
        let _ = ui_tx_remote.send(UiEvent::RemoteControl(action));
        if !sched_remote.swap(true, Ordering::AcqRel) {
            let weak = weak_for_remote.clone();
            let _ = slint::invoke_from_event_loop(move || {
                if let Some(app) = weak.upgrade() {
                    app.invoke_drain_ui_events();
                }
            });
        }
    })));
    if initial_config.remote_enabled {
        let token = {
            let mut s = state.borrow_mut();
            if s.config.remote_token.trim().is_empty() {
                s.config.remote_token = generate_pairing_token();
            }
            s.config.remote_token.clone()
        };
        remote_bridge
            .borrow_mut()
            .sync(true, initial_config.remote_port, &token);
    }

    let ui_tx_hotkey = ui_tx.clone();
    let weak_for_hotkey = app.as_weak();
    let sched_hotkey = Arc::clone(&drain_scheduled);
    let hotkey_bridge = Rc::new(RefCell::new(GlobalHotkeyBridge::new(
        &initial_config.island_hotkey,
        initial_config.island_enabled,
        move || {
            let _ = ui_tx_hotkey.send(UiEvent::ToggleIslandHotkey);
            if !sched_hotkey.swap(true, Ordering::AcqRel) {
                let weak = weak_for_hotkey.clone();
                let _ = slint::invoke_from_event_loop(move || {
                    if let Some(app) = weak.upgrade() {
                        app.invoke_drain_ui_events();
                    }
                });
            }
        },
    )));

    let ui_tx_tray = ui_tx.clone();
    let weak_for_tray = app.as_weak();
    let sched_tray = Arc::clone(&drain_scheduled);
    let tray_bridge = Rc::new(TrayBridge::spawn(
        rt,
        &initial_config.app_icon_pack,
        move |action| {
            let _ = ui_tx_tray.send(UiEvent::TrayControl(action));
            if !sched_tray.swap(true, Ordering::AcqRel) {
                let weak = weak_for_tray.clone();
                let _ = slint::invoke_from_event_loop(move || {
                    if let Some(app) = weak.upgrade() {
                        app.invoke_drain_ui_events();
                    }
                });
            }
        },
    ));

    let weak_for_events = app.as_weak();
    let sched_events = Arc::clone(&drain_scheduled);
    let cmd_tx = spawn_core(rt, &initial_config, move |event| {
        let _ = ui_tx.send(event);
        if !sched_events.swap(true, Ordering::AcqRel) {
            let weak = weak_for_events.clone();
            let _ = slint::invoke_from_event_loop(move || {
                if let Some(app) = weak.upgrade() {
                    app.invoke_drain_ui_events();
                }
            });
        }
    });

    let island = Rc::new(RefCell::new(IslandController::new()));
    let desktop_pet = Rc::new(RefCell::new(DesktopPetController::new(Rc::downgrade(
        &island,
    ))));
    let pet_sink: PetActionSink = {
        let weak = app.as_weak();
        let state = Rc::clone(&state);
        let media = Rc::clone(&media_controls);
        let discord = Rc::clone(&discord_rpc);
        let pet_ref = Rc::clone(&desktop_pet);
        let tx = cmd_tx.clone();
        let self_slot: Rc<RefCell<Option<PetActionSink>>> = Rc::new(RefCell::new(None));
        let slot_cb = Rc::clone(&self_slot);
        let sink: PetActionSink = Rc::new(move |action: PetAction| {
            let Some(app) = weak.upgrade() else {
                return;
            };
            let sink_clone = slot_cb.borrow().clone();
            match action {
                PetAction::TogglePlay => {
                    let mut s = state.borrow_mut();
                    let _ = apply_media_action(&mut s, &tx, MediaAction::Toggle);
                    sync_media_controls(&s, &mut media.borrow_mut(), true);
                    sync_discord_rpc(&s, &mut discord.borrow_mut());
                    if let Some(sk) = sink_clone.as_ref() {
                        sync_desktop_pet(&pet_ref, &s, sk);
                    }
                    app.set_is_playing(s.is_playing);
                }
                PetAction::NextTrack => {
                    let mut s = state.borrow_mut();
                    let _ = apply_media_action(&mut s, &tx, MediaAction::Next);
                    sync_media_controls(&s, &mut media.borrow_mut(), true);
                    sync_discord_rpc(&s, &mut discord.borrow_mut());
                    if let Some(sk) = sink_clone.as_ref() {
                        sync_desktop_pet(&pet_ref, &s, sk);
                    }
                    app.set_is_playing(s.is_playing);
                }
                PetAction::RefreshVisibility => {
                    let s = state.borrow();
                    if let Some(sk) = sink_clone.as_ref() {
                        sync_desktop_pet(&pet_ref, &s, sk);
                    }
                }
            }
        });
        *self_slot.borrow_mut() = Some(Rc::clone(&sink));
        sink
    };
    let island_sink: IslandActionSink = {
        let weak = app.as_weak();
        let state = Rc::clone(&state);
        let img_cache = Rc::clone(&img_cache);
        let models = Rc::clone(&models);
        let media = Rc::clone(&media_controls);
        let discord = Rc::clone(&discord_rpc);
        let island_ref = Rc::clone(&island);
        let tx = cmd_tx.clone();
        let self_sink_slot: Rc<RefCell<Option<IslandActionSink>>> = Rc::new(RefCell::new(None));
        let slot_for_cb = Rc::clone(&self_sink_slot);
        let sink: IslandActionSink = Rc::new(move |action: IslandAction| {
            let Some(app) = weak.upgrade() else {
                return;
            };
            let sink_clone = slot_for_cb.borrow().clone();
            match action {
                IslandAction::TogglePlay => {
                    let mut s = state.borrow_mut();
                    let _ = apply_media_action(&mut s, &tx, MediaAction::Toggle);
                    sync_media_controls(&s, &mut media.borrow_mut(), true);
                    sync_discord_rpc(&s, &mut discord.borrow_mut());
                    if let Some(sink) = sink_clone.as_ref() {
                        sync_island(&island_ref, &mut s, &tx, sink);
                    }
                    sync_audio_tick_interval(&mut s, &app, &tx, island_ref.borrow().is_visible());
                }
                IslandAction::PrevTrack => {
                    let mut s = state.borrow_mut();
                    let _ = apply_media_action(&mut s, &tx, MediaAction::Previous);
                    sync_media_controls(&s, &mut media.borrow_mut(), true);
                    sync_discord_rpc(&s, &mut discord.borrow_mut());
                    if let Some(sink) = sink_clone.as_ref() {
                        sync_island(&island_ref, &mut s, &tx, sink);
                    }
                    sync_audio_tick_interval(&mut s, &app, &tx, island_ref.borrow().is_visible());
                }
                IslandAction::NextTrack => {
                    let mut s = state.borrow_mut();
                    let _ = apply_media_action(&mut s, &tx, MediaAction::Next);
                    sync_media_controls(&s, &mut media.borrow_mut(), true);
                    sync_discord_rpc(&s, &mut discord.borrow_mut());
                    if let Some(sink) = sink_clone.as_ref() {
                        sync_island(&island_ref, &mut s, &tx, sink);
                    }
                    sync_audio_tick_interval(&mut s, &app, &tx, island_ref.borrow().is_visible());
                }
                IslandAction::ToggleLike => {
                    let mut s = state.borrow_mut();
                    if let Some(track) = s.now_track.clone() {
                        let id = track.video_id.clone();
                        let liked = if s.liked_ids.remove(&id) {
                            s.live_liked_tracks.retain(|t| t.video_id != id);
                            false
                        } else {
                            s.liked_ids.insert(id.clone());
                            if !s.live_liked_tracks.iter().any(|t| t.video_id == id) {
                                s.live_liked_tracks.insert(0, track);
                            }
                            true
                        };
                        if s.is_authenticated && !s.preview_enabled {
                            let _ = tx.send(AppCommand::SetTrackLiked {
                                video_id: id,
                                liked,
                            });
                        }
                    }
                    if let Some(sink) = sink_clone.as_ref() {
                        sync_island(&island_ref, &mut s, &tx, sink);
                    }
                }
                IslandAction::SeekRatio(scaled) => {
                    let mut s = state.borrow_mut();
                    if s.now_track.is_some() {
                        let r = (scaled as f32 / 10_000.0).clamp(0.0, 1.0);
                        s.progress_ratio = r;
                        s.seek_hold_until =
                            Some(std::time::Instant::now() + std::time::Duration::from_millis(900));
                        if let Some(dur) = s.live_duration_secs.or_else(|| {
                            s.now_track.as_ref().and_then(|t| t.duration_secs)
                        }) {
                            let secs_f32 = r * dur as f32;
                            s.elapsed_ms = (secs_f32 * 1000.0).round() as u64;
                            s.elapsed_secs = secs_f32.round() as u32;
                        }
                        if !s.preview_enabled {
                            let _ = tx.send(AppCommand::AudioSeek(r));
                        }
                        sync_media_controls(&s, &mut media.borrow_mut(), true);
                        if let Some(sink) = sink_clone.as_ref() {
                            sync_island(&island_ref, &mut s, &tx, sink);
                        }
                    }
                }
                IslandAction::OpenMain => {
                    island_ref.borrow_mut().destroy();
                    let was_hidden = state.borrow().window_hidden;
                    if was_hidden {
                        restore_window_from_tray(&mut state.borrow_mut(), &app);
                        sync_ui_inner(
                            &mut state.borrow_mut(),
                            &mut img_cache.borrow_mut(),
                            &models,
                            &mut media.borrow_mut(),
                            &mut discord.borrow_mut(),
                            &app,
                            &tx,
                            false,
                        );
                    } else {
                        let mut s = state.borrow_mut();
                        s.window_minimized = false;
                        app.window().set_minimized(false);
                        let _ = app.show();
                        focus_window_platform(&app);
                        sync_audio_tick_interval(&mut s, &app, &tx, false);
                    }
                }
                IslandAction::RefreshSmartVisibility => {
                    let mut s = state.borrow_mut();
                    if let Some(sink) = sink_clone.as_ref() {
                        sync_island(&island_ref, &mut s, &tx, sink);
                    }
                    sync_audio_tick_interval(&mut s, &app, &tx, island_ref.borrow().is_visible());
                }
            }
        });
        *self_sink_slot.borrow_mut() = Some(Rc::clone(&sink));
        sink
    };

    // Intercept window close button: hide to system tray (evicting all decoded UI thumbnails
    // and trimming glibc heap) when enabled and a system tray host is available.
    {
        let weak = app.as_weak();
        let state = Rc::clone(&state);
        let img_cache = Rc::clone(&img_cache);
        let models = Rc::clone(&models);
        let tray = Rc::clone(&tray_bridge);
        let island = Rc::clone(&island);
        let island_sink = Rc::clone(&island_sink);
        let tx = cmd_tx.clone();
        app.window().on_close_requested(move || {
            let hide_to_tray = state.borrow().config.close_to_tray && tray.is_available();
            if hide_to_tray {
                if let Some(app) = weak.upgrade() {
                    let mut s = state.borrow_mut();
                    if let Some(snap) = s.take_session_to_save(true) {
                        let _ = tx.send(AppCommand::SaveSession(snap));
                    }
                    hide_window_to_tray(
                        &mut s,
                        &mut img_cache.borrow_mut(),
                        &models,
                        &island,
                        &island_sink,
                        &app,
                        &tx,
                    );
                }
                slint::CloseRequestResponse::HideWindow
            } else {
                island.borrow_mut().destroy();
                SavedSession::save_or_clear(state.borrow().snapshot_session().as_ref());
                let _ = tx.send(AppCommand::AudioStop);
                let _ = slint::quit_event_loop();
                slint::CloseRequestResponse::HideWindow
            }
        });
    }

    let ui_rx = Rc::new(RefCell::new(ui_rx));
    let thumb_flush_armed = Rc::new(std::cell::Cell::new(false));
    {
        let weak = app.as_weak();
        let state = Rc::clone(&state);
        let img_cache = Rc::clone(&img_cache);
        let models = Rc::clone(&models);
        let media = Rc::clone(&media_controls);
        let discord = Rc::clone(&discord_rpc);
        let island = Rc::clone(&island);
        let island_sink = Rc::clone(&island_sink);
        let desktop_pet = Rc::clone(&desktop_pet);
        let pet_sink = Rc::clone(&pet_sink);
        let remote_ev = Rc::clone(&remote_bridge);
        let ui_rx = Rc::clone(&ui_rx);
        let sched = Arc::clone(&drain_scheduled);
        let thumb_armed = Rc::clone(&thumb_flush_armed);
        let tx = cmd_tx.clone();
        app.on_drain_ui_events(move || {
            sched.store(false, Ordering::Release);
            let Some(app) = weak.upgrade() else {
                return;
            };
            let mut sync_kind = UiSyncKind::None;
            let mut tray_actions = Vec::new();
            let mut remote_actions = Vec::new();
            let mut activate_window = false;
            let mut toggle_island_hotkey = false;
            let prev_track_id = state
                .borrow()
                .now_track
                .as_ref()
                .map(|t| t.video_id.clone());
            {
                let mut rx = ui_rx.borrow_mut();
                while let Ok(ev) = rx.try_recv() {
                    if let UiEvent::TrayControl(act) = ev {
                        tray_actions.push(act);
                        continue;
                    }
                    if let UiEvent::RemoteControl(act) = ev {
                        remote_actions.push(act);
                        continue;
                    }
                    if let UiEvent::RemoteSearchLoaded {
                        request_id,
                        query,
                        result,
                    } = ev
                    {
                        let mapped = result.map(|tracks| {
                            let s = state.borrow();
                            tracks
                                .into_iter()
                                .map(|t| {
                                    let liked = s.liked_ids.contains(&t.video_id);
                                    let duration_label = t.duration_label();
                                    let artist = if t.artists.is_empty() {
                                        t.album.clone().unwrap_or_else(|| "YouTube Music".to_string())
                                    } else {
                                        t.artists.join(", ")
                                    };
                                    RemoteTrackItem {
                                        video_id: t.video_id,
                                        title: t.title,
                                        artist,
                                        album: t.album,
                                        duration_secs: t.duration_secs,
                                        duration_label,
                                        thumbnail_url: t.thumbnail_url,
                                        liked,
                                        cover_rev: 0,
                                    }
                                })
                                .collect()
                        });
                        remote_ev
                            .borrow()
                            .set_search_results(request_id, query, mapped);
                        continue;
                    }
                    if matches!(ev, UiEvent::ActivateWindow) {
                        activate_window = true;
                        continue;
                    }
                    if matches!(ev, UiEvent::ToggleIslandHotkey) {
                        toggle_island_hotkey = true;
                        continue;
                    }
                    let kind = apply_ui_event(
                        &mut state.borrow_mut(),
                        &mut img_cache.borrow_mut(),
                        &mut island.borrow_mut(),
                        &app,
                        &tx,
                        ev,
                    );
                    sync_kind = sync_kind.merge(kind);
                }
            }

            for act in remote_actions {
                let kind = handle_remote_action(
                    act,
                    &mut state.borrow_mut(),
                    &app,
                    &tx,
                    &island,
                    &island_sink,
                    &desktop_pet,
                    &pet_sink,
                    &remote_ev,
                );
                sync_kind = sync_kind.merge(kind);
            }

            if toggle_island_hotkey {
                let mut s = state.borrow_mut();
                toggle_manual_summon(&island, &mut s, &tx, &island_sink);
                sync_audio_tick_interval(&mut s, &app, &tx, island.borrow().is_visible());
            }

            if activate_window {
                let (hidden, minimized) = {
                    let s = state.borrow();
                    (s.window_hidden, s.window_minimized)
                };
                if hidden {
                    island.borrow_mut().destroy();
                    restore_window_from_tray(&mut state.borrow_mut(), &app);
                    sync_kind = UiSyncKind::Full;
                } else {
                    if minimized {
                        let mut s = state.borrow_mut();
                        s.window_minimized = false;
                        island.borrow_mut().destroy();
                        sync_audio_tick_interval(&mut s, &app, &tx, false);
                    }
                    app.window().set_minimized(false);
                    let _ = app.show();
                    focus_window_platform(&app);
                }
            }

            for act in tray_actions {
                match act {
                    TrayAction::ToggleWindow => {
                        let hidden = state.borrow().window_hidden;
                        if hidden {
                            island.borrow_mut().destroy();
                            restore_window_from_tray(&mut state.borrow_mut(), &app);
                            sync_kind = UiSyncKind::Full;
                        } else {
                            let mut s = state.borrow_mut();
                            if let Some(snap) = s.take_session_to_save(true) {
                                let _ = tx.send(AppCommand::SaveSession(snap));
                            }
                            hide_window_to_tray(
                                &mut s,
                                &mut img_cache.borrow_mut(),
                                &models,
                                &island,
                                &island_sink,
                                &app,
                                &tx,
                            );
                            let _ = app.hide();
                        }
                    }
                    TrayAction::PlayPause => {
                        let k = apply_media_action(
                            &mut state.borrow_mut(),
                            &tx,
                            MediaAction::Toggle,
                        );
                        sync_kind = sync_kind.merge(k);
                    }
                    TrayAction::Next => {
                        let k =
                            apply_media_action(&mut state.borrow_mut(), &tx, MediaAction::Next);
                        sync_kind = sync_kind.merge(k);
                    }
                    TrayAction::Previous => {
                        let k = apply_media_action(
                            &mut state.borrow_mut(),
                            &tx,
                            MediaAction::Previous,
                        );
                        sync_kind = sync_kind.merge(k);
                    }
                    TrayAction::Quit => {
                        remote_ev.borrow_mut().stop();
                        island.borrow_mut().destroy();
                        desktop_pet.borrow_mut().destroy();
                        SavedSession::save_or_clear(state.borrow().snapshot_session().as_ref());
                        let _ = tx.send(AppCommand::AudioStop);
                        let _ = slint::quit_event_loop();
                        return;
                    }
                }
            }

            let next_track_id = state
                .borrow()
                .now_track
                .as_ref()
                .map(|t| t.video_id.clone());
            let track_changed = next_track_id.is_some() && next_track_id != prev_track_id;

            if state.borrow().window_hidden {
                let mut s = state.borrow_mut();
                let force_save = !s.is_playing;
                if let Some(snap) = s.take_session_to_save(force_save) {
                    let _ = tx.send(AppCommand::SaveSession(snap));
                }
                sync_media_controls(&s, &mut media.borrow_mut(), sync_kind == UiSyncKind::Full);
                sync_discord_rpc(&s, &mut discord.borrow_mut());
                if track_changed {
                    trigger_track_change_peek(&island, &mut s, &tx, &island_sink);
                } else {
                    sync_island(&island, &mut s, &tx, &island_sink);
                }
                sync_desktop_pet(&desktop_pet, &s, &pet_sink);
                sync_audio_tick_interval(&mut s, &app, &tx, island.borrow().is_visible());
                if remote_ev.borrow().is_running() {
                    sync_remote_snapshot(&remote_ev, &s, &img_cache.borrow(), &app);
                }
                return;
            }

            if track_changed {
                let mut s = state.borrow_mut();
                trigger_track_change_peek(&island, &mut s, &tx, &island_sink);
                sync_desktop_pet(&desktop_pet, &s, &pet_sink);
            } else {
                let mut s = state.borrow_mut();
                if island.borrow().is_visible() || s.window_minimized {
                    sync_island(&island, &mut s, &tx, &island_sink);
                }
                if s.config.pet_enabled || desktop_pet.borrow().is_visible() {
                    sync_desktop_pet(&desktop_pet, &s, &pet_sink);
                }
            }

            match sync_kind {
                UiSyncKind::Full => {
                    thumb_armed.set(false);
                    sync_ui_inner(
                        &mut state.borrow_mut(),
                        &mut img_cache.borrow_mut(),
                        &models,
                        &mut media.borrow_mut(),
                        &mut discord.borrow_mut(),
                        &app,
                        &tx,
                        false,
                    );
                }
                UiSyncKind::ThumbsOnly => {
                    if !img_cache.borrow().has_pending_requests() {
                        thumb_armed.set(false);
                        sync_ui_inner(
                            &mut state.borrow_mut(),
                            &mut img_cache.borrow_mut(),
                            &models,
                            &mut media.borrow_mut(),
                            &mut discord.borrow_mut(),
                            &app,
                            &tx,
                            true,
                        );
                    } else if !thumb_armed.replace(true) {
                        // Coalesce burst of thumbnail arrivals into ~40 ms batches so startup/scroll
                        // triggers ~5 light syncs instead of 29 full syncs + MPRIS D-Bus spam.
                        let weak_t = weak.clone();
                        let state_t = Rc::clone(&state);
                        let img_t = Rc::clone(&img_cache);
                        let models_t = Rc::clone(&models);
                        let media_t = Rc::clone(&media);
                        let discord_t = Rc::clone(&discord);
                        let tx_t = tx.clone();
                        let armed_t = Rc::clone(&thumb_armed);
                        slint::Timer::single_shot(Duration::from_millis(40), move || {
                            if !armed_t.replace(false) {
                                return;
                            }
                            if let Some(app) = weak_t.upgrade() {
                                sync_ui_inner(
                                    &mut state_t.borrow_mut(),
                                    &mut img_t.borrow_mut(),
                                    &models_t,
                                    &mut media_t.borrow_mut(),
                                    &mut discord_t.borrow_mut(),
                                    &app,
                                    &tx_t,
                                    true,
                                );
                            }
                        });
                    }
                }
                UiSyncKind::TickOnly => {
                    let mut s = state.borrow_mut();
                    if let Some(snap) = s.take_session_to_save(false) {
                        let _ = tx.send(AppCommand::SaveSession(snap));
                    }
                    sync_playback_tick(
                        &mut s,
                        &models,
                        &mut media.borrow_mut(),
                        &mut discord.borrow_mut(),
                        &app,
                    );
                }
                UiSyncKind::None => {
                    let show_buf = state.borrow().show_buffering_indicator();
                    if app.get_is_buffering() != show_buf {
                        app.set_is_buffering(show_buf);
                    }
                }
            }

            if remote_ev.borrow().is_running() {
                sync_remote_snapshot(&remote_ev, &state.borrow(), &img_cache.borrow(), &app);
            }
        });
    }

    wire_callbacks(
        &app,
        Rc::clone(&state),
        Rc::clone(&img_cache),
        Rc::clone(&models),
        Rc::clone(&media_controls),
        Rc::clone(&discord_rpc),
        Rc::clone(&hotkey_bridge),
        Rc::clone(&island),
        Rc::clone(&island_sink),
        Rc::clone(&desktop_pet),
        Rc::clone(&pet_sink),
        Rc::clone(&remote_bridge),
        Rc::clone(&tray_bridge),
        cmd_tx.clone(),
    );
    sync_ui(
        &mut state.borrow_mut(),
        &mut img_cache.borrow_mut(),
        &models,
        &mut media_controls.borrow_mut(),
        &mut discord_rpc.borrow_mut(),
        &app,
        &cmd_tx,
    );
    sync_desktop_pet(&desktop_pet, &state.borrow(), &pet_sink);
    if remote_bridge.borrow().is_running() {
        sync_remote_snapshot(&remote_bridge, &state.borrow(), &img_cache.borrow(), &app);
    }

    let _ = cmd_tx.send(AppCommand::LoadHome { mood_params: None });

    // Use `run_event_loop_until_quit` so hiding the window to the system tray keeps
    // audio, MPRIS, Discord RPC, and the tray alive until the user clicks Quit.
    app.show()?;

    // Trigger visible one-shot 380ms startup fade + rise after Wayland/Hyprland/Win32 finishes
    // mapping the window (0.0% idle CPU & 0 KB RAM once settled), then trim transient startup
    // allocator pages back to the OS.
    {
        let weak_enter = app.as_weak();
        slint::Timer::single_shot(Duration::from_millis(220), move || {
            if let Some(app) = weak_enter.upgrade() {
                app.set_app_entered(true);
            }
            crate::core::mem::trim_heap_now();
        });
        slint::Timer::single_shot(Duration::from_millis(1200), || {
            crate::core::mem::trim_heap_now();
        });
    }

    // Show "What's New" once per new version after startup entrance finishes.
    if initial_config.last_seen_version.trim() != crate::core::updater::CURRENT_VERSION {
        let weak_wn = app.as_weak();
        let state_wn = Rc::clone(&state);
        let cmd_wn = cmd_tx.clone();
        slint::Timer::single_shot(Duration::from_millis(750), move || {
            if let Some(app) = weak_wn.upgrade() {
                {
                    let mut s = state_wn.borrow_mut();
                    s.config.last_seen_version =
                        crate::core::updater::CURRENT_VERSION.to_string();
                    let _ = cmd_wn.send(AppCommand::UpdateConfig(Box::new(s.config.clone())));
                }
                app.invoke_open_whats_new();
            }
        });
    }

    // Quiet one-shot background update check 4 seconds after launch (0 startup impact).
    if initial_config.auto_check_updates {
        let cmd_upd = cmd_tx.clone();
        let ch = initial_config.update_channel.clone();
        slint::Timer::single_shot(Duration::from_secs(4), move || {
            let _ = cmd_upd.send(AppCommand::CheckForUpdates {
                channel: ch,
                manual: false,
            });
        });
    }

    // On Linux system-package installs (/usr/bin/lyra via AUR/dpkg/rpm), poll the binary's
    // inode/mtime every 4 seconds (one stat + readlink, 0% CPU) so when `paru -Syu lyra-bin`
    // replaces the executable on disk while Lyra is running, a Restart Lyra popup appears.
    #[cfg(target_os = "linux")]
    let _pkg_watch_timer: Option<slint::Timer> = if crate::core::updater::is_system_package_install()
        && let Some(fp) = crate::core::updater::ExecutableFingerprint::capture_current()
    {
        let timer = slint::Timer::default();
        let weak_pw = app.as_weak();
        let state_pw = Rc::clone(&state);
        let img_pw = Rc::clone(&img_cache);
        let models_pw = Rc::clone(&models);
        let media_pw = Rc::clone(&media_controls);
        let discord_pw = Rc::clone(&discord_rpc);
        let tx_pw = cmd_tx.clone();
        timer.start(
            slint::TimerMode::Repeated,
            Duration::from_secs(4),
            move || {
                if state_pw.borrow().update_ready_to_restart {
                    return;
                }
                if !fp.is_replaced_on_disk() {
                    return;
                }
                if let Some(app) = weak_pw.upgrade() {
                    {
                        let mut s = state_pw.borrow_mut();
                        s.update_ready_to_restart = true;
                        s.restart_after_exit = Some(fp.path.clone());
                        s.update_status_note =
                            "Lyra was updated on disk. Restart Lyra to switch to the new build."
                                .to_string();
                        s.status_notice = s.update_status_note.clone();
                        s.whats_new_for_update = true;
                        if !s.window_hidden {
                            s.whats_new_open = true;
                        }
                    }
                    sync_ui(
                        &mut state_pw.borrow_mut(),
                        &mut img_pw.borrow_mut(),
                        &models_pw,
                        &mut media_pw.borrow_mut(),
                        &mut discord_pw.borrow_mut(),
                        &app,
                        &tx_pw,
                    );
                }
            },
        );
        Some(timer)
    } else {
        None
    };

    // Lightweight 500 ms taskbar-minimize watcher: spawns Lyra Island when the user clicks the
    // standard Minimize button (not just Close-to-Tray) and trims the working set cleanly.
    let _minimize_watch_timer: slint::Timer = {
        let timer = slint::Timer::default();
        let weak_min = app.as_weak();
        let state_min = Rc::clone(&state);
        let island_min = Rc::clone(&island);
        let island_sink_min = Rc::clone(&island_sink);
        let tx_min = cmd_tx.clone();
        timer.start(
            slint::TimerMode::Repeated,
            Duration::from_millis(500),
            move || {
                let Some(app) = weak_min.upgrade() else {
                    return;
                };
                let (hidden, prev_min) = {
                    let s = state_min.borrow();
                    (s.window_hidden, s.window_minimized)
                };
                if hidden {
                    return;
                }
                let now_min = is_main_window_minimized(&app);
                if now_min == prev_min {
                    return;
                }
                let mut s = state_min.borrow_mut();
                s.window_minimized = now_min;
                if now_min {
                    if s.config.island_enabled {
                        island_min.borrow_mut().on_entered_tray();
                        sync_island(&island_min, &mut s, &tx_min, &island_sink_min);
                        sync_audio_tick_interval(
                            &mut s,
                            &app,
                            &tx_min,
                            island_min.borrow().is_visible(),
                        );
                    }
                    crate::core::mem::trim_heap_now();
                    slint::Timer::single_shot(Duration::from_millis(250), || {
                        crate::core::mem::trim_heap_now();
                    });
                } else {
                    island_min.borrow_mut().destroy();
                    sync_audio_tick_interval(&mut s, &app, &tx_min, false);
                }
            },
        );
        timer
    };

    // On Windows, SMTC requires the native Win32 HWND which is only created after `show()`
    // and the event loop begins running. Attach lazily via a short single-shot timer.
    #[cfg(target_os = "windows")]
    {
        let weak_win = app.as_weak();
        let media_slot = Rc::clone(&media_controls);
        let ui_tx_media = ui_tx_media_win;
        let sched_media = sched_media_win;
        slint::Timer::single_shot(Duration::from_millis(250), move || {
            use raw_window_handle::{HasWindowHandle, RawWindowHandle};
            let Some(app) = weak_win.upgrade() else {
                return;
            };
            let hwnd = app
                .window()
                .window_handle()
                .window_handle()
                .ok()
                .and_then(|wh| match wh.as_raw() {
                    RawWindowHandle::Win32(h) => {
                        Some(h.hwnd.get() as *mut std::ffi::c_void)
                    }
                    _ => None,
                });
            let weak_for_cb = app.as_weak();
            if let Some(bridge) = MediaControlsBridge::try_new(hwnd, move |action| {
                let _ = ui_tx_media.send(UiEvent::MediaControl(action));
                if !sched_media.swap(true, Ordering::AcqRel) {
                    let weak = weak_for_cb.clone();
                    let _ = slint::invoke_from_event_loop(move || {
                        if let Some(app) = weak.upgrade() {
                            app.invoke_drain_ui_events();
                        }
                    });
                }
            }) {
                *media_slot.borrow_mut() = Some(bridge);
            }
        });
    }

    slint::run_event_loop_until_quit()?;
    remote_bridge.borrow_mut().stop();
    desktop_pet.borrow_mut().destroy();
    island.borrow_mut().destroy();
    SavedSession::save_or_clear(state.borrow().snapshot_session().as_ref());
    drop(hotkey_bridge);
    drop(tray_bridge);
    drop(instance_guard);
    if let Some(exec_path) = state.borrow_mut().restart_after_exit.take() {
        let _ = std::process::Command::new(exec_path)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn();
    }
    Ok(())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum UiSyncKind {
    None,
    TickOnly,
    ThumbsOnly,
    Full,
}

impl UiSyncKind {
    fn merge(self, other: Self) -> Self {
        match (self, other) {
            (Self::Full, _) | (_, Self::Full) => Self::Full,
            (Self::ThumbsOnly, _) | (_, Self::ThumbsOnly) => Self::ThumbsOnly,
            (Self::TickOnly, _) | (_, Self::TickOnly) => Self::TickOnly,
            (Self::None, Self::None) => Self::None,
        }
    }
}

fn apply_ui_event(
    s: &mut ShellState,
    img_cache: &mut UiImageCache,
    island: &mut IslandController,
    app: &AppWindow,
    cmd_tx: &UnboundedSender<AppCommand>,
    event: UiEvent,
) -> UiSyncKind {
    match event {
        UiEvent::HomeLoaded(res) => {
            match res {
                Ok(raw_feed) => {
                    // Clone compact feed onto UI `main_arena` and drop Tokio worker's copy so
                    // Arena #2 drains completely and `malloc_trim(0)` releases JSON heap pages.
                    let feed = raw_feed.clone();
                    drop(raw_feed);
                    if s.active_mood.is_empty() {
                        let _ = cmd_tx.send(AppCommand::SaveStartupHome(feed.clone()));
                    }
                    let had_cached_home = s.content_state == "ready";
                    if !feed.moods.is_empty() && s.active_mood.is_empty() {
                        s.live_moods = feed.moods;
                    }
                    // Deduplicate Home memory: keep flat vecs empty when structured shelves hold them.
                    s.live_home_track_shelves = feed.track_shelves;
                    s.live_home_tracks = if s.live_home_track_shelves.is_empty() {
                        feed.tracks
                    } else {
                        Vec::new()
                    };
                    s.live_home_card_shelves = feed.card_shelves;
                    s.live_home_cards = if s.live_home_card_shelves.is_empty() {
                        feed.cards
                    } else {
                        Vec::new()
                    };
                    s.home_continuation = feed.continuation;
                    s.home_loading_more = false;
                    if !had_cached_home {
                        s.home_scroll_px = 0.0;
                        s.home_last_synced_scroll_px = 0.0;
                        s.home_card_shelf_scroll_px.clear();
                    }
                    s.mixes_page = 1;
                    s.listen_page = 1;
                    s.home_tracks_2_page = 1;
                    s.home_shelf_2_page = 1;
                    s.error_message.clear();
                    s.content_state = if s.live_home_tracks.is_empty()
                        && s.live_home_track_shelves.is_empty()
                        && s.live_home_cards.is_empty()
                        && s.live_home_card_shelves.is_empty()
                    {
                        "empty".to_string()
                    } else {
                        "ready".to_string()
                    };
                }
                Err(err) => {
                    s.home_loading_more = false;
                    if !s.preview_enabled && s.content_state != "ready" {
                        s.error_message = err;
                        s.content_state = "error".to_string();
                    }
                }
            }
            crate::core::mem::trim_heap_now();
            UiSyncKind::Full
        }
        UiEvent::HomeMoreLoaded(res) => {
            s.home_loading_more = false;
            if let Ok(raw_extra) = res {
                let extra = raw_extra.clone();
                drop(raw_extra);
                s.home_continuation = extra.continuation;
                let mut seen_tracks: HashSet<String> = s
                    .live_home_tracks
                    .iter()
                    .chain(s.live_home_track_shelves.iter().flat_map(|sh| sh.tracks.iter()))
                    .map(|t| t.video_id.clone())
                    .collect();
                let mut seen_shelf_titles: HashSet<String> = s
                    .live_home_card_shelves
                    .iter()
                    .map(|sh| sh.title.to_ascii_lowercase())
                    .collect();
                for mut tsh in extra.track_shelves {
                    tsh.tracks.retain(|t| seen_tracks.insert(t.video_id.clone()));
                    if !tsh.tracks.is_empty() && s.live_home_track_shelves.len() < 2 {
                        s.live_home_track_shelves.push(tsh);
                    }
                }
                if s.live_home_track_shelves.is_empty() {
                    for t in extra.tracks {
                        if seen_tracks.insert(t.video_id.clone()) && s.live_home_tracks.len() < 24 {
                            s.live_home_tracks.push(t);
                        }
                    }
                }
                for sh in extra.card_shelves {
                    if s.live_home_card_shelves.len() >= MAX_HOME_CARD_SHELVES {
                        break;
                    }
                    if !sh.cards.is_empty()
                        && seen_shelf_titles.insert(sh.title.to_ascii_lowercase())
                    {
                        s.live_home_card_shelves.push(sh);
                    }
                }
            }
            crate::core::mem::trim_heap_now();
            UiSyncKind::Full
        }
        UiEvent::PlaylistCoverUpdated {
            playlist_id,
            notice,
        } => {
            img_cache.invalidate_custom_playlist_cover(&playlist_id);
            s.status_notice = notice;
            UiSyncKind::Full
        }
        UiEvent::ExploreLoaded(res) => {
            match res {
                Ok(raw_feed) => {
                    let feed = raw_feed.clone();
                    drop(raw_feed);
                    s.live_explore_cards = feed.cards;
                    s.live_explore_card_shelves = feed.card_shelves;
                    s.explore_card_shelf_scroll_px.clear();
                    if let Some(first_tracks) = feed.track_shelves.first() {
                        s.live_explore_tracks_title = first_tracks.title.clone();
                        s.live_explore_tracks = first_tracks.tracks.clone();
                    } else {
                        s.live_explore_tracks_title = "Trending & top songs".to_string();
                        s.live_explore_tracks = feed.tracks;
                    }
                    s.error_message.clear();
                    s.content_state = if s.live_explore_cards.is_empty()
                        && s.live_explore_tracks.is_empty()
                    {
                        "empty".to_string()
                    } else {
                        "ready".to_string()
                    };
                }
                Err(err) => {
                    if !s.preview_enabled {
                        s.error_message = err;
                        s.content_state = "error".to_string();
                    }
                }
            }
            crate::core::mem::trim_heap_now();
            UiSyncKind::Full
        }
        UiEvent::AuthUpdated {
            authenticated,
            message,
            cookies_file,
        } => {
            s.google_login_busy = false;
            s.is_authenticated = authenticated;
            s.auth_status_note = message.unwrap_or_default();
            if let Some(cf) = cookies_file
                && s.config.cookies_file != cf
            {
                s.config.cookies_file = cf.clone();
                if !cf.is_empty() {
                    s.config.cookies_from_browser.clear();
                    app.set_cookies_from_browser(SharedString::from(""));
                }
                app.set_cookies_file(SharedString::from(&cf));
                let _ = cmd_tx.send(AppCommand::UpdateConfig(Box::new(s.config.clone())));
            }
            if authenticated {
                s.library_state = "empty".to_string();
                s.library_error.clear();
                reload_cached_account_avatar(app, true);
            } else {
                s.account_profile = None;
                s.live_liked_tracks.clear();
                s.live_library_playlists.clear();
                s.live_history_tracks.clear();
                s.library_state = "empty".to_string();
                s.library_error.clear();
                StartupCache::clear_playlists();
                reload_cached_account_avatar(app, false);
            }
            UiSyncKind::Full
        }
        UiEvent::AccountProfileLoaded(profile) => {
            s.account_profile = profile;
            reload_cached_account_avatar(app, s.is_authenticated);
            UiSyncKind::Full
        }
        UiEvent::AccountAvatarCached => {
            if !s.window_hidden {
                reload_cached_account_avatar(app, s.is_authenticated);
            }
            UiSyncKind::None
        }
        UiEvent::SidebarPlaylistsLoaded(raw_playlists) => {
            let playlists = raw_playlists.clone();
            drop(raw_playlists);
            let _ = cmd_tx.send(AppCommand::SaveStartupPlaylists(playlists.clone()));
            s.live_library_playlists = playlists;
            crate::core::mem::trim_heap_now();
            UiSyncKind::Full
        }
        UiEvent::SpotifyAuthUpdated {
            signed_in,
            user_name,
            message,
        } => {
            s.spotify_login_busy = false;
            s.spotify_signed_in = signed_in;
            s.spotify_account_name = user_name;
            if !signed_in {
                s.spotify_playlists.clear();
                s.spotify_pl_page = 1;
            }
            if let Some(msg) = message {
                s.transfer_message = msg;
            }
            UiSyncKind::Full
        }
        UiEvent::SpotifyLibraryLoaded(res) => {
            match res {
                Ok(list) => {
                    s.spotify_playlists = list;
                    s.spotify_pl_page = 1;
                }
                Err(err) => {
                    s.transfer_message = err;
                }
            }
            UiSyncKind::Full
        }
        UiEvent::TransferProgress {
            done,
            total,
            title,
            current_song,
        } => {
            s.transfer_status = "matching".to_string();
            s.transfer_done = done;
            s.transfer_total = total;
            s.transfer_current_song = current_song;
            if !title.is_empty() {
                let current_name = app.get_transfer_playlist_name().to_string();
                if let Some(next_name) = s.maybe_autofill_transfer_name(&current_name, &title) {
                    app.set_transfer_playlist_name(SharedString::from(next_name));
                }
            }
            UiSyncKind::Full
        }
        UiEvent::TransferReady(res) => {
            s.transfer_current_song.clear();
            match res {
                Ok(session) => {
                    let (matched, review, not_found, _) = session.counts();
                    let source_name = session.playlist_title.clone();
                    let current_name = app.get_transfer_playlist_name().to_string();
                    let display_name = if let Some(next_name) =
                        s.maybe_autofill_transfer_name(&current_name, &source_name)
                    {
                        app.set_transfer_playlist_name(SharedString::from(&next_name));
                        next_name
                    } else if !current_name.trim().is_empty() {
                        current_name.trim().to_string()
                    } else {
                        source_name
                    };
                    s.transfer_message = format!(
                        "Loaded {} ({}): {} matched, {} need a look, {} not found.",
                        display_name, session.source_name, matched, review, not_found
                    );
                    s.transfer_filter = if review > 0 {
                        "review".to_string()
                    } else {
                        "all".to_string()
                    };
                    s.transfer_page = 1;
                    s.inspect_row_index = None;
                    s.created_playlist_id.clear();
                    s.transfer_status = "ready".to_string();
                    s.transfer_session = Some(session);
                }
                Err(err) => {
                    s.transfer_status = "error".to_string();
                    s.transfer_message = err;
                }
            }
            UiSyncKind::Full
        }
        UiEvent::TransferCustomCandidatesLoaded {
            row_index,
            candidates,
        } => {
            s.inspect_searching = false;
            if let Some(session) = s.transfer_session.as_mut()
                && let Some(row) = session.rows.get_mut(row_index)
                && !candidates.is_empty()
            {
                row.candidates = candidates;
                row.selected_idx = 0;
                row.included = true;
                session.recompute_duplicates();
            }
            UiSyncKind::Full
        }
        UiEvent::TransferCommitted(res) => {
            match res {
                Ok(outcome) => {
                    s.transfer_status = "done".to_string();
                    s.transfer_message = outcome.message.clone();
                    s.library_dirty = true;
                    if let Some(pl_id) = outcome.playlist_id {
                        let browse_id = if pl_id.starts_with("VL") {
                            pl_id.clone()
                        } else {
                            format!("VL{pl_id}")
                        };
                        let bare = ShellState::strip_vl(&browse_id).to_string();
                        s.created_playlist_id = pl_id;

                        // Optimistically insert into Sidebar & Library playlists immediately (0 ms)
                        // so the new playlist appears without waiting for a manual refresh.
                        s.live_library_playlists
                            .retain(|p| ShellState::strip_vl(&p.id) != bare);
                        let insert_pos = usize::from(
                            s.live_library_playlists.first().is_some_and(|p| {
                                p.id.eq_ignore_ascii_case("VLLM")
                                    || p.id.eq_ignore_ascii_case("LM")
                                    || p.title.eq_ignore_ascii_case("Liked Music")
                            }),
                        );
                        s.live_library_playlists.insert(
                            insert_pos,
                            ShelfCard {
                                id: browse_id.clone(),
                                is_video: false,
                                title: outcome.playlist_title,
                                subtitle: format!("{} tracks", outcome.track_count),
                                thumbnail_url: None,
                            },
                        );
                        let _ = cmd_tx.send(AppCommand::SaveStartupPlaylists(
                            s.live_library_playlists.clone(),
                        ));

                        // Automatically redirect straight into the freshly created playlist.
                        s.status_notice.clear();
                        s.collection_browse_id = browse_id.clone();
                        s.collection_state = "loading".to_string();
                        s.collection_error.clear();
                        s.collection_filter.clear();
                        s.collection_page = 1;
                        s.live_collection = None;
                        s.live_collection_suggestions.clear();
                        s.collection_suggestions_loading = false;
                        s.history.navigate("collection");
                        let _ = cmd_tx.send(AppCommand::OpenCollection { browse_id });
                    } else {
                        s.created_playlist_id.clear();
                        s.status_notice = outcome.message;
                    }
                }
                Err(err) => {
                    s.transfer_status = "error".to_string();
                    s.transfer_message = err;
                }
            }
            UiSyncKind::Full
        }
        UiEvent::ExportCompleted(res) => {
            match res {
                Ok(msg) => {
                    s.transfer_message = msg.clone();
                    s.status_notice = msg;
                }
                Err(err) => {
                    s.transfer_message = err.clone();
                    s.status_notice = err;
                }
            }
            UiSyncKind::Full
        }
        UiEvent::ExternalLinkResolved { query, notice } => {
            s.submitted_query = query.clone();
            s.status_notice = notice;
            s.content_state = "loading".to_string();
            app.set_search_query(SharedString::from(&query));
            UiSyncKind::Full
        }
        UiEvent::LibraryLoaded(res) => {
            match res {
                Ok(feed) => {
                    for t in &feed.liked_tracks {
                        s.liked_ids.insert(t.video_id.clone());
                    }
                    s.live_liked_tracks = feed.liked_tracks;
                    s.live_library_playlists = feed.playlists;
                    s.live_history_tracks = feed.history_tracks;
                    s.library_page = 1;
                    s.library_pl_page = 1;
                    s.history_page = 1;
                    s.library_error.clear();
                    s.library_dirty = false;
                    s.library_state = if s.live_liked_tracks.is_empty()
                        && s.live_library_playlists.is_empty()
                        && s.live_history_tracks.is_empty()
                    {
                        "empty".to_string()
                    } else {
                        "ready".to_string()
                    };
                }
                Err(err) => {
                    s.library_error = err;
                    s.library_state = "error".to_string();
                }
            }
            crate::core::mem::trim_heap_now();
            UiSyncKind::Full
        }
        UiEvent::DownloadsUpdated(entries) => {
            s.set_downloads(entries);
            UiSyncKind::Full
        }
        UiEvent::DownloadStatus(msg) => {
            s.download_status = msg;
            UiSyncKind::Full
        }
        UiEvent::SearchLoaded { query, result } => {
            if query != s.submitted_query {
                return UiSyncKind::None;
            }
            match result {
                Ok(raw_page) => {
                    let page = raw_page.clone();
                    drop(raw_page);
                    s.live_search_tracks = page.tracks;
                    s.live_search_cards = page.cards;
                    s.live_search_top_is_card = page.top_result_is_card;
                    s.search_card_shelf_scroll_px = 0.0;
                    s.error_message.clear();
                    s.content_state = "ready".to_string();
                }
                Err(err) => {
                    s.error_message = err;
                    s.content_state = "error".to_string();
                }
            }
            crate::core::mem::trim_heap_now();
            UiSyncKind::Full
        }
        UiEvent::SearchSuggestionsLoaded { query, suggestions } => {
            let key = query.trim().to_ascii_lowercase();
            if !suggestions.queries.is_empty() || !suggestions.items.is_empty() {
                s.suggestions_cache.put(key.clone(), suggestions.clone());
            }
            if !s.suggestions_open {
                return UiSyncKind::None;
            }
            let cur_low = s.suggestions_input.trim().to_ascii_lowercase();
            if cur_low != key {
                return UiSyncKind::None;
            }
            let mut merged = suggestions;
            if merged.items.is_empty() {
                merged.items = s.local_suggestion_matches(&query);
            }
            if !merged.queries.is_empty() || !merged.items.is_empty() {
                s.live_suggestions = merged;
            }
            UiSyncKind::Full
        }
        UiEvent::CollectionLoaded(res) => {
            match res {
                Ok(raw_detail) => {
                    let detail = raw_detail.clone();
                    drop(raw_detail);
                    s.status_notice.clear();
                    s.collection_error.clear();
                    s.collection_browse_id = detail.browse_id.clone();
                    s.live_collection_suggestions.clear();
                    s.collection_suggestions_loading = false;
                    let col_bare = ShellState::strip_vl(&detail.browse_id);
                    let can_edit = detail.is_editable
                        || s.live_library_playlists
                            .iter()
                            .any(|p| ShellState::strip_vl(&p.id) == col_bare);
                    if !s.preview_enabled
                        && can_edit
                        && ShellState::is_deletable_playlist(&detail.browse_id)
                    {
                        let (seed_ids, exclude_ids) = s.playlist_suggestion_seeds(&detail);
                        if !seed_ids.is_empty() {
                            s.collection_suggestions_loading = true;
                            let _ = cmd_tx.send(AppCommand::LoadCollectionSuggestions {
                                browse_id: detail.browse_id.clone(),
                                seed_ids,
                                exclude_ids,
                            });
                        }
                    }
                    s.live_collection = Some(detail);
                    s.collection_filter.clear();
                    s.collection_page = 1;
                    s.collection_state = "ready".to_string();
                    app.set_collection_filter(SharedString::from(""));
                }
                Err(err) => {
                    s.collection_error = err;
                    s.collection_state = "error".to_string();
                    s.live_collection_suggestions.clear();
                    s.collection_suggestions_loading = false;
                }
            }
            crate::core::mem::trim_heap_now();
            UiSyncKind::Full
        }
        UiEvent::ArtistLoaded(res) => {
            match res {
                Ok(detail) => {
                    let detail = *detail;
                    s.status_notice.clear();
                    s.artist_error.clear();
                    s.artist_browse_id = detail.browse_id.clone();
                    s.live_artist = Some(detail);
                    s.artist_top_songs_expanded = false;
                    s.artist_shelf_scroll_px.clear();
                    s.artist_state = "ready".to_string();
                }
                Err(err) => {
                    s.artist_error = err;
                    s.artist_state = "error".to_string();
                }
            }
            crate::core::mem::trim_heap_now();
            UiSyncKind::Full
        }
        UiEvent::ArtistSubscribeUpdated {
            channel_id,
            subscribed,
            error,
        } => {
            if let Some(err) = error {
                if let Some(art) = s.live_artist.as_mut()
                    && art.channel_id == channel_id
                {
                    art.subscribed = !subscribed;
                }
                s.status_notice = err;
            } else {
                s.status_notice = if subscribed {
                    "Subscribed to artist.".to_string()
                } else {
                    "Unsubscribed from artist.".to_string()
                };
            }
            UiSyncKind::Full
        }
        UiEvent::CollectionSuggestionsLoaded { browse_id, tracks } => {
            if s.collection_browse_id != browse_id {
                return UiSyncKind::None;
            }
            s.collection_suggestions_loading = false;
            let existing_ids: HashSet<&str> = s
                .live_collection
                .as_ref()
                .map(|c| c.tracks.iter().map(|t| t.video_id.as_str()).collect())
                .unwrap_or_default();
            s.live_collection_suggestions = tracks
                .into_iter()
                .filter(|t| !existing_ids.contains(t.video_id.as_str()) && !s.is_track_hidden(t))
                .collect();
            crate::core::mem::trim_heap();
            UiSyncKind::Full
        }
        UiEvent::CollectionQueueLoaded { tracks, play_next } => {
            match tracks {
                Ok(list) if !list.is_empty() => {
                    let count = list.len();
                    let was_empty = s.queue.items().is_empty();
                    if was_empty {
                        if let Some(first) = s.play_track_list(list, 0)
                            && !s.preview_enabled
                        {
                            let _ = cmd_tx.send(AppCommand::PlayTrack { track: first });
                        }
                    } else if play_next {
                        for t in list.into_iter().rev() {
                            s.queue.play_next(t);
                        }
                        s.status_notice = format!("Queued {count} tracks to play next.");
                    } else {
                        for t in list {
                            s.queue.add_to_end(t);
                        }
                        s.status_notice = format!("Added {count} tracks to queue.");
                    }
                }
                Ok(_) => {
                    s.status_notice = "No playable tracks found in this playlist.".to_string();
                }
                Err(err) => {
                    s.status_notice = err;
                }
            }
            crate::core::mem::trim_heap_now();
            UiSyncKind::Full
        }
        UiEvent::PlaylistCreated { card, notice } => {
            let new_bare = ShellState::strip_vl(&card.id).to_string();
            s.live_library_playlists
                .retain(|p| ShellState::strip_vl(&p.id) != new_bare);
            // Insert right after "Liked Music" (index 1) or at top so it appears in Sidebar immediately!
            let insert_pos = usize::from(
                s.live_library_playlists.first().is_some_and(|p| {
                    p.id == "LM"
                        || p.id == "VLLM"
                        || p.title.eq_ignore_ascii_case("Liked Music")
                }),
            );
            s.live_library_playlists.insert(insert_pos, card);
            s.library_dirty = true;
            let _ = cmd_tx.send(AppCommand::SaveStartupPlaylists(
                s.live_library_playlists.clone(),
            ));
            s.status_notice = notice;
            crate::core::mem::trim_heap_now();
            UiSyncKind::Full
        }
        UiEvent::PlaylistDeleted {
            playlist_id,
            notice,
        } => {
            let bare = ShellState::strip_vl(&playlist_id).to_string();
            s.live_library_playlists
                .retain(|p| ShellState::strip_vl(&p.id) != bare);
            s.library_dirty = true;
            img_cache.invalidate_custom_playlist_cover(&playlist_id);
            let _ = cmd_tx.send(AppCommand::SaveStartupPlaylists(
                s.live_library_playlists.clone(),
            ));
            if s.history.current() == "collection"
                && ShellState::strip_vl(&s.collection_browse_id) == bare
            {
                s.live_collection = None;
                s.collection_browse_id.clear();
                s.history.navigate("home");
            }
            s.status_notice = notice;
            crate::core::mem::trim_heap_now();
            UiSyncKind::Full
        }
        UiEvent::PlaylistRenamed {
            playlist_id,
            new_title,
            notice,
        } => {
            let bare = ShellState::strip_vl(&playlist_id).to_string();
            for pl in &mut s.live_library_playlists {
                if ShellState::strip_vl(&pl.id) == bare {
                    pl.title = new_title.clone();
                }
            }
            if let Some(col) = s.live_collection.as_mut()
                && ShellState::strip_vl(&col.browse_id) == bare
            {
                col.title = new_title;
            }
            s.library_dirty = true;
            let _ = cmd_tx.send(AppCommand::SaveStartupPlaylists(
                s.live_library_playlists.clone(),
            ));
            s.status_notice = notice;
            crate::core::mem::trim_heap();
            UiSyncKind::Full
        }
        UiEvent::CollectionPlayNowLoaded { tracks, shuffle } => {
            match tracks {
                Ok(list) if !list.is_empty() => {
                    s.status_notice.clear();
                    let start = if shuffle {
                        (std::time::SystemTime::now()
                            .duration_since(std::time::UNIX_EPOCH)
                            .map(|d| d.subsec_nanos() as usize)
                            .unwrap_or(0))
                            % list.len()
                    } else {
                        0
                    };
                    if let Some(first) = s.play_track_list(list, start) {
                        if shuffle && !s.queue.is_shuffle() {
                            s.queue.toggle_shuffle();
                        }
                        if !s.preview_enabled {
                            let _ = cmd_tx.send(AppCommand::PlayTrack { track: first });
                            if let Some(next_id) = s.next_queue_video_id() {
                                let _ = cmd_tx.send(AppCommand::PrefetchTrack { video_id: next_id });
                            }
                        }
                    }
                }
                Ok(_) => {
                    s.status_notice = "No playable tracks found in this playlist.".to_string();
                }
                Err(err) => {
                    s.status_notice = err;
                }
            }
            crate::core::mem::trim_heap_now();
            UiSyncKind::Full
        }
        UiEvent::Notice(msg) => {
            s.vibe_steering = false;
            s.status_notice = msg;
            UiSyncKind::Full
        }
        UiEvent::ThumbLoaded { url, kind, thumb } => {
            // Never populate `img_cache` while hidden in the system tray; only forward a single
            // compact cover to the lazy Floating Island if it explicitly requested this URL.
            if s.window_hidden {
                let _ = island.try_accept_thumb(
                    &url,
                    kind,
                    &thumb,
                    s.config.dark_mode,
                    s.config.dynamic_color,
                    &s.config.island_theme,
                );
                drop(thumb);
                img_cache.clear_inflight(url, kind);
                crate::core::mem::trim_heap_now();
                return UiSyncKind::None;
            }
            if island.is_visible() {
                let _ = island.try_accept_thumb(
                    &url,
                    kind,
                    &thumb,
                    s.config.dark_mode,
                    s.config.dynamic_color,
                    &s.config.island_theme,
                );
            }
            let img = thumb.to_slint_image();
            let backdrop = thumb.to_backdrop_image();
            let ambient_rgb = thumb.ambient_rgb;
            drop(thumb);
            img_cache.insert(url, kind, img, ambient_rgb, backdrop);
            if !img_cache.has_pending_requests() {
                crate::core::mem::trim_heap_now();
            }
            UiSyncKind::ThumbsOnly
        }
        UiEvent::ThumbFailed { url, kind } => {
            island.clear_pending_thumb(&url);
            img_cache.mark_failed(url, kind);
            UiSyncKind::None
        }
        UiEvent::PlaybackPosition {
            video_id,
            elapsed_ms,
            elapsed_secs,
            duration_secs,
            ratio,
        } => {
            if s.now_track
                .as_ref()
                .is_some_and(|t| t.video_id == video_id)
            {
                s.set_buffering(false);
                if s.seek_hold_until.is_some_and(|t| std::time::Instant::now() < t) {
                    return UiSyncKind::None;
                }
                s.elapsed_ms = elapsed_ms;
                s.elapsed_secs = elapsed_secs;
                if duration_secs.is_some() {
                    s.live_duration_secs = duration_secs;
                }
                s.progress_ratio = if ratio > 0.0 || elapsed_secs == 0 {
                    ratio.clamp(0.0, 1.0)
                } else {
                    let effective_dur = s
                        .live_duration_secs
                        .or_else(|| s.now_track.as_ref().and_then(|t| t.duration_secs));
                    effective_dur
                        .filter(|&d| d > 0)
                        .map(|d| (elapsed_secs as f32 / d as f32).clamp(0.0, 1.0))
                        .unwrap_or(0.0)
                };
                return UiSyncKind::TickOnly;
            }
            UiSyncKind::None
        }
        UiEvent::PlaybackEnded { video_id } => {
            if s.now_track
                .as_ref()
                .is_some_and(|t| t.video_id == video_id)
                && let Some(next_track) = s.advance_after_end()
                && !s.preview_enabled
            {
                let _ = cmd_tx.send(AppCommand::PlayTrack { track: next_track });
                if let Some(upcoming_id) = s.next_queue_video_id() {
                    let _ = cmd_tx.send(AppCommand::PrefetchTrack {
                        video_id: upcoming_id,
                    });
                }
                if let Some(seed) = s.take_autoplay_seed_if_needed() {
                    let _ = cmd_tx.send(s.autoplay_command_for_seed(seed));
                }
            }
            UiSyncKind::Full
        }
        UiEvent::PlaybackCrossfadeHandover { video_id } => {
            if s.now_track
                .as_ref()
                .is_some_and(|t| t.video_id == video_id)
                && !s.preview_enabled
            {
                if let Some(next_track) = s.advance_after_end() {
                    let _ = cmd_tx.send(AppCommand::PlayTrackCrossfade { track: next_track });
                    if let Some(upcoming_id) = s.next_queue_video_id() {
                        let _ = cmd_tx.send(AppCommand::PrefetchTrack {
                            video_id: upcoming_id,
                        });
                    }
                    if let Some(seed) = s.take_autoplay_seed_if_needed() {
                        let _ = cmd_tx.send(s.autoplay_command_for_seed(seed));
                    }
                } else {
                    // End of queue with Repeat Off: let the outgoing tail fade to silence cleanly.
                    s.is_playing = false;
                    s.stream_active = false;
                }
                return UiSyncKind::Full;
            }
            UiSyncKind::None
        }
        UiEvent::PlaybackError(err) => {
            s.is_playing = false;
            s.set_buffering(false);
            s.stream_active = false;
            s.status_notice = err;
            UiSyncKind::Full
        }
        UiEvent::LyricsLoaded { video_id, state } => {
            if !s.preview_enabled
                && s.now_track
                    .as_ref()
                    .is_some_and(|t| t.video_id == video_id)
            {
                s.lyrics_loaded_video_id = video_id;
                s.lyrics_state = state;
                s.romanized_video_id.clear();
                s.romanized_lines.clear();
                s.romanize_loading = false;
                s.last_active_lyric_idx = None;
                let lyrics_visible = (!s.window_hidden
                    && (s.history.current() == "lyrics" || app.get_right_drawer() == "lyrics"))
                    || s.config.remote_enabled;
                if lyrics_visible && s.config.lyrics_romanize {
                    maybe_request_lyrics_romanization(s, cmd_tx);
                }
                return UiSyncKind::Full;
            }
            UiSyncKind::None
        }
        UiEvent::LyricsRomanized { video_id, lines } => {
            let has_any = lines.iter().any(|l| !l.is_empty());
            if has_any && !s.window_hidden {
                s.romanize_cache.put(video_id.clone(), lines.clone());
            }
            if !s.preview_enabled
                && s.now_track
                    .as_ref()
                    .is_some_and(|t| t.video_id == video_id)
            {
                s.romanize_loading = false;
                let lyrics_visible = !s.window_hidden
                    && (s.history.current() == "lyrics" || app.get_right_drawer() == "lyrics");
                if has_any && !s.window_hidden {
                    s.romanized_video_id = video_id;
                    s.romanized_lines = lines;
                    s.last_active_lyric_idx = None;
                } else {
                    s.romanized_video_id.clear();
                    s.romanized_lines.clear();
                    if !has_any && lyrics_visible && s.config.lyrics_romanize {
                        s.status_notice =
                            "Could not load romanization right now. Toggle Romaji to retry."
                                .to_string();
                    }
                }
                return UiSyncKind::Full;
            }
            UiSyncKind::None
        }
        UiEvent::AutoplayLoaded {
            seed_video_id,
            tracks,
            replace_upcoming,
            vibe,
        } => {
            if s.autoplay_inflight_seed.as_deref() == Some(seed_video_id.as_str()) {
                s.autoplay_inflight_seed = None;
            }
            if replace_upcoming {
                s.vibe_steering = false;
            }
            if s.preview_enabled || s.queue.items().is_empty() {
                return if replace_upcoming {
                    UiSyncKind::Full
                } else {
                    UiSyncKind::None
                };
            }
            let filtered: Vec<Track> = tracks
                .into_iter()
                .filter(|t| !s.is_track_hidden(t))
                .collect();
            let added = if replace_upcoming {
                s.queue.replace_upcoming_with_vibe(filtered, 36)
            } else {
                s.queue.append_radio_tracks(filtered, 40)
            };
            if replace_upcoming {
                let vibe_label = crate::core::queue::RadioVibe::from_str_lossy(&vibe).label();
                s.status_notice = if added > 0 {
                    format!("Steered Up Next -> {vibe_label} ({added} tracks)")
                } else {
                    format!("Up Next is already tuned to {vibe_label}.")
                };
                if let Some(next_id) = s.next_queue_video_id() {
                    let _ = cmd_tx.send(AppCommand::PrefetchTrack { video_id: next_id });
                }
                return UiSyncKind::Full;
            }
            if added > 0 {
                if let Some(next_id) = s.next_queue_video_id() {
                    let _ = cmd_tx.send(AppCommand::PrefetchTrack { video_id: next_id });
                }
                return UiSyncKind::Full;
            }
            UiSyncKind::None
        }
        UiEvent::PreferHlsEnabled => {
            if !s.config.prefer_hls {
                s.config.prefer_hls = true;
                app.set_prefer_hls(true);
                let _ = cmd_tx.send(AppCommand::UpdateConfig(Box::new(s.config.clone())));
            }
            UiSyncKind::None
        }
        UiEvent::MediaControl(action) => apply_media_action(s, cmd_tx, action),
        UiEvent::AutoDuckStatus { active, source } => {
            app.set_auto_duck_active(active);
            app.set_auto_duck_source(SharedString::from(source));
            UiSyncKind::None
        }
        UiEvent::AutoVibeActiveApp(app_name) => {
            s.auto_vibe_active_app = app_name.clone();
            app.set_auto_vibe_active_app(SharedString::from(app_name));
            UiSyncKind::None
        }
        UiEvent::AutoVibeTriggered(trigger) => {
            if !s.preview_enabled && s.config.auto_vibe_enabled {
                s.status_notice = format!(
                    "Auto-Vibe ({}) -> {}",
                    trigger.detected_app, trigger.playlist_title
                );
                let _ = cmd_tx.send(AppCommand::PlayCollectionNow {
                    browse_id: trigger.playlist_id,
                    shuffle: trigger.shuffle,
                });
                return UiSyncKind::Full;
            }
            UiSyncKind::None
        }
        UiEvent::TrayControl(_)
        | UiEvent::ActivateWindow
        | UiEvent::ToggleIslandHotkey
        | UiEvent::RemoteControl(_)
        | UiEvent::RemoteSearchLoaded { .. } => UiSyncKind::None,
        UiEvent::ConfigSaved(res) => {
            match res {
                Ok(()) => app.set_settings_saved_note(SharedString::from("Saved to config.toml")),
                Err(err) => {
                    app.set_settings_saved_note(SharedString::from(format!("Save failed: {err}")))
                }
            }
            UiSyncKind::None
        }
        UiEvent::UpdateChecked { manual, result } => {
            s.update_checking = false;
            match result {
                Ok(crate::core::updater::UpdateCheckResult::UpToDate { current }) => {
                    s.pending_update = None;
                    s.update_status_note = format!("Lyra {current} is up to date.");
                    if manual {
                        s.status_notice = s.update_status_note.clone();
                    }
                }
                Ok(crate::core::updater::UpdateCheckResult::Available(info)) => {
                    let ver = info.version.clone();
                    let manual_download_only = matches!(
                        info.delivery,
                        crate::core::updater::UpdateDeliveryMode::SystemPackageManualDownload { .. }
                    );
                    s.update_status_note = match &info.delivery {
                        crate::core::updater::UpdateDeliveryMode::SystemPackageReady {
                            command,
                        } => format!(
                            "Lyra {ver} is available in your package repository. Run: {command}"
                        ),
                        crate::core::updater::UpdateDeliveryMode::SystemPackageManualDownload {
                            notice,
                        } => notice.clone(),
                        _ => format!("Lyra {ver} is ready to install."),
                    };
                    s.pending_update = Some(*info);
                    s.whats_new_for_update = true;
                    // Open What's New automatically when the update can be applied directly
                    // (or when the user manually clicked Check Updates). Avoid nagging on every
                    // launch when an Arch AUR install is tracking a GitHub-only dev pre-release.
                    if !s.window_hidden && (manual || !manual_download_only) {
                        s.whats_new_open = true;
                    }
                }
                Err(err) => {
                    s.update_status_note = format!("Update check failed: {err}");
                    if manual {
                        s.status_notice = s.update_status_note.clone();
                    }
                }
            }
            UiSyncKind::Full
        }
        UiEvent::UpdateDownloadProgress(ratio) => {
            s.update_download_progress = ratio.clamp(0.0, 1.0);
            app.set_update_download_progress(s.update_download_progress);
            UiSyncKind::None
        }
        UiEvent::UpdateInstallFinished(res) => {
            s.update_installing = false;
            match res {
                Ok(crate::core::updater::InstallOutcome::Restarting {
                    message,
                    relaunch_exe,
                }) => {
                    s.update_status_note = message;
                    s.restart_after_exit = relaunch_exe;
                    SavedSession::save_or_clear(s.snapshot_session().as_ref());
                    let _ = cmd_tx.send(AppCommand::AudioStop);
                    let _ = slint::quit_event_loop();
                }
                Ok(crate::core::updater::InstallOutcome::SystemPackage { notice, .. }) => {
                    s.update_status_note = notice.clone();
                    s.status_notice = notice;
                    s.whats_new_open = false;
                }
                Ok(crate::core::updater::InstallOutcome::OpenedExternal(msg)) => {
                    s.update_status_note = msg.clone();
                    s.status_notice = msg;
                    s.whats_new_open = false;
                }
                Err(err) => {
                    s.update_status_note = format!("Update failed: {err}");
                    s.status_notice = s.update_status_note.clone();
                }
            }
            UiSyncKind::Full
        }
    }
}

pub(super) fn sync_remote_snapshot(
    remote: &Rc<RefCell<RemoteBridge>>,
    s: &ShellState,
    img_cache: &UiImageCache,
    app: &AppWindow,
) {
    let bridge = remote.borrow();
    if !bridge.is_running() {
        return;
    }

    let total_secs = s
        .now_track
        .as_ref()
        .and_then(|t| s.live_duration_secs.or(t.duration_secs))
        .unwrap_or(0);
    let elapsed_secs = if s.preview_enabled {
        ((s.progress_ratio.clamp(0.0, 1.0)) * total_secs as f32).round() as u32
    } else {
        s.elapsed_secs
    };
    let elapsed_ms = if s.preview_enabled {
        u64::from(elapsed_secs) * 1000
    } else {
        s.elapsed_ms
    };

    let scale = app.window().scale_factor().max(1.0);
    let card_size = ThumbSize::card_for_scale_hq(scale, s.config.hq_thumbnails);
    let list_size = ThumbSize::list_for_scale(scale);

    let now_track = s.now_track.as_ref().map(|t| {
        let thumb_url = t.thumbnail_url.as_deref();
        let cover_img = img_cache
            .lookup_cached_only(thumb_url, card_size)
            .or_else(|| img_cache.lookup_cached_only(thumb_url, list_size))
            .or_else(|| app.get_now_has_cover().then(|| app.get_now_cover()));
        if let Some(img) = cover_img {
            bridge.update_cover_if_changed(&t.video_id, encode_slint_cover_to_png(&img));
        }
        let artist = if t.artists.is_empty() {
            t.album
                .clone()
                .unwrap_or_else(|| "YouTube Music".to_string())
        } else {
            t.artists.join(", ")
        };
        RemoteTrackItem {
            video_id: t.video_id.clone(),
            title: t.title.clone(),
            artist,
            album: t.album.clone(),
            duration_secs: s.live_duration_secs.or(t.duration_secs),
            duration_label: if total_secs > 0 {
                format_secs(total_secs)
            } else {
                t.duration_label()
            },
            thumbnail_url: t.thumbnail_url.clone(),
            liked: s.liked_ids.contains(&t.video_id),
            cover_rev: 0,
        }
    });
    if s.now_track.is_none() {
        bridge.update_cover_if_changed("", None);
    }

    let current_idx = s.queue.current_index();
    let queue: Vec<RemoteQueueEntry> = s
        .queue
        .items()
        .iter()
        .enumerate()
        .take(50)
        .map(|(idx, t)| RemoteQueueEntry {
            index: idx,
            video_id: t.video_id.clone(),
            title: t.title.clone(),
            artist: if t.artists.is_empty() {
                t.album
                    .clone()
                    .unwrap_or_else(|| "YouTube Music".to_string())
            } else {
                t.artists.join(", ")
            },
            duration_label: t.duration_label(),
            is_current: current_idx == Some(idx),
        })
        .collect();

    let track_id = s
        .now_track
        .as_ref()
        .map(|t| t.video_id.as_str())
        .unwrap_or("");
    let rom_slice = if s.config.lyrics_romanize && s.romanized_video_id == track_id {
        Some(s.romanized_lines.as_slice())
    } else {
        None
    };

    let lyrics = match &s.lyrics_state {
        LyricsState::Idle => RemoteLyricsSnapshot {
            status: "idle".to_string(),
            video_id: track_id.to_string(),
            active_index: -1,
            lines: Vec::new(),
        },
        LyricsState::Loading => RemoteLyricsSnapshot {
            status: "loading".to_string(),
            video_id: track_id.to_string(),
            active_index: -1,
            lines: Vec::new(),
        },
        LyricsState::Synced { lines, .. } => {
            let lead_ms = elapsed_ms.saturating_add(LYRIC_TIMING_LEAD_MS);
            let active_idx = active_line_index(lines, lead_ms)
                .map(|i| i as i32)
                .unwrap_or(-1);
            let out_lines = lines
                .iter()
                .enumerate()
                .map(|(i, l)| RemoteLyricLine {
                    time_ms: l.timestamp_ms,
                    text: l.text.clone(),
                    romaji: rom_slice
                        .and_then(|r| r.get(i))
                        .cloned()
                        .unwrap_or_default(),
                })
                .collect();
            RemoteLyricsSnapshot {
                status: "synced".to_string(),
                video_id: track_id.to_string(),
                active_index: active_idx,
                lines: out_lines,
            }
        }
        LyricsState::Plain { lines, .. } => {
            let out_lines = lines
                .iter()
                .enumerate()
                .map(|(i, text)| RemoteLyricLine {
                    time_ms: None,
                    text: text.clone(),
                    romaji: rom_slice
                        .and_then(|r| r.get(i))
                        .cloned()
                        .unwrap_or_default(),
                })
                .collect();
            RemoteLyricsSnapshot {
                status: "plain".to_string(),
                video_id: track_id.to_string(),
                active_index: -1,
                lines: out_lines,
            }
        }
        LyricsState::NotFound => RemoteLyricsSnapshot {
            status: "empty".to_string(),
            video_id: track_id.to_string(),
            active_index: -1,
            lines: Vec::new(),
        },
    };

    bridge.update_snapshot(RemoteSnapshot {
        is_playing: s.is_playing,
        is_buffering: s.show_buffering_indicator(),
        volume: s.config.volume,
        muted: s.muted,
        shuffle: s.queue.is_shuffle(),
        repeat_mode: s.queue.repeat_mode().as_str().to_string(),
        autoplay_enabled: s.config.autoplay_enabled,
        dark_mode: s.config.dark_mode,
        auto_duck_active: app.get_auto_duck_active(),
        auto_duck_source: app.get_auto_duck_source().to_string(),
        island_enabled: s.config.island_enabled,
        pet_enabled: s.config.pet_enabled,
        elapsed_secs,
        duration_secs: total_secs,
        progress_ratio: s.progress_ratio,
        now_track,
        queue,
        lyrics,
        search: Default::default(),
    });
}

#[allow(clippy::too_many_arguments)]
fn handle_remote_action(
    action: RemoteAction,
    s: &mut ShellState,
    app: &AppWindow,
    cmd_tx: &UnboundedSender<AppCommand>,
    island: &Rc<RefCell<IslandController>>,
    island_sink: &IslandActionSink,
    desktop_pet: &Rc<RefCell<DesktopPetController>>,
    pet_sink: &PetActionSink,
    remote: &Rc<RefCell<RemoteBridge>>,
) -> UiSyncKind {
    match action {
        RemoteAction::TogglePlay => apply_media_action(s, cmd_tx, MediaAction::Toggle),
        RemoteAction::Next => apply_media_action(s, cmd_tx, MediaAction::Next),
        RemoteAction::Previous => apply_media_action(s, cmd_tx, MediaAction::Previous),
        RemoteAction::Seek(secs) => {
            if let Some(track) = &s.now_track {
                let total = s.live_duration_secs.or(track.duration_secs).unwrap_or(0);
                let clamped = if total > 0 {
                    secs.clamp(0.0, total as f32)
                } else {
                    secs.max(0.0)
                };
                s.elapsed_secs = clamped.round() as u32;
                s.elapsed_ms = (clamped * 1000.0).round() as u64;
                if total > 0 {
                    s.progress_ratio = (clamped / total as f32).clamp(0.0, 1.0);
                }
                s.seek_hold_until = Some(Instant::now() + Duration::from_millis(850));
                if !s.preview_enabled {
                    let _ = cmd_tx.send(AppCommand::AudioSeek(clamped));
                }
                return UiSyncKind::Full;
            }
            UiSyncKind::None
        }
        RemoteAction::SetVolume(vol) => {
            let v = vol.clamp(0.0, 1.0);
            s.config.volume = v;
            s.muted = false;
            app.set_volume_ratio(v);
            app.set_muted(false);
            let _ = cmd_tx.send(AppCommand::AudioVolume {
                volume: v,
                muted: false,
            });
            let _ = cmd_tx.send(AppCommand::UpdateConfig(Box::new(s.config.clone())));
            UiSyncKind::None
        }
        RemoteAction::ToggleMute => {
            s.muted = !s.muted;
            app.set_muted(s.muted);
            let _ = cmd_tx.send(AppCommand::AudioVolume {
                volume: s.config.volume,
                muted: s.muted,
            });
            UiSyncKind::None
        }
        RemoteAction::ToggleLike => {
            if let Some(track) = s.now_track.clone() {
                let now_liked = if s.liked_ids.contains(&track.video_id) {
                    s.liked_ids.remove(&track.video_id);
                    false
                } else {
                    s.liked_ids.insert(track.video_id.clone());
                    true
                };
                if !s.preview_enabled {
                    let _ = cmd_tx.send(AppCommand::SetTrackLiked {
                        video_id: track.video_id,
                        liked: now_liked,
                    });
                }
                return UiSyncKind::Full;
            }
            UiSyncKind::None
        }
        RemoteAction::ToggleShuffle => {
            s.queue.toggle_shuffle();
            UiSyncKind::Full
        }
        RemoteAction::CycleRepeat => {
            s.queue.cycle_repeat();
            UiSyncKind::Full
        }
        RemoteAction::ToggleAutoplay => {
            s.config.autoplay_enabled = !s.config.autoplay_enabled;
            app.set_autoplay_enabled(s.config.autoplay_enabled);
            let _ = cmd_tx.send(AppCommand::UpdateConfig(Box::new(s.config.clone())));
            UiSyncKind::None
        }
        RemoteAction::JumpQueue(idx) => {
            let items = s.queue.items().to_vec();
            if idx < items.len()
                && let Some(track) = s.play_track_list(items, idx)
            {
                if !s.preview_enabled {
                    let _ = cmd_tx.send(AppCommand::PlayTrack { track });
                    if let Some(next_id) = s.next_queue_video_id() {
                        let _ = cmd_tx.send(AppCommand::PrefetchTrack { video_id: next_id });
                    }
                    if let Some(seed) = s.take_autoplay_seed_if_needed() {
                        let _ = cmd_tx.send(AppCommand::LoadAutoplayRadio {
                            seed_video_id: seed,
                        });
                    }
                }
                return UiSyncKind::Full;
            }
            UiSyncKind::None
        }
        RemoteAction::RemoveQueue(idx) => {
            if let Some(vid) = s.queue.items().get(idx).map(|t| t.video_id.clone())
                && s.queue.remove_by_id(&vid)
            {
                return UiSyncKind::Full;
            }
            UiSyncKind::None
        }
        RemoteAction::ClearUpNext => {
            s.queue.clear_upcoming();
            UiSyncKind::Full
        }
        RemoteAction::RequestLyrics => {
            if let Some(track) = s.now_track.clone()
                && !s.preview_enabled
                && s.lyrics_loaded_video_id != track.video_id
            {
                s.lyrics_loaded_video_id = track.video_id.clone();
                s.lyrics_state = LyricsState::Loading;
                let _ = cmd_tx.send(AppCommand::LoadLyrics { track });
            }
            UiSyncKind::None
        }
        RemoteAction::Search { request_id, query } => {
            remote
                .borrow()
                .set_search_loading(request_id, query.clone());
            let _ = cmd_tx.send(AppCommand::RemoteSearch { request_id, query });
            UiSyncKind::None
        }
        RemoteAction::PlayTrack(track) => {
            s.select_track(track.clone());
            if !s.preview_enabled {
                let _ = cmd_tx.send(AppCommand::PlayTrack { track });
                if let Some(next_id) = s.next_queue_video_id() {
                    let _ = cmd_tx.send(AppCommand::PrefetchTrack { video_id: next_id });
                }
                if let Some(seed) = s.take_autoplay_seed_if_needed() {
                    let _ = cmd_tx.send(AppCommand::LoadAutoplayRadio {
                        seed_video_id: seed,
                    });
                }
            }
            UiSyncKind::Full
        }
        RemoteAction::QueueTrack(track) => {
            s.queue.add_to_end(track);
            UiSyncKind::Full
        }
        RemoteAction::ToggleIsland => {
            if !s.config.island_enabled {
                s.config.island_enabled = true;
                app.set_island_enabled(true);
                let _ = cmd_tx.send(AppCommand::UpdateConfig(Box::new(s.config.clone())));
            }
            toggle_manual_summon(island, s, cmd_tx, island_sink);
            sync_audio_tick_interval(s, app, cmd_tx, island.borrow().is_visible());
            UiSyncKind::None
        }
        RemoteAction::TogglePet => {
            s.config.pet_enabled = !s.config.pet_enabled;
            app.set_pet_enabled(s.config.pet_enabled);
            let _ = cmd_tx.send(AppCommand::UpdateConfig(Box::new(s.config.clone())));
            sync_desktop_pet(desktop_pet, s, pet_sink);
            UiSyncKind::None
        }
        RemoteAction::PatPet => {
            if s.config.pet_enabled {
                crate::ui::pet::trigger_pet_reaction(desktop_pet, "pet", 1450);
            }
            UiSyncKind::None
        }
        RemoteAction::TreatPet => {
            if s.config.pet_enabled {
                crate::ui::pet::trigger_pet_reaction(desktop_pet, "treat", 1800);
            }
            UiSyncKind::None
        }
    }
}

fn apply_media_action(
    s: &mut ShellState,
    cmd_tx: &UnboundedSender<AppCommand>,
    action: MediaAction,
) -> UiSyncKind {
    match action {
        MediaAction::Play => {
            if let Some(track) = s.now_track.clone()
                && !s.is_playing
            {
                s.is_playing = true;
                if !s.preview_enabled {
                    if s.stream_active {
                        let _ = cmd_tx.send(AppCommand::AudioResume);
                    } else {
                        s.stream_active = true;
                        s.set_buffering(true);
                        s.status_notice.clear();
                        let start_at_secs = s.elapsed_secs as f32;
                        if start_at_secs > 1.0 {
                            s.seek_hold_until =
                                Some(Instant::now() + Duration::from_millis(900));
                        }
                        let _ = cmd_tx.send(AppCommand::PlayTrackAt {
                            track,
                            start_at_secs,
                        });
                        if let Some(next_id) = s.next_queue_video_id() {
                            let _ = cmd_tx.send(AppCommand::PrefetchTrack { video_id: next_id });
                        }
                        if let Some(seed) = s.take_autoplay_seed_if_needed() {
                            let _ = cmd_tx.send(AppCommand::LoadAutoplayRadio {
                                seed_video_id: seed,
                            });
                        }
                    }
                }
                return UiSyncKind::Full;
            }
            UiSyncKind::None
        }
        MediaAction::Pause => {
            if s.now_track.is_some() && s.is_playing {
                s.is_playing = false;
                if !s.preview_enabled {
                    let _ = cmd_tx.send(AppCommand::AudioPause);
                }
                return UiSyncKind::Full;
            }
            UiSyncKind::None
        }
        MediaAction::Toggle => {
            let next = if s.is_playing {
                MediaAction::Pause
            } else {
                MediaAction::Play
            };
            apply_media_action(s, cmd_tx, next)
        }
        MediaAction::Next => {
            if let Some(track) = s.step_queue(1) {
                if !s.preview_enabled {
                    let _ = cmd_tx.send(AppCommand::PlayTrack { track });
                    if let Some(next_id) = s.next_queue_video_id() {
                        let _ = cmd_tx.send(AppCommand::PrefetchTrack { video_id: next_id });
                    }
                    if let Some(seed) = s.take_autoplay_seed_if_needed() {
                        let _ = cmd_tx.send(AppCommand::LoadAutoplayRadio {
                            seed_video_id: seed,
                        });
                    }
                }
                return UiSyncKind::Full;
            }
            UiSyncKind::None
        }
        MediaAction::Previous => {
            if let Some(track) = s.step_queue(-1) {
                if !s.preview_enabled {
                    let _ = cmd_tx.send(AppCommand::PlayTrack { track });
                }
                return UiSyncKind::Full;
            }
            UiSyncKind::None
        }
        MediaAction::Stop => {
            if s.now_track.is_some() {
                s.is_playing = false;
                s.set_buffering(false);
                s.stream_active = false;
                s.progress_ratio = 0.0;
                s.elapsed_ms = 0;
                s.elapsed_secs = 0;
                if !s.preview_enabled {
                    let _ = cmd_tx.send(AppCommand::AudioStop);
                }
                return UiSyncKind::Full;
            }
            UiSyncKind::None
        }
        MediaAction::SeekToMs(ms) => {
            let dur = s
                .live_duration_secs
                .or_else(|| s.now_track.as_ref().and_then(|t| t.duration_secs));
            if let Some(dur) = dur.filter(|&d| d > 0) {
                let dur_ms = u64::from(dur) * 1000;
                let clamped_ms = ms.min(dur_ms);
                let r = (clamped_ms as f32 / dur_ms as f32).clamp(0.0, 1.0);
                s.progress_ratio = r;
                s.elapsed_ms = clamped_ms;
                s.elapsed_secs = (clamped_ms / 1000) as u32;
                s.seek_hold_until =
                    Some(Instant::now() + Duration::from_millis(900));
                if !s.preview_enabled {
                    let _ = cmd_tx.send(AppCommand::AudioSeek(r));
                }
                return UiSyncKind::Full;
            }
            UiSyncKind::None
        }
        MediaAction::SeekBySecs(delta) => {
            let target_secs = (i64::from(s.elapsed_secs) + i64::from(delta)).max(0) as u64;
            apply_media_action(s, cmd_tx, MediaAction::SeekToMs(target_secs * 1000))
        }
    }
}

fn sync_audio_tick_interval(
    s: &mut ShellState,
    app: &AppWindow,
    cmd_tx: &UnboundedSender<AppCommand>,
    island_visible: bool,
) {
    let target_ms = if s.is_window_backgrounded() {
        if island_visible && s.is_playing {
            if matches!(s.lyrics_state, LyricsState::Synced { .. }) {
                TICK_INTERVAL_FAST_MS
            } else {
                TICK_INTERVAL_NORMAL_MS
            }
        } else {
            TICK_INTERVAL_TRAY_MS
        }
    } else if s.history.current() == "lyrics" || app.get_right_drawer() == "lyrics" {
        TICK_INTERVAL_FAST_MS
    } else {
        TICK_INTERVAL_NORMAL_MS
    };
    if s.last_tick_interval_ms != target_ms {
        s.last_tick_interval_ms = target_ms;
        let _ = cmd_tx.send(AppCommand::SetTickIntervalMs(target_ms));
    }
}

fn hide_window_to_tray(
    s: &mut ShellState,
    img_cache: &mut UiImageCache,
    models: &UiModels,
    island: &Rc<RefCell<IslandController>>,
    island_sink: &IslandActionSink,
    app: &AppWindow,
    cmd_tx: &UnboundedSender<AppCommand>,
) {
    s.window_hidden = true;
    s.window_minimized = false;
    s.suggestions_open = false;
    s.live_suggestions = Default::default();
    s.suggestions_cache.clear();
    s.romanize_cache.clear();
    s.romanized_video_id.clear();
    s.romanized_lines.clear();
    s.romanize_loading = false;
    if !s.config.island_enabled {
        s.lyrics_state = LyricsState::Idle;
        s.lyrics_loaded_video_id.clear();
        let _ = cmd_tx.send(AppCommand::CancelLyrics);
    }
    s.last_active_lyric_idx = None;
    s.track_menu_track = None;
    s.playlist_menu_id = None;
    s.rename_playlist_id = None;
    s.whats_new_open = false;
    app.set_tray_hidden(true);
    app.set_settings_open(false);
    app.set_whats_new_open(false);
    app.set_suggestions_open(false);
    app.set_track_menu_open(false);
    app.set_playlist_menu_open(false);
    app.set_rename_playlist_open(false);
    app.set_collection_has_cover(false);
    app.set_collection_cover(Image::default());
    models.clear_all_for_tray();
    img_cache.clear_all();
    app.set_now_has_cover(false);
    app.set_now_cover(Image::default());
    app.set_now_has_cover_large(false);
    app.set_now_cover_large(Image::default());
    app.set_lyrics_has_backdrop(false);
    app.set_lyrics_backdrop(Image::default());
    app.set_search_top_result_has_cover(false);
    app.set_search_top_result_cover(Image::default());
    app.set_has_account_avatar(false);
    app.set_account_avatar(Image::default());
    app.set_cat_mascot(Image::default());
    app.set_cat_sleeping(Image::default());
    app.set_cat_vibing(Image::default());
    app.set_cat_empty(Image::default());
    app.set_cat_error(Image::default());
    cat_assets::clear_icon_pack_previews(app);
    island.borrow_mut().on_entered_tray();
    sync_island(island, s, cmd_tx, island_sink);
    sync_audio_tick_interval(s, app, cmd_tx, island.borrow().is_visible());
    crate::core::mem::trim_heap_now();
    // Run follow-up trims after the OS window surface unmaps its software framebuffer and
    // any transient tray Island/Pet initialization pages settle.
    slint::Timer::single_shot(Duration::from_millis(120), || {
        crate::core::mem::trim_heap_now();
    });
    slint::Timer::single_shot(Duration::from_millis(450), || {
        crate::core::mem::trim_heap_now();
    });
}

/// Decodes the local 0600 disk-cached Google avatar (`~/.config/lyra/account_avatar.img`,
/// ~6-12 KB) directly into `AppWindow` so it survives thumbnail LRU churn and minimize-to-tray
/// restore instantaneously with zero network roundtrips.
fn reload_cached_account_avatar(app: &AppWindow, is_authenticated: bool) {
    if !is_authenticated {
        app.set_has_account_avatar(false);
        app.set_account_avatar(Image::default());
        return;
    }
    let Some(bytes) = crate::auth::load_cached_account_avatar_bytes() else {
        return;
    };
    let scale = app.window().scale_factor().max(1.0);
    if let Ok(thumb) = thumbnails::decode_and_downscale(&bytes, ThumbSize::list_for_scale(scale)) {
        app.set_account_avatar(thumb.to_slint_image());
        app.set_has_account_avatar(true);
    }
}

#[cfg(target_os = "windows")]
fn is_main_window_minimized(app: &AppWindow) -> bool {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    #[link(name = "user32")]
    unsafe extern "system" {
        fn IsIconic(hwnd: isize) -> i32;
    }
    let handle = app.window().window_handle();
    if let Ok(wh) = handle.window_handle()
        && let RawWindowHandle::Win32(h) = wh.as_raw()
    {
        // SAFETY: Valid live Win32 HWND obtained from Slint's `WindowHandle` on UI thread.
        return unsafe { IsIconic(h.hwnd.get()) != 0 };
    }
    app.window().is_minimized()
}

#[cfg(not(target_os = "windows"))]
fn is_main_window_minimized(app: &AppWindow) -> bool {
    app.window().is_minimized()
}

#[cfg(target_os = "windows")]
fn focus_window_platform(app: &AppWindow) {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    let handle = app.window().window_handle();
    if let Ok(wh) = handle.window_handle()
        && let RawWindowHandle::Win32(h) = wh.as_raw()
    {
        crate::integrations::single_instance::focus_hwnd(h.hwnd.get());
    }
}

#[cfg(not(target_os = "windows"))]
fn focus_window_platform(_app: &AppWindow) {}

fn restore_window_from_tray(s: &mut ShellState, app: &AppWindow) {
    s.window_hidden = false;
    s.window_minimized = false;
    app.set_app_entered(true);
    app.set_tray_hidden(false);
    let scale = app.window().scale_factor().max(1.0);
    cat_assets::load_cat_assets(app, scale, &s.config.app_icon_pack);
    reload_cached_account_avatar(app, s.is_authenticated);
    app.window().set_minimized(false);
    let _ = app.show();
    focus_window_platform(app);
}

fn sync_discord_rpc(s: &ShellState, discord: &mut DiscordRpcBridge) {
    let total_secs = s
        .live_duration_secs
        .or_else(|| s.now_track.as_ref().and_then(|t| t.duration_secs));
    discord.sync(s.now_track.as_ref(), s.is_playing, s.elapsed_secs, total_secs);
}

fn sync_media_controls(
    s: &ShellState,
    media: &mut Option<MediaControlsBridge>,
    force_progress: bool,
) {
    if let Some(bridge) = media.as_mut() {
        let total_secs = s
            .live_duration_secs
            .or_else(|| s.now_track.as_ref().and_then(|t| t.duration_secs));
        bridge.sync(
            s.now_track.as_ref(),
            s.is_playing,
            s.elapsed_ms,
            total_secs,
            force_progress,
        );
    }
}

/// Triggers on-demand romanization for the currently playing track's lyrics if enabled and
/// non-Latin script lines are present (instant hit from 4-song LRU cache when available).
pub(super) fn maybe_request_lyrics_romanization(
    s: &mut ShellState,
    cmd_tx: &UnboundedSender<AppCommand>,
) {
    if !s.config.lyrics_romanize || s.preview_enabled || s.window_hidden {
        return;
    }
    let Some(vid) = s.now_track.as_ref().map(|t| t.video_id.clone()) else {
        return;
    };
    if !crate::lyrics::romanize::lyrics_have_non_latin(&s.lyrics_state) {
        s.romanize_loading = false;
        return;
    }
    if s.romanized_video_id == vid && s.romanized_lines.iter().any(|l| !l.is_empty()) {
        s.romanize_loading = false;
        return;
    }
    if let Some(cached) = s.romanize_cache.get(&vid).cloned()
        && cached.iter().any(|l| !l.is_empty())
    {
        s.romanized_video_id = vid;
        s.romanized_lines = cached;
        s.romanize_loading = false;
        return;
    }
    if s.romanize_loading {
        return;
    }
    let raw_lines = crate::lyrics::romanize::extract_raw_lines(&s.lyrics_state);
    if raw_lines.is_empty() {
        return;
    }
    s.romanize_loading = true;
    let _ = cmd_tx.send(AppCommand::RomanizeLyrics {
        video_id: vid,
        lines: raw_lines,
    });
}

/// Builds visible synced lyric items and returns `(visible_active_idx, items)`.
/// Each item keeps its original index in `id` so click-to-seek maps back accurately even
/// when instrumental markers are hidden in Settings.
fn build_synced_lyric_items(
    lines: &[LyricLine],
    romanized: Option<&[String]>,
    active_idx: Option<usize>,
    active_progress: f32,
    show_instrumental: bool,
) -> (i32, Vec<LyricLineItem>) {
    let mut visible_active = -1i32;
    let mut out = Vec::with_capacity(lines.len());
    for (orig_idx, line) in lines.iter().enumerate() {
        if !show_instrumental && line.is_instrumental {
            continue;
        }
        let is_active = active_idx == Some(orig_idx);
        if is_active {
            visible_active = out.len() as i32;
        }
        let ts_secs = line.timestamp_ms.map(|ms| (ms / 1000) as u32).unwrap_or(0);
        let (is_past, distance) = match active_idx {
            Some(act) => (orig_idx < act, orig_idx.abs_diff(act).min(4) as i32),
            None => (false, (orig_idx + 1).min(4) as i32),
        };
        let rom_text = if line.is_instrumental {
            ""
        } else {
            romanized
                .and_then(|r| r.get(orig_idx))
                .map(String::as_str)
                .unwrap_or("")
        };
        out.push(LyricLineItem {
            id: orig_idx as i32,
            time_label: SharedString::from(format_secs(ts_secs)),
            text: SharedString::from(&line.text),
            romanized: SharedString::from(rom_text),
            active: is_active,
            is_past,
            distance,
            is_instrumental: line.is_instrumental,
            seekable: line.timestamp_ms.is_some(),
            line_progress: if is_active {
                active_progress.clamp(0.0, 1.0)
            } else if is_past {
                1.0
            } else {
                0.0
            },
        });
    }
    (visible_active, out)
}

/// Lightweight 200 ms playback tick update: touches Slint properties only when values
/// visibly change (elapsed second changed, progress moved >= ~1 px, or active lyric line changed)
/// so the software renderer stays near idle CPU while playing.
fn sync_playback_tick(
    s: &mut ShellState,
    models: &UiModels,
    media: &mut Option<MediaControlsBridge>,
    discord: &mut DiscordRpcBridge,
    app: &AppWindow,
) {
    let show_buf = s.show_buffering_indicator();
    if app.get_is_buffering() != show_buf {
        app.set_is_buffering(show_buf);
    }
    if (s.progress_ratio - s.last_ui_progress_ratio).abs() >= 0.0008
        || s.progress_ratio <= 0.0
        || s.progress_ratio >= 0.999
    {
        s.last_ui_progress_ratio = s.progress_ratio;
        app.set_progress_ratio(s.progress_ratio);
    }
    sync_media_controls(s, media, false);
    sync_discord_rpc(s, discord);
    if let Some(track) = &s.now_track {
        let total_secs = s.live_duration_secs.or(track.duration_secs).unwrap_or(0);
        let elapsed_secs = if s.preview_enabled {
            ((s.progress_ratio.clamp(0.0, 1.0)) * total_secs as f32).round() as u32
        } else {
            s.elapsed_secs
        };
        if s.last_ui_elapsed_secs != Some(elapsed_secs) {
            s.last_ui_elapsed_secs = Some(elapsed_secs);
            app.set_elapsed_label(SharedString::from(format_secs(elapsed_secs)));
        }
        if s.last_ui_duration_secs != Some(total_secs) {
            s.last_ui_duration_secs = Some(total_secs);
            app.set_duration_label(SharedString::from(if total_secs > 0 {
                format_secs(total_secs)
            } else {
                track.duration_label()
            }));
        }

        let lyrics_visible =
            s.history.current() == "lyrics" || app.get_right_drawer() == "lyrics";
        if lyrics_visible && let LyricsState::Synced { lines, .. } = &s.lyrics_state {
            let elapsed_ms = if s.preview_enabled {
                u64::from(elapsed_secs) * 1000
            } else {
                s.elapsed_ms
            };
            let lead_ms = elapsed_ms.saturating_add(LYRIC_TIMING_LEAD_MS);
            let active_idx = active_line_index(lines, lead_ms);
            let line_prog = active_idx
                .map(|i| active_line_progress(lines, i, lead_ms))
                .unwrap_or(0.0);
            if active_idx != s.last_active_lyric_idx {
                s.last_active_lyric_idx = active_idx;
                s.last_active_lyric_progress = line_prog;
                let rom_slice = if s.config.lyrics_romanize && s.romanized_video_id == track.video_id {
                    Some(s.romanized_lines.as_slice())
                } else {
                    None
                };
                let (visible_idx, lyric_items) = build_synced_lyric_items(
                    lines,
                    rom_slice,
                    active_idx,
                    line_prog,
                    s.config.lyrics_show_instrumental,
                );
                app.set_active_lyric_index(visible_idx);
                sync_vec_model(&models.lyric_lines, &lyric_items);
            } else if active_idx.is_some()
                && s.history.current() == "lyrics"
                && (line_prog - s.last_active_lyric_progress).abs() >= 0.025
            {
                use slint::Model;
                let vis = app.get_active_lyric_index();
                if let Ok(vis_idx) = usize::try_from(vis)
                    && let Some(mut row) = models.lyric_lines.row_data(vis_idx)
                    && row.is_instrumental
                {
                    let prev_dots = (s.last_active_lyric_progress / 0.30).floor() as i32;
                    let next_dots = (line_prog / 0.30).floor() as i32;
                    if prev_dots != next_dots {
                        row.line_progress = line_prog;
                        models.lyric_lines.set_row_data(vis_idx, row);
                        s.last_active_lyric_progress = line_prog;
                    }
                }
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn to_track_item(
    t: &Track,
    liked: bool,
    downloaded: bool,
    is_placeholder: bool,
    fetch_missing: bool,
    release_when_offscreen: bool,
    list_size: ThumbSize,
    budget: &mut ThumbFetchBudget,
    img_cache: &mut UiImageCache,
    cmd_tx: &UnboundedSender<AppCommand>,
) -> TrackItem {
    let cover = if is_placeholder {
        None
    } else if budget.allow(t.thumbnail_url.as_deref(), list_size, fetch_missing) {
        img_cache.lookup_or_request(t.thumbnail_url.as_deref(), list_size, cmd_tx)
    } else if release_when_offscreen {
        None
    } else {
        img_cache.lookup_cached_only(t.thumbnail_url.as_deref(), list_size)
    };
    let has_cover = cover.is_some();
    TrackItem {
        id: SharedString::from(&t.video_id),
        title: SharedString::from(&t.title),
        subtitle: SharedString::from(t.subtitle()),
        artist: SharedString::from(t.artists.join(", ")),
        album: SharedString::from(t.album.as_deref().unwrap_or("")),
        duration: SharedString::from(t.duration_label()),
        liked,
        downloaded,
        is_placeholder,
        cover: cover.unwrap_or_default(),
        has_cover,
    }
}

#[allow(clippy::too_many_arguments)]
fn to_card_item(
    c: &ShelfCard,
    is_placeholder: bool,
    fetch_missing: bool,
    release_when_offscreen: bool,
    card_size: ThumbSize,
    budget: &mut ThumbFetchBudget,
    img_cache: &mut UiImageCache,
    cmd_tx: &UnboundedSender<AppCommand>,
) -> ShelfCardItem {
    // Ensure even older cached `=w96` Google CDN URLs (e.g. from StartupCache) fetch crisp
    // 256px source art when HD Covers are enabled.
    let upgraded_url = if !is_placeholder && card_size.target_px() >= 148 {
        c.thumbnail_url
            .as_deref()
            .map(|u| crate::innertube::parse::upgrade_google_thumb_url(u, 256))
    } else {
        None
    };
    let thumb_url = upgraded_url.as_deref().or(c.thumbnail_url.as_deref());
    let cover = if is_placeholder {
        None
    } else if budget.allow(thumb_url, card_size, fetch_missing) {
        img_cache.lookup_or_request(thumb_url, card_size, cmd_tx)
    } else if release_when_offscreen {
        None
    } else {
        img_cache.lookup_cached_only(thumb_url, card_size)
    };
    let has_cover = cover.is_some();
    ShelfCardItem {
        id: SharedString::from(&c.id),
        title: SharedString::from(&c.title),
        subtitle: SharedString::from(&c.subtitle),
        is_placeholder,
        cover: cover.unwrap_or_default(),
        has_cover,
    }
}

fn build_transfer_row_item(
    r: &crate::transfer::TransferRow,
    list_size: ThumbSize,
    fetch_match_cover: bool,
    img_cache: &mut UiImageCache,
    cmd_tx: &UnboundedSender<AppCommand>,
) -> TransferRowItem {
    let sel_cand = r.selected_candidate();
    let sel_track = sel_cand.map(|c| &c.track);
    let src_cov = img_cache.lookup_or_request(r.source.cover_url.as_deref(), list_size, cmd_tx);
    let has_source_cover = src_cov.is_some();
    let match_cov = if fetch_match_cover {
        sel_track.and_then(|t| {
            img_cache.lookup_or_request(t.thumbnail_url.as_deref(), list_size, cmd_tx)
        })
    } else {
        None
    };
    let has_match_cover = match_cov.is_some();
    TransferRowItem {
        index: r.index as i32,
        track_number: (r.index + 1) as i32,
        source_title: SharedString::from(&r.source.title),
        source_artist: SharedString::from(r.source.artists_label()),
        source_duration: SharedString::from(
            r.source.duration_secs.map(format_secs).unwrap_or_default(),
        ),
        source_cover: src_cov.unwrap_or_default(),
        has_source_cover,
        match_id: SharedString::from(sel_track.map(|t| t.video_id.as_str()).unwrap_or("")),
        match_title: SharedString::from(sel_track.map(|t| t.title.as_str()).unwrap_or("")),
        match_subtitle: SharedString::from(sel_track.map(Track::subtitle).unwrap_or_default()),
        match_duration: SharedString::from(
            sel_track.map(Track::duration_label).unwrap_or_default(),
        ),
        match_cover: match_cov.unwrap_or_default(),
        has_match_cover,
        score_label: SharedString::from(
            sel_cand.map(|c| format!("{}%", c.score)).unwrap_or_default(),
        ),
        reason: SharedString::from(&r.reason),
        status: SharedString::from(r.status_tag()),
        included: r.included,
        reviewed: r.reviewed,
        has_match: sel_track.is_some(),
    }
}

pub(super) fn sync_ui(
    s: &mut ShellState,
    img_cache: &mut UiImageCache,
    models: &UiModels,
    media: &mut Option<MediaControlsBridge>,
    discord: &mut DiscordRpcBridge,
    app: &AppWindow,
    cmd_tx: &UnboundedSender<AppCommand>,
) {
    sync_ui_inner(s, img_cache, models, media, discord, app, cmd_tx, false);
}

#[allow(clippy::too_many_arguments)]
fn sync_ui_inner(
    s: &mut ShellState,
    img_cache: &mut UiImageCache,
    models: &UiModels,
    media: &mut Option<MediaControlsBridge>,
    discord: &mut DiscordRpcBridge,
    app: &AppWindow,
    cmd_tx: &UnboundedSender<AppCommand>,
    thumbs_only: bool,
) {
    if s.window_hidden {
        if !thumbs_only {
            sync_audio_tick_interval(s, app, cmd_tx, false);
            sync_media_controls(s, media, true);
            sync_discord_rpc(s, discord);
        }
        return;
    }

    let active_view = s.history.current().to_string();
    let queue_drawer_open = app.get_right_drawer() == "queue";
    let is_placeholder = s.preview_enabled;

    if !thumbs_only {
        sync_audio_tick_interval(s, app, cmd_tx, false);
        app.set_active_view(SharedString::from(&active_view));
        app.set_can_go_back(s.history.can_go_back());
        app.set_can_go_forward(s.history.can_go_forward());
        app.set_preview_placeholders(s.preview_enabled);
        app.set_is_authenticated(s.is_authenticated);
        app.set_google_login_busy(s.google_login_busy);
        app.set_auth_status_note(SharedString::from(&s.auth_status_note));
        if let Some(profile) = &s.account_profile {
            app.set_account_name(SharedString::from(&profile.name));
            app.set_account_handle(SharedString::from(&profile.handle));
            app.set_account_email(SharedString::from(&profile.email));
        } else {
            app.set_account_name(SharedString::from(""));
            app.set_account_handle(SharedString::from(""));
            app.set_account_email(SharedString::from(""));
        }
        app.set_library_state(SharedString::from(if s.preview_enabled {
            "ready"
        } else {
            s.library_state.as_str()
        }));
        app.set_library_error(SharedString::from(&s.library_error));
        app.set_downloads_summary(SharedString::from(s.downloads_summary()));
        app.set_download_status(SharedString::from(&s.download_status));
        app.set_active_mood(SharedString::from(&s.active_mood));
        app.set_submitted_query(SharedString::from(&s.submitted_query));
        app.set_search_filter(SharedString::from(&s.search_filter));
        app.set_error_message(SharedString::from(&s.error_message));
        let notice_lower = s.status_notice.to_ascii_lowercase();
        let show_settings_btn = notice_lower.contains("settings")
            || notice_lower.contains("sign in")
            || notice_lower.contains("cookie")
            || notice_lower.contains("yt-dlp");
        app.set_status_notice(SharedString::from(&s.status_notice));
        app.set_status_notice_show_settings(show_settings_btn);
        if s.status_notice != s.last_synced_notice {
            s.last_synced_notice = s.status_notice.clone();
            if !s.status_notice.is_empty() && !show_settings_btn {
                let expected = SharedString::from(&s.status_notice);
                let weak_notice = app.as_weak();
                slint::Timer::single_shot(Duration::from_secs(4), move || {
                    if let Some(app) = weak_notice.upgrade()
                        && app.get_status_notice() == expected
                    {
                        app.invoke_dismiss_notice();
                    }
                });
            }
        }

        let mood_labels: Vec<SharedString> = if !s.preview_enabled && !s.live_moods.is_empty() {
            s.live_moods
                .iter()
                .map(|m| SharedString::from(&m.label))
                .collect()
        } else {
            ["Feel good", "Relax", "Focus", "Energize", "Workout", "Sleep", "Commute", "Sad"]
                .into_iter()
                .map(SharedString::from)
                .collect()
        };
        sync_vec_model(&models.mood_labels, &mood_labels);

        let content_state = if s.preview_enabled {
            "ready"
        } else {
            s.content_state.as_str()
        };
        app.set_content_state(SharedString::from(content_state));

        if !s.is_authenticated && app.get_has_account_avatar() {
            app.set_has_account_avatar(false);
            app.set_account_avatar(Image::default());
        }

        app.set_spotify_signed_in(s.spotify_signed_in);
        app.set_spotify_login_busy(s.spotify_login_busy);
        app.set_spotify_account_name(SharedString::from(&s.spotify_account_name));
        app.set_selected_spotify_id(SharedString::from(&s.selected_spotify_id));
        app.set_transfer_badge(SharedString::from(s.transfer_sidebar_badge()));
        app.set_transfer_progress_ratio(s.transfer_progress_ratio());

        // Auto-Updater & What's New state (0 retained lines while modal is closed)
        app.set_auto_check_updates(s.config.auto_check_updates);
        app.set_update_channel(SharedString::from(&s.config.update_channel));
        app.set_update_checking(s.update_checking);
        app.set_update_installing(s.update_installing);
        app.set_update_ready_to_restart(s.update_ready_to_restart);
        app.set_update_download_progress(s.update_download_progress);
        app.set_update_available(s.pending_update.is_some() || s.update_ready_to_restart);
        app.set_update_latest_version(SharedString::from(
            s.pending_update
                .as_ref()
                .map(|u| u.version.as_str())
                .unwrap_or(if s.update_ready_to_restart {
                    "Ready to restart"
                } else {
                    ""
                }),
        ));
        let action_label = if s.update_ready_to_restart {
            "Restart Lyra"
        } else if let Some(upd) = &s.pending_update {
            upd.action_label()
        } else {
            "Update now"
        };
        app.set_update_action_label(SharedString::from(action_label));
        let method_label = if s.update_ready_to_restart {
            "Updated on disk, ready to restart".to_string()
        } else if let Some(upd) = &s.pending_update {
            upd.method_label()
        } else {
            "Silent in-place update".to_string()
        };
        app.set_update_method_label(SharedString::from(method_label));
        app.set_update_status_note(SharedString::from(&s.update_status_note));
        app.set_whats_new_open(s.whats_new_open);
        app.set_rename_playlist_open(s.rename_playlist_id.is_some());
        if s.whats_new_open {
            if s.update_ready_to_restart {
                app.set_whats_new_for_update(true);
                let label = s
                    .pending_update
                    .as_ref()
                    .map(|u| u.version.as_str())
                    .unwrap_or("update");
                app.set_whats_new_version(SharedString::from(label));
                let lines: Vec<SharedString> = if let Some(upd) = &s.pending_update {
                    upd.notes_lines.iter().map(SharedString::from).collect()
                } else {
                    vec![
                        SharedString::from(
                            "A new Lyra binary was installed on disk by your package manager.",
                        ),
                        SharedString::from(
                            "Click Restart Lyra to save your current playback queue and launch the updated version.",
                        ),
                    ]
                };
                sync_vec_model(&models.whats_new_notes, &lines);
            } else if s.whats_new_for_update
                && let Some(upd) = &s.pending_update
            {
                app.set_whats_new_for_update(true);
                app.set_whats_new_version(SharedString::from(&upd.version));
                let lines: Vec<SharedString> =
                    upd.notes_lines.iter().map(SharedString::from).collect();
                sync_vec_model(&models.whats_new_notes, &lines);
            } else {
                app.set_whats_new_for_update(false);
                app.set_whats_new_version(SharedString::from(
                    crate::core::updater::CURRENT_VERSION,
                ));
                let lines: Vec<SharedString> = crate::core::updater::bundled_whats_new_lines()
                    .into_iter()
                    .map(SharedString::from)
                    .collect();
                sync_vec_model(&models.whats_new_notes, &lines);
            }
        } else {
            clear_vec_model_if_nonempty(&models.whats_new_notes);
        }

        let settings_open = app.get_settings_open();
        if settings_open {
            let ch_items: Vec<AccountChannelItem> = s
                .account_profile
                .as_ref()
                .map(|p| {
                    p.channels
                        .iter()
                        .map(|c| AccountChannelItem {
                            name: SharedString::from(&c.name),
                            handle: SharedString::from(&c.handle),
                            page_id: SharedString::from(&c.page_id),
                            selected: c.selected,
                        })
                        .collect()
                })
                .unwrap_or_default();
            sync_vec_model(&models.account_channels, &ch_items);
        } else {
            clear_vec_model_if_nonempty(&models.account_channels);
        }
    }

    // Match exact physical widget pixels so Slint software renderer blits 1:1 without aliasing.
    let scale = app.window().scale_factor().max(1.0);
    let list_size = ThumbSize::list_for_scale(scale);
    let card_size = ThumbSize::card_for_scale_hq(scale, s.config.hq_thumbnails);

    // Sync ONLY the currently visible view and clear off-screen models so evicted
    // `slint::Image` RGBA buffers are immediately released from RAM.
    let view_switched = s.last_synced_view != active_view;
    let mut freed_offscreen = false;
    if view_switched {
        freed_offscreen |= img_cache.evict_card_thumbs();
    }

    if active_view == "transfer" {
        app.set_transfer_status(SharedString::from(&s.transfer_status));
        app.set_transfer_message(SharedString::from(&s.transfer_message));
        app.set_transfer_current_song(SharedString::from(&s.transfer_current_song));
        app.set_transfer_done(s.transfer_done as i32);
        app.set_transfer_total(s.transfer_total as i32);
        app.set_transfer_filter(SharedString::from(&s.transfer_filter));
        app.set_transfer_destination(SharedString::from(&s.transfer_destination));
        app.set_created_playlist_id(SharedString::from(&s.created_playlist_id));
        app.set_inspect_searching(s.inspect_searching);

        // Spotify Library checklist (paged <= 6 rows/page)
        let (sp_page_items, sp_page, sp_total) =
            paginate_flat(&s.spotify_playlists, SPOTIFY_PL_PAGE_SIZE, s.spotify_pl_page);
        s.spotify_pl_page = sp_page;
        app.set_spotify_pl_page(sp_page as i32);
        app.set_spotify_pl_total_pages(sp_total as i32);
        let sp_models: Vec<SpotifyPlaylistItem> = sp_page_items
            .iter()
            .map(|pl| {
                let cov = img_cache.lookup_or_request(pl.image_url.as_deref(), list_size, cmd_tx);
                let has_cover = cov.is_some();
                SpotifyPlaylistItem {
                    id: SharedString::from(&pl.id),
                    title: SharedString::from(&pl.name),
                    subtitle: SharedString::from(&pl.subtitle),
                    is_liked: pl.is_liked_songs,
                    selected: pl.id == s.selected_spotify_id,
                    cover: cov.unwrap_or_default(),
                    has_cover,
                }
            })
            .collect();
        sync_vec_model(&models.spotify_playlists, &sp_models);

        if let Some(session) = &s.transfer_session {
            let (matched, review, not_found, included) = session.counts();
            let duplicates = session.duplicate_count();
            let unreviewed = session.unreviewed_doubtful_indices();
            app.set_transfer_matched_count(matched as i32);
            app.set_transfer_review_count(review as i32);
            app.set_transfer_not_found_count(not_found as i32);
            app.set_transfer_duplicate_count(duplicates as i32);
            app.set_transfer_included_count(included as i32);
            app.set_transfer_unreviewed_count(unreviewed.len() as i32);

            if let Some(insp_idx) = s.inspect_row_index
                && let Some(row) = session.rows.get(insp_idx)
            {
                app.set_inspect_row_index(insp_idx as i32);
                app.set_inspect_tab(SharedString::from(&s.inspect_tab));
                app.set_inspect_source_title(SharedString::from(&row.source.title));
                app.set_inspect_source_artist(SharedString::from(row.source.artists_label()));
                app.set_inspect_source_duration(SharedString::from(
                    row.source
                        .duration_secs
                        .map(format_secs)
                        .unwrap_or_default(),
                ));
                let src_cov = img_cache.lookup_or_request(
                    row.source.cover_url.as_deref(),
                    list_size,
                    cmd_tx,
                );
                app.set_inspect_has_source_cover(src_cov.is_some());
                app.set_inspect_source_cover(src_cov.unwrap_or_default());
                app.set_inspect_reason(SharedString::from(&row.reason));
                app.set_inspect_using_current_pick(row.selected_idx == 0);

                // Left master list (paged <= 8 rows/page) filtered by `inspect_tab`
                let master_filtered: Vec<&crate::transfer::TransferRow> = session
                    .rows
                    .iter()
                    .filter(|r| {
                        if s.inspect_tab == "matched" {
                            !r.is_doubtful()
                        } else {
                            r.is_doubtful()
                        }
                    })
                    .collect();
                let pos_in_tab = master_filtered
                    .iter()
                    .position(|r| r.index == insp_idx)
                    .map(|p| p + 1)
                    .unwrap_or(insp_idx + 1);
                let tab_total = master_filtered.len().max(1);
                let source_upper = session.source_name.to_ascii_uppercase();
                app.set_inspect_counter_label(SharedString::from(format!(
                    "ON {source_upper}  -  {pos_in_tab} OF {tab_total}"
                )));

                let (master_page_rows, m_page, m_total) = paginate_flat(
                    &master_filtered,
                    INSPECT_LIST_PAGE_SIZE,
                    s.inspect_list_page,
                );
                s.inspect_list_page = m_page;
                app.set_inspect_list_page(m_page as i32);
                app.set_inspect_list_total_pages(m_total as i32);
                let master_models: Vec<TransferRowItem> = master_page_rows
                    .into_iter()
                    .map(|r| build_transfer_row_item(r, list_size, false, img_cache, cmd_tx))
                    .collect();
                sync_vec_model(&models.inspect_master_rows, &master_models);

                let cand_models: Vec<TransferCandidateItem> = row
                    .candidates
                    .iter()
                    .enumerate()
                    .map(|(ci, cand)| {
                        let cov = img_cache.lookup_or_request(
                            cand.track.thumbnail_url.as_deref(),
                            list_size,
                            cmd_tx,
                        );
                        let has_cover = cov.is_some();
                        TransferCandidateItem {
                            cand_index: ci as i32,
                            video_id: SharedString::from(&cand.track.video_id),
                            title: SharedString::from(&cand.track.title),
                            subtitle: SharedString::from(cand.track.subtitle()),
                            duration: SharedString::from(cand.track.duration_label()),
                            score_label: SharedString::from(format!("{}%", cand.score)),
                            kind_label: SharedString::from(if cand.track.is_video {
                                "VIDEO"
                            } else {
                                "SONG"
                            }),
                            is_current_pick: ci == 0,
                            selected: ci == row.selected_idx,
                            cover: cov.unwrap_or_default(),
                            has_cover,
                        }
                    })
                    .collect();
                sync_vec_model(&models.inspect_candidates, &cand_models);
                freed_offscreen |= clear_vec_model_if_nonempty(&models.transfer_rows);
            } else {
                app.set_inspect_row_index(-1);
                app.set_inspect_has_source_cover(false);
                app.set_inspect_source_cover(Image::default());
                freed_offscreen |= clear_vec_model_if_nonempty(&models.inspect_master_rows);
                freed_offscreen |= clear_vec_model_if_nonempty(&models.inspect_candidates);

                let filtered: Vec<&crate::transfer::TransferRow> = session
                    .rows
                    .iter()
                    .filter(|r| match s.transfer_filter.as_str() {
                        "review" => {
                            r.confidence == crate::transfer::matcher::MatchConfidence::Review
                                || r.matched_by_title
                        }
                        "matched" => {
                            r.confidence == crate::transfer::matcher::MatchConfidence::High
                        }
                        "not_found" => {
                            r.confidence == crate::transfer::matcher::MatchConfidence::NotFound
                        }
                        _ => true,
                    })
                    .collect();
                let (page_rows, t_page, t_total) =
                    paginate_flat(&filtered, TRANSFER_PAGE_SIZE, s.transfer_page);
                s.transfer_page = t_page;
                app.set_transfer_page(t_page as i32);
                app.set_transfer_total_pages(t_total as i32);

                let slint_rows: Vec<TransferRowItem> = page_rows
                    .into_iter()
                    .map(|r| build_transfer_row_item(r, list_size, true, img_cache, cmd_tx))
                    .collect();
                sync_vec_model(&models.transfer_rows, &slint_rows);
            }
        } else {
            app.set_inspect_row_index(-1);
            app.set_inspect_has_source_cover(false);
            app.set_inspect_source_cover(Image::default());
            app.set_transfer_matched_count(0);
            app.set_transfer_review_count(0);
            app.set_transfer_not_found_count(0);
            app.set_transfer_duplicate_count(0);
            app.set_transfer_included_count(0);
            app.set_transfer_unreviewed_count(0);
            app.set_transfer_page(1);
            app.set_transfer_total_pages(1);
            freed_offscreen |= clear_vec_model_if_nonempty(&models.transfer_rows);
            freed_offscreen |= clear_vec_model_if_nonempty(&models.inspect_master_rows);
            freed_offscreen |= clear_vec_model_if_nonempty(&models.inspect_candidates);
        }
    } else {
        freed_offscreen |= clear_vec_model_if_nonempty(&models.transfer_rows);
        freed_offscreen |= clear_vec_model_if_nonempty(&models.inspect_master_rows);
        freed_offscreen |= clear_vec_model_if_nonempty(&models.inspect_candidates);
        freed_offscreen |= clear_vec_model_if_nonempty(&models.spotify_playlists);
        freed_offscreen |= img_cache.evict_transfer_covers();
    }
    // Hard per-frame thumbnail fetch budget (<= 29 unique keys) guarantees active stage +
    // overlays + Now Playing (<= 31) NEVER exceed the 32-entry LRU cap -> zero blink loops!
    let mut thumb_budget = ThumbFetchBudget::new(MAX_STAGE_THUMB_BUDGET);

    // Floating Search Suggestions Dropdown (0 widgets & 0 retained images when closed)
    let show_sug = s.suggestions_open
        && (!s.live_suggestions.queries.is_empty() || !s.live_suggestions.items.is_empty());
    app.set_suggestions_open(show_sug);
    if show_sug {
        let q_models: Vec<SearchSuggestionQueryItem> = s
            .live_suggestions
            .queries
            .iter()
            .take(6)
            .map(|q| SearchSuggestionQueryItem {
                query: SharedString::from(&q.query),
                is_history: q.is_history,
            })
            .collect();
        let e_models: Vec<SearchSuggestionEntityItem> = s
            .live_suggestions
            .items
            .iter()
            .take(5)
            .map(|it| match it {
                crate::innertube::SearchSuggestionItem::Track(t) => {
                    let cov = if thumb_budget.allow(t.thumbnail_url.as_deref(), list_size, true) {
                        img_cache.lookup_or_request(t.thumbnail_url.as_deref(), list_size, cmd_tx)
                    } else {
                        img_cache.lookup_cached_only(t.thumbnail_url.as_deref(), list_size)
                    };
                    let has_cover = cov.is_some();
                    SearchSuggestionEntityItem {
                        id: SharedString::from(&t.video_id),
                        is_track: true,
                        title: SharedString::from(&t.title),
                        subtitle: SharedString::from(format!("Song • {}", t.subtitle())),
                        cover: cov.unwrap_or_default(),
                        has_cover,
                    }
                }
                crate::innertube::SearchSuggestionItem::Card(c) => {
                    let cov = if thumb_budget.allow(c.thumbnail_url.as_deref(), list_size, true) {
                        img_cache.lookup_or_request(c.thumbnail_url.as_deref(), list_size, cmd_tx)
                    } else {
                        img_cache.lookup_cached_only(c.thumbnail_url.as_deref(), list_size)
                    };
                    let has_cover = cov.is_some();
                    SearchSuggestionEntityItem {
                        id: SharedString::from(&c.id),
                        is_track: false,
                        title: SharedString::from(&c.title),
                        subtitle: SharedString::from(&c.subtitle),
                        cover: cov.unwrap_or_default(),
                        has_cover,
                    }
                }
            })
            .collect();
        sync_vec_model(&models.suggestion_queries, &q_models);
        sync_vec_model(&models.suggestion_entities, &e_models);
    } else {
        freed_offscreen |= clear_vec_model_if_nonempty(&models.suggestion_queries);
        freed_offscreen |= clear_vec_model_if_nonempty(&models.suggestion_entities);
    }

    // While the Search Suggestions dropdown is open, pause background thumbnail fetches
    // so suggestion covers never compete with Home/Explore inside the 32-entry LRU (0 blinking!).
    let allow_bg_fetch = !show_sug;

    // Sync Queue Drawer as a continuous scrollable sliding window (max 30 tracks: current + 29 upcoming).
    // Only the first 12 tracks request new covers per sync so the 32-entry LRU never evicts Home covers.
    let visible_queue = s.queue.visible_window();
    app.set_has_queue(!s.queue.items().is_empty());
    app.set_queue_total_count(visible_queue.len() as i32);
    app.set_queue_vibe(SharedString::from(s.queue_vibe.as_str()));
    app.set_vibe_steering(s.vibe_steering);
    if queue_drawer_open {
        s.queue_page = 1;
        app.set_queue_page(1);
        app.set_queue_total_pages(1);
        let queue_models: Vec<TrackItem> = visible_queue
            .iter()
            .enumerate()
            .map(|(idx, t)| {
                to_track_item(
                    t,
                    s.liked_ids.contains(&t.video_id),
                    s.downloaded_ids.contains(&t.video_id),
                    is_placeholder,
                    allow_bg_fetch && idx < 12,
                    false,
                    list_size,
                    &mut thumb_budget,
                    img_cache,
                    cmd_tx,
                )
            })
            .collect();
        sync_vec_model(&models.queue_items, &queue_models);
    } else {
        freed_offscreen |= clear_vec_model_if_nonempty(&models.queue_items);
    }

    if active_view == "home" {
        let placeholder_tracks: Vec<Track> = if is_placeholder {
            let mood = s.active_mood.clone();
            let cat = s.placeholder_catalog();
            filter_placeholder_by_mood(&cat.tracks, &mood)
                .into_iter()
                .cloned()
                .collect()
        } else {
            Vec::new()
        };
        let (mixes_title, tracks_ref): (&str, &[Track]) = if is_placeholder {
            ("Song mixes", &placeholder_tracks)
        } else if let Some(first_sh) = s.live_home_track_shelves.first() {
            (first_sh.title.as_str(), first_sh.tracks.as_slice())
        } else {
            ("Song mixes", &s.live_home_tracks)
        };
        app.set_home_mixes_title(SharedString::from(mixes_title));
        let mixes_fetch = allow_bg_fetch && s.home_scroll_px < 160.0;
        let raw_mixes: Vec<Track> = tracks_ref
            .iter()
            .filter(|t| !s.is_track_hidden(t))
            .cloned()
            .collect();
        let (raw_cols, _, _) = paginate_shelf_4x3(&raw_mixes, 1);
        let col_1: Vec<TrackItem> = raw_cols[0]
            .iter()
            .map(|t| {
                to_track_item(
                    t,
                    s.liked_ids.contains(&t.video_id),
                    s.downloaded_ids.contains(&t.video_id),
                    is_placeholder,
                    mixes_fetch,
                    !mixes_fetch,
                    list_size,
                    &mut thumb_budget,
                    img_cache,
                    cmd_tx,
                )
            })
            .collect();
        let col_2: Vec<TrackItem> = raw_cols[1]
            .iter()
            .map(|t| {
                to_track_item(
                    t,
                    s.liked_ids.contains(&t.video_id),
                    s.downloaded_ids.contains(&t.video_id),
                    is_placeholder,
                    mixes_fetch,
                    !mixes_fetch,
                    list_size,
                    &mut thumb_budget,
                    img_cache,
                    cmd_tx,
                )
            })
            .collect();
        let col_3: Vec<TrackItem> = raw_cols[2]
            .iter()
            .map(|t| {
                to_track_item(
                    t,
                    s.liked_ids.contains(&t.video_id),
                    s.downloaded_ids.contains(&t.video_id),
                    is_placeholder,
                    mixes_fetch,
                    !mixes_fetch,
                    list_size,
                    &mut thumb_budget,
                    img_cache,
                    cmd_tx,
                )
            })
            .collect();
        let col_4: Vec<TrackItem> = raw_cols[3]
            .iter()
            .map(|t| {
                to_track_item(
                    t,
                    s.liked_ids.contains(&t.video_id),
                    s.downloaded_ids.contains(&t.video_id),
                    is_placeholder,
                    mixes_fetch,
                    !mixes_fetch,
                    list_size,
                    &mut thumb_budget,
                    img_cache,
                    cmd_tx,
                )
            })
            .collect();
        let mixes_changed = sync_vec_model(&models.mixes_col_1, &col_1)
            | sync_vec_model(&models.mixes_col_2, &col_2)
            | sync_vec_model(&models.mixes_col_3, &col_3)
            | sync_vec_model(&models.mixes_col_4, &col_4);
        if mixes_changed && !mixes_fetch {
            freed_offscreen = true;
        }

        // Home Card Shelf 1 (Listen again — up to 14 cards with < > chevrons, fetches visible 9)
        let placeholder_cards: Vec<ShelfCard> = if is_placeholder {
            s.placeholder_catalog()
                .cards
                .iter()
                .map(|(c, _)| c.clone())
                .collect()
        } else {
            Vec::new()
        };
        let (shelf1_title, shelf1_ref): (&str, &[ShelfCard]) =
            if !is_placeholder && !s.live_home_card_shelves.is_empty() {
                (
                    s.live_home_card_shelves[0].title.as_str(),
                    s.live_home_card_shelves[0].cards.as_slice(),
                )
            } else if is_placeholder {
                ("Listen again", placeholder_cards.as_slice())
            } else {
                ("Listen again", s.live_home_cards.as_slice())
            };

        app.set_home_shelf_1_title(SharedString::from(shelf1_title));
        let listen_fetch = allow_bg_fetch && s.home_scroll_px < 500.0;
        let listen_slice_len = shelf1_ref.len().min(HOME_CARD_SHELF_LIMIT);
        let listen_scroll_x = s.home_card_shelf_scroll_px.get(&0).copied().unwrap_or(0.0);
        let listen_win = card_shelf_fetch_window(listen_slice_len, listen_scroll_x);
        let page_cards: Vec<ShelfCardItem> = shelf1_ref
            .iter()
            .take(listen_slice_len)
            .enumerate()
            .map(|(ci, c)| {
                let want = listen_fetch && listen_win.contains(&ci);
                to_card_item(
                    c,
                    is_placeholder,
                    want,
                    !listen_fetch,
                    card_size,
                    &mut thumb_budget,
                    img_cache,
                    cmd_tx,
                )
            })
            .collect();
        if sync_vec_model(&models.listen_again_cards, &page_cards) && !listen_fetch {
            freed_offscreen = true;
        }

        // Home Track Shelf 2 (Covers & remixes / 2nd Track Shelf — equal-width 4x2 static grid)
        let (t2_title, t2_ref): (&str, &[Track]) =
            if !is_placeholder && s.live_home_track_shelves.len() >= 2 {
                (
                    s.live_home_track_shelves[1].title.as_str(),
                    s.live_home_track_shelves[1].tracks.as_slice(),
                )
            } else if !is_placeholder && s.live_home_tracks.len() > 12 {
                ("More picks for you", &s.live_home_tracks[12..])
            } else {
                ("", &[])
            };
        let t2_filtered: Vec<Track> = t2_ref
            .iter()
            .filter(|t| !s.is_track_hidden(t))
            .cloned()
            .collect();
        let has_t2 = !t2_filtered.is_empty();
        if has_t2 {
            app.set_home_tracks_2_title(SharedString::from(t2_title));
            let tracks2_fetch = allow_bg_fetch && s.home_scroll_px < 820.0;
            let (t2_cols, _, _) = paginate_shelf_4x_rows(&t2_filtered, 2, 1);
            let tc1: Vec<TrackItem> = t2_cols[0]
                .iter()
                .map(|t| {
                    to_track_item(
                        t,
                        s.liked_ids.contains(&t.video_id),
                        s.downloaded_ids.contains(&t.video_id),
                        false,
                        tracks2_fetch,
                        !tracks2_fetch,
                        list_size,
                        &mut thumb_budget,
                        img_cache,
                        cmd_tx,
                    )
                })
                .collect();
            let tc2: Vec<TrackItem> = t2_cols[1]
                .iter()
                .map(|t| {
                    to_track_item(
                        t,
                        s.liked_ids.contains(&t.video_id),
                        s.downloaded_ids.contains(&t.video_id),
                        false,
                        tracks2_fetch,
                        !tracks2_fetch,
                        list_size,
                        &mut thumb_budget,
                        img_cache,
                        cmd_tx,
                    )
                })
                .collect();
            let tc3: Vec<TrackItem> = t2_cols[2]
                .iter()
                .map(|t| {
                    to_track_item(
                        t,
                        s.liked_ids.contains(&t.video_id),
                        s.downloaded_ids.contains(&t.video_id),
                        false,
                        tracks2_fetch,
                        !tracks2_fetch,
                        list_size,
                        &mut thumb_budget,
                        img_cache,
                        cmd_tx,
                    )
                })
                .collect();
            let tc4: Vec<TrackItem> = t2_cols[3]
                .iter()
                .map(|t| {
                    to_track_item(
                        t,
                        s.liked_ids.contains(&t.video_id),
                        s.downloaded_ids.contains(&t.video_id),
                        false,
                        tracks2_fetch,
                        !tracks2_fetch,
                        list_size,
                        &mut thumb_budget,
                        img_cache,
                        cmd_tx,
                    )
                })
                .collect();
            let t2_changed = sync_vec_model(&models.home_tracks_2_col_1, &tc1)
                | sync_vec_model(&models.home_tracks_2_col_2, &tc2)
                | sync_vec_model(&models.home_tracks_2_col_3, &tc3)
                | sync_vec_model(&models.home_tracks_2_col_4, &tc4);
            if t2_changed && !tracks2_fetch {
                freed_offscreen = true;
            }
        } else {
            freed_offscreen |= clear_vec_model_if_nonempty(&models.home_tracks_2_col_1);
            freed_offscreen |= clear_vec_model_if_nonempty(&models.home_tracks_2_col_2);
            freed_offscreen |= clear_vec_model_if_nonempty(&models.home_tracks_2_col_3);
            freed_offscreen |= clear_vec_model_if_nonempty(&models.home_tracks_2_col_4);
        }

        // Dynamic infinite Home Card Shelves 2..N: persistent inner `VecModel`s update in-place
        // without destroying `CardCarouselShelf` widgets or resetting `scroll-x`, and strict
        // vertical + horizontal viewport windows + `thumb_budget` guarantee zero LRU blinking.
        if !is_placeholder && s.live_home_card_shelves.len() >= 2 {
            use slint::Model;
            let extra_shelves = &s.live_home_card_shelves[1..];
            let extra_start_y = if has_t2 { 840.0 } else { 640.0 };
            let mut inner_models = models.home_extra_card_models.borrow_mut();

            while inner_models.len() > extra_shelves.len() {
                inner_models.pop();
            }
            while models.home_extra_shelves.row_count() > extra_shelves.len() {
                let last = models.home_extra_shelves.row_count() - 1;
                models.home_extra_shelves.remove(last);
            }

            for (idx, sh) in extra_shelves.iter().enumerate() {
                let shelf_y = extra_start_y + (idx as f32) * 320.0;
                let shelf_fetch = allow_bg_fetch
                    && (!has_t2 || s.home_scroll_px >= 160.0)
                    && shelf_y >= s.home_scroll_px - 160.0
                    && shelf_y <= s.home_scroll_px + 760.0;
                let card_len = sh.cards.len().min(HOME_CARD_SHELF_LIMIT);
                let scroll_x = s
                    .home_card_shelf_scroll_px
                    .get(&(idx + 1))
                    .copied()
                    .unwrap_or(0.0);
                let win = card_shelf_fetch_window(card_len, scroll_x);
                let cards: Vec<ShelfCardItem> = sh
                    .cards
                    .iter()
                    .take(card_len)
                    .enumerate()
                    .map(|(ci, c)| {
                        let want = shelf_fetch && win.contains(&ci);
                        to_card_item(
                            c,
                            false,
                            want,
                            !shelf_fetch,
                            card_size,
                            &mut thumb_budget,
                            img_cache,
                            cmd_tx,
                        )
                    })
                    .collect();

                if idx >= inner_models.len() {
                    let card_model = Rc::new(VecModel::from(cards));
                    let item = HomeCardShelfItem {
                        title: SharedString::from(&sh.title),
                        cards: ModelRc::from(card_model.clone()),
                    };
                    inner_models.push(card_model);
                    models.home_extra_shelves.push(item);
                } else {
                    if sync_vec_model(&inner_models[idx], &cards) && !shelf_fetch {
                        freed_offscreen = true;
                    }
                    let next_title = SharedString::from(&sh.title);
                    if let Some(mut existing) = models.home_extra_shelves.row_data(idx)
                        && existing.title != next_title
                    {
                        existing.title = next_title;
                        models.home_extra_shelves.set_row_data(idx, existing);
                    }
                }
            }
        } else {
            freed_offscreen |= clear_vec_model_if_nonempty(&models.home_extra_shelves);
            models.home_extra_card_models.borrow_mut().clear();
        }
        app.set_home_has_more(
            !is_placeholder
                && s.home_continuation.is_some()
                && s.live_home_card_shelves.len() < MAX_HOME_CARD_SHELVES,
        );
        app.set_home_loading_more(s.home_loading_more);
    } else {
        app.set_home_has_more(false);
        app.set_home_loading_more(false);
        freed_offscreen |= clear_vec_model_if_nonempty(&models.mixes_col_1);
        freed_offscreen |= clear_vec_model_if_nonempty(&models.mixes_col_2);
        freed_offscreen |= clear_vec_model_if_nonempty(&models.mixes_col_3);
        freed_offscreen |= clear_vec_model_if_nonempty(&models.mixes_col_4);
        freed_offscreen |= clear_vec_model_if_nonempty(&models.listen_again_cards);
        freed_offscreen |= clear_vec_model_if_nonempty(&models.home_tracks_2_col_1);
        freed_offscreen |= clear_vec_model_if_nonempty(&models.home_tracks_2_col_2);
        freed_offscreen |= clear_vec_model_if_nonempty(&models.home_tracks_2_col_3);
        freed_offscreen |= clear_vec_model_if_nonempty(&models.home_tracks_2_col_4);
        freed_offscreen |= clear_vec_model_if_nonempty(&models.home_extra_shelves);
        models.home_extra_card_models.borrow_mut().clear();
    }

    if active_view == "explore" {
        let placeholder_exp: Vec<ShelfCard> = if is_placeholder {
            s.placeholder_catalog()
                .cards
                .iter()
                .map(|(c, _)| c.clone())
                .collect()
        } else {
            Vec::new()
        };
        let (exp1_title, exp1_ref): (&str, &[ShelfCard]) = if is_placeholder {
            ("New albums & singles", &placeholder_exp)
        } else if let Some(s1) = s.live_explore_card_shelves.first() {
            (s1.title.as_str(), s1.cards.as_slice())
        } else {
            ("New albums & singles", &s.live_explore_cards)
        };
        app.set_explore_shelf_1_title(SharedString::from(exp1_title));
        let exp1_len = exp1_ref.len().min(EXPLORE_CARD_SHELF_LIMIT);
        let exp1_win = card_shelf_fetch_window(
            exp1_len,
            s.explore_card_shelf_scroll_px.get(&0).copied().unwrap_or(0.0),
        );
        let exp_models: Vec<ShelfCardItem> = exp1_ref
            .iter()
            .take(exp1_len)
            .enumerate()
            .map(|(ci, c)| {
                let want = allow_bg_fetch && exp1_win.contains(&ci);
                to_card_item(
                    c,
                    is_placeholder,
                    want,
                    false,
                    card_size,
                    &mut thumb_budget,
                    img_cache,
                    cmd_tx,
                )
            })
            .collect();
        sync_vec_model(&models.explore_cards, &exp_models);

        if !is_placeholder && !s.live_explore_tracks.is_empty() {
            app.set_explore_tracks_title(SharedString::from(&s.live_explore_tracks_title));
            let (ecols, _, _) = paginate_shelf_3x_rows(&s.live_explore_tracks, 3, 1);
            let e1: Vec<TrackItem> = ecols[0]
                .iter()
                .map(|t| {
                    to_track_item(
                        t,
                        s.liked_ids.contains(&t.video_id),
                        s.downloaded_ids.contains(&t.video_id),
                        false,
                        allow_bg_fetch,
                        false,
                        list_size,
                        &mut thumb_budget,
                        img_cache,
                        cmd_tx,
                    )
                })
                .collect();
            let e2: Vec<TrackItem> = ecols[1]
                .iter()
                .map(|t| {
                    to_track_item(
                        t,
                        s.liked_ids.contains(&t.video_id),
                        s.downloaded_ids.contains(&t.video_id),
                        false,
                        allow_bg_fetch,
                        false,
                        list_size,
                        &mut thumb_budget,
                        img_cache,
                        cmd_tx,
                    )
                })
                .collect();
            let e3: Vec<TrackItem> = ecols[2]
                .iter()
                .map(|t| {
                    to_track_item(
                        t,
                        s.liked_ids.contains(&t.video_id),
                        s.downloaded_ids.contains(&t.video_id),
                        false,
                        allow_bg_fetch,
                        false,
                        list_size,
                        &mut thumb_budget,
                        img_cache,
                        cmd_tx,
                    )
                })
                .collect();
            sync_vec_model(&models.explore_col_1, &e1);
            sync_vec_model(&models.explore_col_2, &e2);
            sync_vec_model(&models.explore_col_3, &e3);
        } else {
            freed_offscreen |= clear_vec_model_if_nonempty(&models.explore_col_1);
            freed_offscreen |= clear_vec_model_if_nonempty(&models.explore_col_2);
            freed_offscreen |= clear_vec_model_if_nonempty(&models.explore_col_3);
        }

        if !is_placeholder && s.live_explore_card_shelves.len() >= 2 {
            let s2 = &s.live_explore_card_shelves[1];
            app.set_explore_shelf_2_title(SharedString::from(&s2.title));
            let exp2_len = s2.cards.len().min(EXPLORE_CARD_SHELF_LIMIT);
            let exp2_win = card_shelf_fetch_window(
                exp2_len,
                s.explore_card_shelf_scroll_px.get(&1).copied().unwrap_or(0.0),
            );
            let exp2_models: Vec<ShelfCardItem> = s2
                .cards
                .iter()
                .take(exp2_len)
                .enumerate()
                .map(|(ci, c)| {
                    let want = allow_bg_fetch && exp2_win.contains(&ci);
                    to_card_item(
                        c,
                        false,
                        want,
                        false,
                        card_size,
                        &mut thumb_budget,
                        img_cache,
                        cmd_tx,
                    )
                })
                .collect();
            sync_vec_model(&models.explore_cards_2, &exp2_models);
        } else {
            freed_offscreen |= clear_vec_model_if_nonempty(&models.explore_cards_2);
        }
    } else {
        freed_offscreen |= clear_vec_model_if_nonempty(&models.explore_cards);
        freed_offscreen |= clear_vec_model_if_nonempty(&models.explore_col_1);
        freed_offscreen |= clear_vec_model_if_nonempty(&models.explore_col_2);
        freed_offscreen |= clear_vec_model_if_nonempty(&models.explore_col_3);
        freed_offscreen |= clear_vec_model_if_nonempty(&models.explore_cards_2);
    }

    let pl_models: Vec<PlaylistNavItem> = if s.preview_enabled {
        s.placeholder_catalog()
            .playlists
            .iter()
            .take(SIDEBAR_PLAYLIST_LIMIT)
            .map(|p| PlaylistNavItem {
                id: SharedString::from(&p.id),
                title: SharedString::from(&p.title),
                subtitle: SharedString::from(&p.subtitle),
                pinned: false,
                cover: Image::default(),
                has_cover: false,
            })
            .collect()
    } else if s.is_authenticated {
        let mut visible_pls: Vec<&ShelfCard> = s
            .live_library_playlists
            .iter()
            .filter(|p| !s.is_playlist_hidden(&p.id))
            .collect();
        visible_pls.sort_by_key(|p| !s.is_playlist_pinned(&p.id));
        visible_pls
            .into_iter()
            .take(SIDEBAR_PLAYLIST_LIMIT)
            .map(|p| {
                let cov = img_cache
                    .lookup_custom_playlist_cover(&p.id, list_size)
                    .or_else(|| {
                        img_cache.lookup_or_request_sidebar_cover(
                            p.thumbnail_url.as_deref(),
                            list_size,
                            allow_bg_fetch,
                            cmd_tx,
                        )
                    });
                let has_cover = cov.is_some();
                PlaylistNavItem {
                    id: SharedString::from(&p.id),
                    title: SharedString::from(&p.title),
                    subtitle: SharedString::from(&p.subtitle),
                    pinned: s.is_playlist_pinned(&p.id),
                    cover: cov.unwrap_or_default(),
                    has_cover,
                }
            })
            .collect()
    } else {
        Vec::new()
    };
    sync_vec_model(&models.sidebar_playlists, &pl_models);

    if active_view == "library" {
        let lib_tracks_src: Vec<Track> = if s.preview_enabled {
            s.placeholder_catalog()
                .tracks
                .iter()
                .take(12)
                .map(|(t, _)| t.clone())
                .collect()
        } else {
            s.live_liked_tracks.clone()
        };
        let lib_cards_src: Vec<ShelfCard> = if s.preview_enabled {
            s.placeholder_catalog()
                .cards
                .iter()
                .map(|(c, _)| c.clone())
                .collect()
        } else {
            s.live_library_playlists.clone()
        };
        let (raw_cols, page, total_pages) = paginate_shelf_3x4(&lib_tracks_src, s.library_page);
        s.library_page = page;
        app.set_library_page(page as i32);
        app.set_library_total_pages(total_pages as i32);
        let l1: Vec<TrackItem> = raw_cols[0]
            .iter()
            .map(|t| {
                to_track_item(
                    t,
                    s.liked_ids.contains(&t.video_id),
                    s.downloaded_ids.contains(&t.video_id),
                    is_placeholder,
                    allow_bg_fetch,
                    false,
                    list_size,
                    &mut thumb_budget,
                    img_cache,
                    cmd_tx,
                )
            })
            .collect();
        let l2: Vec<TrackItem> = raw_cols[1]
            .iter()
            .map(|t| {
                to_track_item(
                    t,
                    s.liked_ids.contains(&t.video_id),
                    s.downloaded_ids.contains(&t.video_id),
                    is_placeholder,
                    allow_bg_fetch,
                    false,
                    list_size,
                    &mut thumb_budget,
                    img_cache,
                    cmd_tx,
                )
            })
            .collect();
        let l3: Vec<TrackItem> = raw_cols[2]
            .iter()
            .map(|t| {
                to_track_item(
                    t,
                    s.liked_ids.contains(&t.video_id),
                    s.downloaded_ids.contains(&t.video_id),
                    is_placeholder,
                    allow_bg_fetch,
                    false,
                    list_size,
                    &mut thumb_budget,
                    img_cache,
                    cmd_tx,
                )
            })
            .collect();
        sync_vec_model(&models.library_col_1, &l1);
        sync_vec_model(&models.library_col_2, &l2);
        sync_vec_model(&models.library_col_3, &l3);

        let (raw_pls, pl_page, pl_total) =
            paginate_flat(&lib_cards_src, LISTEN_PAGE_SIZE, s.library_pl_page);
        s.library_pl_page = pl_page;
        app.set_library_pl_page(pl_page as i32);
        app.set_library_pl_total_pages(pl_total as i32);
        let pl_cards: Vec<ShelfCardItem> = raw_pls
            .iter()
            .map(|c| {
                if !is_placeholder
                    && let Some(custom) = img_cache.lookup_custom_playlist_cover(&c.id, card_size)
                {
                    ShelfCardItem {
                        id: SharedString::from(&c.id),
                        title: SharedString::from(&c.title),
                        subtitle: SharedString::from(&c.subtitle),
                        is_placeholder: false,
                        cover: custom,
                        has_cover: true,
                    }
                } else {
                    to_card_item(
                        c,
                        is_placeholder,
                        allow_bg_fetch,
                        false,
                        card_size,
                        &mut thumb_budget,
                        img_cache,
                        cmd_tx,
                    )
                }
            })
            .collect();
        sync_vec_model(&models.library_playlists, &pl_cards);

        let (hist_cols, h_page, h_total) =
            paginate_shelf_3x4(&s.live_history_tracks, s.history_page);
        s.history_page = h_page;
        app.set_history_page(h_page as i32);
        app.set_history_total_pages(h_total as i32);
        let h1: Vec<TrackItem> = hist_cols[0]
            .iter()
            .map(|t| {
                to_track_item(
                    t,
                    s.liked_ids.contains(&t.video_id),
                    s.downloaded_ids.contains(&t.video_id),
                    false,
                    allow_bg_fetch,
                    false,
                    list_size,
                    &mut thumb_budget,
                    img_cache,
                    cmd_tx,
                )
            })
            .collect();
        let h2: Vec<TrackItem> = hist_cols[1]
            .iter()
            .map(|t| {
                to_track_item(
                    t,
                    s.liked_ids.contains(&t.video_id),
                    s.downloaded_ids.contains(&t.video_id),
                    false,
                    allow_bg_fetch,
                    false,
                    list_size,
                    &mut thumb_budget,
                    img_cache,
                    cmd_tx,
                )
            })
            .collect();
        let h3: Vec<TrackItem> = hist_cols[2]
            .iter()
            .map(|t| {
                to_track_item(
                    t,
                    s.liked_ids.contains(&t.video_id),
                    s.downloaded_ids.contains(&t.video_id),
                    false,
                    allow_bg_fetch,
                    false,
                    list_size,
                    &mut thumb_budget,
                    img_cache,
                    cmd_tx,
                )
            })
            .collect();
        sync_vec_model(&models.history_col_1, &h1);
        sync_vec_model(&models.history_col_2, &h2);
        sync_vec_model(&models.history_col_3, &h3);
    } else {
        freed_offscreen |= clear_vec_model_if_nonempty(&models.library_col_1);
        freed_offscreen |= clear_vec_model_if_nonempty(&models.library_col_2);
        freed_offscreen |= clear_vec_model_if_nonempty(&models.library_col_3);
        freed_offscreen |= clear_vec_model_if_nonempty(&models.library_playlists);
        freed_offscreen |= clear_vec_model_if_nonempty(&models.history_col_1);
        freed_offscreen |= clear_vec_model_if_nonempty(&models.history_col_2);
        freed_offscreen |= clear_vec_model_if_nonempty(&models.history_col_3);
    }

    if active_view == "downloads" {
        let (page_entries, d_page, d_total) =
            paginate_flat(&s.downloads, DOWNLOADS_PAGE_SIZE, s.downloads_page);
        s.downloads_page = d_page;
        app.set_downloads_page(d_page as i32);
        app.set_downloads_total_pages(d_total as i32);
        let dl_models: Vec<TrackItem> = page_entries
            .iter()
            .map(|entry| {
                let mut t = entry.to_track();
                let size_tag = entry.size_label();
                let mut item = to_track_item(
                    &t,
                    s.liked_ids.contains(&t.video_id),
                    true,
                    false,
                    allow_bg_fetch,
                    false,
                    list_size,
                    &mut thumb_budget,
                    img_cache,
                    cmd_tx,
                );
                t.album = Some(size_tag.clone());
                item.subtitle = SharedString::from(format!("{} - {}", item.subtitle, size_tag));
                item
            })
            .collect();
        sync_vec_model(&models.download_items, &dl_models);
    } else {
        freed_offscreen |= clear_vec_model_if_nonempty(&models.download_items);
    }

    if active_view == "search" {
        let placeholder_search: Vec<Track> = if is_placeholder {
            let query = s.submitted_query.clone();
            let cat = s.placeholder_catalog();
            filter_placeholder_by_query(&cat.tracks, &query)
                .into_iter()
                .cloned()
                .collect()
        } else {
            Vec::new()
        };
        let search_tracks_ref: &[Track] = if is_placeholder {
            &placeholder_search
        } else {
            &s.live_search_tracks
        };
        let search_cards_ref: &[ShelfCard] = if is_placeholder {
            &[]
        } else {
            &s.live_search_cards
        };
        let hero_thumb_size = ThumbSize::List(96);
        let hero_is_card = !search_cards_ref.is_empty()
            && (search_tracks_ref.is_empty()
                || s.live_search_top_is_card
                || matches!(
                    s.search_filter.as_str(),
                    "Albums" | "Artists" | "Playlists"
                ));

        let mut track_offset = 0usize;
        let mut card_offset = 0usize;

        if hero_is_card && let Some(card) = search_cards_ref.first() {
            let cov = if is_placeholder {
                None
            } else if thumb_budget.allow(
                card.thumbnail_url.as_deref(),
                hero_thumb_size,
                allow_bg_fetch,
            ) {
                img_cache.lookup_or_request(card.thumbnail_url.as_deref(), hero_thumb_size, cmd_tx)
            } else {
                img_cache.lookup_cached_only(card.thumbnail_url.as_deref(), hero_thumb_size)
            };
            app.set_search_has_top_result(true);
            app.set_search_top_result_is_card(true);
            app.set_search_top_result_id(SharedString::from(&card.id));
            app.set_search_top_result_title(SharedString::from(&card.title));
            app.set_search_top_result_subtitle(SharedString::from(&card.subtitle));
            app.set_search_top_result_has_cover(cov.is_some());
            app.set_search_top_result_cover(cov.unwrap_or_default());
            card_offset = 1;
        } else if let Some(track) = search_tracks_ref.first() {
            let cov = if is_placeholder {
                None
            } else if thumb_budget.allow(
                track.thumbnail_url.as_deref(),
                hero_thumb_size,
                allow_bg_fetch,
            ) {
                img_cache.lookup_or_request(
                    track.thumbnail_url.as_deref(),
                    hero_thumb_size,
                    cmd_tx,
                )
            } else {
                img_cache.lookup_cached_only(track.thumbnail_url.as_deref(), hero_thumb_size)
            };
            app.set_search_has_top_result(true);
            app.set_search_top_result_is_card(false);
            app.set_search_top_result_id(SharedString::from(&track.video_id));
            app.set_search_top_result_title(SharedString::from(&track.title));
            app.set_search_top_result_subtitle(SharedString::from(track.subtitle()));
            app.set_search_top_result_has_cover(cov.is_some());
            app.set_search_top_result_cover(cov.unwrap_or_default());
            track_offset = 1;
        } else {
            app.set_search_has_top_result(false);
            app.set_search_top_result_has_cover(false);
            app.set_search_top_result_cover(Image::default());
        }

        let top_songs: Vec<TrackItem> = search_tracks_ref
            .iter()
            .skip(track_offset)
            .take(5)
            .map(|t| {
                to_track_item(
                    t,
                    s.liked_ids.contains(&t.video_id),
                    s.downloaded_ids.contains(&t.video_id),
                    is_placeholder,
                    allow_bg_fetch,
                    false,
                    list_size,
                    &mut thumb_budget,
                    img_cache,
                    cmd_tx,
                )
            })
            .collect();
        let mut more_1: Vec<TrackItem> = Vec::new();
        let mut more_2: Vec<TrackItem> = Vec::new();
        for (i, t) in search_tracks_ref
            .iter()
            .skip(track_offset + 5)
            .take(16)
            .enumerate()
        {
            let item = to_track_item(
                t,
                s.liked_ids.contains(&t.video_id),
                s.downloaded_ids.contains(&t.video_id),
                is_placeholder,
                allow_bg_fetch,
                false,
                list_size,
                &mut thumb_budget,
                img_cache,
                cmd_tx,
            );
            if i % 2 == 0 {
                more_1.push(item);
            } else {
                more_2.push(item);
            }
        }
        let sr_card_slice = &search_cards_ref[card_offset.min(search_cards_ref.len())..];
        let sr_card_len = sr_card_slice.len().min(SEARCH_CARD_SHELF_LIMIT);
        let sr_win = card_shelf_fetch_window(sr_card_len, s.search_card_shelf_scroll_px);
        let sr_cards: Vec<ShelfCardItem> = sr_card_slice
            .iter()
            .take(sr_card_len)
            .enumerate()
            .map(|(ci, c)| {
                let want = allow_bg_fetch && sr_win.contains(&ci);
                to_card_item(
                    c,
                    is_placeholder,
                    want,
                    false,
                    card_size,
                    &mut thumb_budget,
                    img_cache,
                    cmd_tx,
                )
            })
            .collect();
        sync_vec_model(&models.search_top_songs, &top_songs);
        sync_vec_model(&models.search_more_col_1, &more_1);
        sync_vec_model(&models.search_more_col_2, &more_2);
        sync_vec_model(&models.search_cards, &sr_cards);
    } else {
        app.set_search_has_top_result(false);
        app.set_search_top_result_has_cover(false);
        app.set_search_top_result_cover(Image::default());
        freed_offscreen |= clear_vec_model_if_nonempty(&models.search_top_songs);
        freed_offscreen |= clear_vec_model_if_nonempty(&models.search_more_col_1);
        freed_offscreen |= clear_vec_model_if_nonempty(&models.search_more_col_2);
        freed_offscreen |= clear_vec_model_if_nonempty(&models.search_cards);
    }

    if active_view == "collection" {
        app.set_collection_state(SharedString::from(&s.collection_state));
        app.set_collection_error(SharedString::from(&s.collection_error));
        if let Some(col) = &s.live_collection {
            let col_bare = ShellState::strip_vl(&col.browse_id);
            let can_edit = col.is_editable
                || s.live_library_playlists
                    .iter()
                    .any(|p| ShellState::strip_vl(&p.id) == col_bare);
            let cov = img_cache
                .lookup_custom_playlist_cover(&col.browse_id, card_size)
                .or_else(|| {
                    if thumb_budget.allow(
                        col.thumbnail_url.as_deref(),
                        card_size,
                        allow_bg_fetch,
                    ) {
                        img_cache.lookup_or_request(
                            col.thumbnail_url.as_deref(),
                            card_size,
                            cmd_tx,
                        )
                    } else {
                        img_cache.lookup_cached_only(col.thumbnail_url.as_deref(), card_size)
                    }
                });
            app.set_collection_id(SharedString::from(&col.browse_id));
            app.set_collection_kind(SharedString::from(&col.kind_label));
            app.set_collection_title(SharedString::from(&col.title));
            app.set_collection_subtitle(SharedString::from(&col.subtitle));
            app.set_collection_second_subtitle(SharedString::from(&col.second_subtitle));
            app.set_collection_description(SharedString::from(&col.description));
            app.set_collection_has_cover(cov.is_some());
            app.set_collection_cover(cov.unwrap_or_default());
            app.set_collection_can_edit_cover(can_edit);
            app.set_collection_can_delete(
                can_edit && ShellState::is_deletable_playlist(&col.browse_id),
            );

            let needle = s.collection_filter.trim().to_ascii_lowercase();
            let filtered: Vec<&Track> = col
                .tracks
                .iter()
                .filter(|t| {
                    needle.is_empty()
                        || t.title.to_ascii_lowercase().contains(&needle)
                        || t.subtitle().to_ascii_lowercase().contains(&needle)
                })
                .collect();
            let (page_tracks, c_page, c_total) =
                paginate_flat(&filtered, COLLECTION_PAGE_SIZE, s.collection_page);
            s.collection_page = c_page;
            app.set_collection_page(c_page as i32);
            app.set_collection_total_pages(c_total as i32);
            let col_models: Vec<TrackItem> = page_tracks
                .into_iter()
                .map(|t| {
                    to_track_item(
                        t,
                        s.liked_ids.contains(&t.video_id),
                        s.downloaded_ids.contains(&t.video_id),
                        false,
                        allow_bg_fetch,
                        false,
                        list_size,
                        &mut thumb_budget,
                        img_cache,
                        cmd_tx,
                    )
                })
                .collect();
            sync_vec_model(&models.collection_tracks, &col_models);

            let show_suggestions =
                can_edit && ShellState::is_deletable_playlist(&col.browse_id) && needle.is_empty();
            app.set_collection_suggestions_loading(
                show_suggestions && s.collection_suggestions_loading,
            );
            if show_suggestions {
                let sug_models: Vec<TrackItem> = s
                    .live_collection_suggestions
                    .iter()
                    .take(crate::ui::state::COLLECTION_SUGGESTIONS_LIMIT)
                    .map(|t| {
                        to_track_item(
                            t,
                            s.liked_ids.contains(&t.video_id),
                            s.downloaded_ids.contains(&t.video_id),
                            false,
                            allow_bg_fetch,
                            false,
                            list_size,
                            &mut thumb_budget,
                            img_cache,
                            cmd_tx,
                        )
                    })
                    .collect();
                sync_vec_model(&models.collection_suggestions, &sug_models);
            } else {
                freed_offscreen |= clear_vec_model_if_nonempty(&models.collection_suggestions);
            }
        } else {
            app.set_collection_has_cover(false);
            app.set_collection_cover(Image::default());
            app.set_collection_can_edit_cover(false);
            app.set_collection_can_delete(false);
            app.set_collection_suggestions_loading(false);
            freed_offscreen |= clear_vec_model_if_nonempty(&models.collection_tracks);
            freed_offscreen |= clear_vec_model_if_nonempty(&models.collection_suggestions);
        }
    } else {
        app.set_collection_has_cover(false);
        app.set_collection_cover(Image::default());
        app.set_collection_can_delete(false);
        app.set_collection_suggestions_loading(false);
        freed_offscreen |= clear_vec_model_if_nonempty(&models.collection_tracks);
        freed_offscreen |= clear_vec_model_if_nonempty(&models.collection_suggestions);
    }

    if active_view == "artist" {
        app.set_artist_state(SharedString::from(&s.artist_state));
        app.set_artist_error(SharedString::from(&s.artist_error));
        if let Some(art) = &s.live_artist {
            app.set_artist_id(SharedString::from(&art.browse_id));
            app.set_artist_name(SharedString::from(&art.name));
            let stats = match (
                art.monthly_listeners.is_empty(),
                art.subscriber_count.is_empty(),
            ) {
                (false, false) => format!("{}  •  {}", art.monthly_listeners, art.subscriber_count),
                (false, true) => art.monthly_listeners.clone(),
                (true, false) => art.subscriber_count.clone(),
                (true, true) => String::new(),
            };
            app.set_artist_stats(SharedString::from(stats));
            app.set_artist_description(SharedString::from(&art.description));
            app.set_artist_subscribed(art.subscribed);
            app.set_artist_top_songs_expanded(s.artist_top_songs_expanded);
            app.set_artist_can_expand_songs(art.top_songs.len() > 5);
            app.set_artist_has_more_songs(art.top_songs_browse_id.is_some());

            let avatar = if thumb_budget.allow(art.avatar_url.as_deref(), card_size, allow_bg_fetch) {
                img_cache.lookup_or_request(art.avatar_url.as_deref(), card_size, cmd_tx)
            } else {
                img_cache.lookup_cached_only(art.avatar_url.as_deref(), card_size)
            };
            app.set_artist_has_avatar(avatar.is_some());
            app.set_artist_avatar(avatar.unwrap_or_default());

            if let Some(latest) = &art.latest_release {
                app.set_artist_has_latest(true);
                app.set_artist_latest_release(to_card_item(
                    latest,
                    false,
                    allow_bg_fetch,
                    false,
                    card_size,
                    &mut thumb_budget,
                    img_cache,
                    cmd_tx,
                ));
            } else {
                app.set_artist_has_latest(false);
                app.set_artist_latest_release(ShelfCardItem::default());
            }

            let song_limit = if s.artist_top_songs_expanded { 12 } else { 5 };
            let top_models: Vec<TrackItem> = art
                .top_songs
                .iter()
                .take(song_limit)
                .map(|t| {
                    to_track_item(
                        t,
                        s.liked_ids.contains(&t.video_id),
                        s.downloaded_ids.contains(&t.video_id),
                        false,
                        allow_bg_fetch,
                        false,
                        list_size,
                        &mut thumb_budget,
                        img_cache,
                        cmd_tx,
                    )
                })
                .collect();
            sync_vec_model(&models.artist_top_songs, &top_models);

            let albums_win = card_shelf_fetch_window(
                art.albums.len(),
                s.artist_shelf_scroll_px.get(&0).copied().unwrap_or(0.0),
            );
            let album_models: Vec<ShelfCardItem> = art
                .albums
                .iter()
                .enumerate()
                .map(|(idx, c)| {
                    let in_win = albums_win.contains(&idx);
                    to_card_item(
                        c,
                        false,
                        allow_bg_fetch && in_win,
                        !in_win,
                        card_size,
                        &mut thumb_budget,
                        img_cache,
                        cmd_tx,
                    )
                })
                .collect();
            sync_vec_model(&models.artist_albums, &album_models);

            let singles_win = card_shelf_fetch_window(
                art.singles.len(),
                s.artist_shelf_scroll_px.get(&1).copied().unwrap_or(0.0),
            );
            let single_models: Vec<ShelfCardItem> = art
                .singles
                .iter()
                .enumerate()
                .map(|(idx, c)| {
                    let in_win = singles_win.contains(&idx);
                    to_card_item(
                        c,
                        false,
                        allow_bg_fetch && in_win,
                        !in_win,
                        card_size,
                        &mut thumb_budget,
                        img_cache,
                        cmd_tx,
                    )
                })
                .collect();
            sync_vec_model(&models.artist_singles, &single_models);

            let video_models: Vec<TrackItem> = art
                .videos
                .iter()
                .take(5)
                .map(|t| {
                    to_track_item(
                        t,
                        s.liked_ids.contains(&t.video_id),
                        s.downloaded_ids.contains(&t.video_id),
                        false,
                        allow_bg_fetch,
                        false,
                        list_size,
                        &mut thumb_budget,
                        img_cache,
                        cmd_tx,
                    )
                })
                .collect();
            sync_vec_model(&models.artist_videos, &video_models);

            let feat_win = card_shelf_fetch_window(
                art.featured_on.len(),
                s.artist_shelf_scroll_px.get(&2).copied().unwrap_or(0.0),
            );
            let feat_models: Vec<ShelfCardItem> = art
                .featured_on
                .iter()
                .enumerate()
                .map(|(idx, c)| {
                    let in_win = feat_win.contains(&idx);
                    to_card_item(
                        c,
                        false,
                        allow_bg_fetch && in_win,
                        !in_win,
                        card_size,
                        &mut thumb_budget,
                        img_cache,
                        cmd_tx,
                    )
                })
                .collect();
            sync_vec_model(&models.artist_featured_on, &feat_models);

            let rel_win = card_shelf_fetch_window(
                art.related_artists.len(),
                s.artist_shelf_scroll_px.get(&3).copied().unwrap_or(0.0),
            );
            let rel_models: Vec<ShelfCardItem> = art
                .related_artists
                .iter()
                .enumerate()
                .map(|(idx, c)| {
                    let in_win = rel_win.contains(&idx);
                    to_card_item(
                        c,
                        false,
                        allow_bg_fetch && in_win,
                        !in_win,
                        card_size,
                        &mut thumb_budget,
                        img_cache,
                        cmd_tx,
                    )
                })
                .collect();
            sync_vec_model(&models.artist_related, &rel_models);
        } else {
            app.set_artist_id(SharedString::from(&s.artist_browse_id));
            app.set_artist_name(SharedString::from(""));
            app.set_artist_stats(SharedString::from(""));
            app.set_artist_description(SharedString::from(""));
            app.set_artist_has_avatar(false);
            app.set_artist_avatar(Image::default());
            app.set_artist_has_latest(false);
            app.set_artist_latest_release(ShelfCardItem::default());
            app.set_artist_can_expand_songs(false);
            app.set_artist_has_more_songs(false);
            clear_vec_model_if_nonempty(&models.artist_top_songs);
            clear_vec_model_if_nonempty(&models.artist_albums);
            clear_vec_model_if_nonempty(&models.artist_singles);
            clear_vec_model_if_nonempty(&models.artist_videos);
            clear_vec_model_if_nonempty(&models.artist_featured_on);
            clear_vec_model_if_nonempty(&models.artist_related);
        }
    } else {
        app.set_artist_has_avatar(false);
        app.set_artist_avatar(Image::default());
        app.set_artist_has_latest(false);
        app.set_artist_latest_release(ShelfCardItem::default());
        freed_offscreen |= clear_vec_model_if_nonempty(&models.artist_top_songs);
        freed_offscreen |= clear_vec_model_if_nonempty(&models.artist_albums);
        freed_offscreen |= clear_vec_model_if_nonempty(&models.artist_singles);
        freed_offscreen |= clear_vec_model_if_nonempty(&models.artist_videos);
        freed_offscreen |= clear_vec_model_if_nonempty(&models.artist_featured_on);
        freed_offscreen |= clear_vec_model_if_nonempty(&models.artist_related);
    }

    // Floating Cursor-Anchored Track Context Menu (0 widget RAM & 0 extra LRU slots when closed)
    if let Some(ref mt) = s.track_menu_track {
        let can_remove = active_view == "collection"
            && s.live_collection.as_ref().is_some_and(|col| {
                col.is_editable && col.set_video_ids.contains_key(&mt.video_id)
            });
        app.set_track_menu_open(true);
        app.set_track_menu_id(SharedString::from(&mt.video_id));
        app.set_track_menu_title(SharedString::from(&mt.title));
        app.set_track_menu_subtitle(SharedString::from(mt.subtitle()));
        app.set_track_menu_liked(s.liked_ids.contains(&mt.video_id));
        app.set_track_menu_disliked(s.disliked_ids.contains(&mt.video_id));
        app.set_track_menu_artist(SharedString::from(
            mt.artists.first().map(String::as_str).unwrap_or(""),
        ));
        app.set_track_menu_downloaded(s.downloaded_ids.contains(&mt.video_id));
        app.set_track_menu_can_remove_from_playlist(can_remove);
        let menu_pls: Vec<PlaylistNavItem> = if s.is_authenticated {
            s.live_library_playlists
                .iter()
                .filter(|p| {
                    let id = p.id.as_str();
                    id != "LM" && id != "VLLM" && !p.title.eq_ignore_ascii_case("Liked Music")
                })
                .take(8)
                .map(|p| {
                    let cov = img_cache
                        .lookup_custom_playlist_cover(&p.id, list_size)
                        .or_else(|| {
                            img_cache.lookup_or_request_sidebar_cover(
                                p.thumbnail_url.as_deref(),
                                list_size,
                                false,
                                cmd_tx,
                            )
                        });
                    let has_cover = cov.is_some();
                    PlaylistNavItem {
                        id: SharedString::from(&p.id),
                        title: SharedString::from(&p.title),
                        subtitle: SharedString::from(&p.subtitle),
                        pinned: s.is_playlist_pinned(&p.id),
                        cover: cov.unwrap_or_default(),
                        has_cover,
                    }
                })
                .collect()
        } else {
            Vec::new()
        };
        sync_vec_model(&models.menu_playlists, &menu_pls);
    } else {
        app.set_track_menu_open(false);
        app.set_track_menu_disliked(false);
        app.set_track_menu_artist(SharedString::from(""));
        app.set_track_menu_can_remove_from_playlist(false);
        freed_offscreen |= clear_vec_model_if_nonempty(&models.menu_playlists);
    }

    // Floating Cursor-Anchored Playlist Context Menu
    if let Some(ref pid) = s.playlist_menu_id {
        let title = s
            .live_library_playlists
            .iter()
            .find(|p| p.id == *pid)
            .map(|p| p.title.as_str())
            .unwrap_or("Playlist");
        app.set_playlist_menu_open(true);
        app.set_playlist_menu_id(SharedString::from(pid));
        app.set_playlist_menu_title(SharedString::from(title));
        app.set_playlist_menu_pinned(s.is_playlist_pinned(pid));
        app.set_playlist_menu_hidden(s.is_playlist_hidden(pid));
        app.set_playlist_menu_can_delete(
            s.is_authenticated && ShellState::is_deletable_playlist(pid),
        );
    } else {
        app.set_playlist_menu_open(false);
        app.set_playlist_menu_can_delete(false);
    }

    let now_track_opt = s.now_track.clone();
    if let Some(track) = &now_track_opt {
        let total_secs = s.live_duration_secs.or(track.duration_secs).unwrap_or(0);
        let elapsed_secs = if s.preview_enabled {
            ((s.progress_ratio.clamp(0.0, 1.0)) * total_secs as f32).round() as u32
        } else {
            s.elapsed_secs
        };
        let now_cover = if is_placeholder {
            None
        } else {
            img_cache.lookup_or_request(track.thumbnail_url.as_deref(), list_size, cmd_tx)
        };
        let large_cover_size = ThumbSize::lyrics_cover_hq(s.config.hq_thumbnails);
        let large_cover_url = if is_placeholder {
            None
        } else {
            let req_px = if s.config.hq_thumbnails { 320 } else { 128 };
            track
                .thumbnail_url
                .as_deref()
                .map(|u| crate::innertube::parse::upgrade_google_thumb_url(u, req_px))
        };
        let now_cover_large = if is_placeholder || active_view != "lyrics" {
            freed_offscreen |= img_cache.evict_large_covers();
            None
        } else {
            img_cache.lookup_or_request(large_cover_url.as_deref(), large_cover_size, cmd_tx)
        };
        let lyrics_backdrop = if is_placeholder || active_view != "lyrics" {
            None
        } else {
            img_cache.lookup_backdrop(large_cover_url.as_deref(), large_cover_size)
        };
        let ambient_rgb = img_cache
            .lookup_ambient_rgb(large_cover_url.as_deref(), large_cover_size)
            .or_else(|| img_cache.lookup_ambient_rgb(track.thumbnail_url.as_deref(), list_size));
        let ambient_color = match ambient_rgb {
            Some([r, g, b]) => {
                let alpha = if s.config.dark_mode { 112 } else { 64 };
                Color::from_argb_u8(alpha, r, g, b)
            }
            None => Color::from_argb_u8(0, 0, 0, 0),
        };
        if let Some(rgb) = ambient_rgb {
            let pal = derive_dynamic_palette(rgb, s.config.dark_mode, s.config.glass_mode);
            app.set_has_dynamic_cover(true);
            app.set_dynamic_accent(Color::from_rgb_u8(
                pal.accent[0],
                pal.accent[1],
                pal.accent[2],
            ));
            app.set_dynamic_accent_warm(Color::from_rgb_u8(
                pal.accent_warm[0],
                pal.accent_warm[1],
                pal.accent_warm[2],
            ));
            app.set_dynamic_window_bg(Color::from_argb_u8(
                pal.window_bg[3],
                pal.window_bg[0],
                pal.window_bg[1],
                pal.window_bg[2],
            ));
            app.set_dynamic_active(Color::from_argb_u8(
                pal.active_surface[3],
                pal.active_surface[0],
                pal.active_surface[1],
                pal.active_surface[2],
            ));
        }
        // Note: When `ambient_rgb` is None because the new track's cover is still downloading,
        // intentionally keep the previous cover's dynamic palette so `AppWindow.background`
        // cross-fades smoothly to the new cover color without flashing back to default.
        app.set_lyrics_ambient_color(ambient_color);
        app.set_lyrics_has_backdrop(lyrics_backdrop.is_some());
        app.set_lyrics_backdrop(lyrics_backdrop.unwrap_or_default());
        app.set_now_id(SharedString::from(&track.video_id));
        app.set_now_title(SharedString::from(&track.title));
        app.set_now_subtitle(SharedString::from(track.subtitle()));
        let artist_joined = track.artists.join(", ");
        app.set_now_artist(SharedString::from(if artist_joined.is_empty() {
            "YouTube Music"
        } else {
            artist_joined.as_str()
        }));
        app.set_now_album(SharedString::from(
            track
                .album
                .as_deref()
                .filter(|a| !a.trim().is_empty())
                .unwrap_or("Single"),
        ));
        app.set_now_has_cover(now_cover.is_some());
        app.set_now_cover(now_cover.unwrap_or_default());
        app.set_now_has_cover_large(now_cover_large.is_some());
        app.set_now_cover_large(now_cover_large.unwrap_or_default());
        app.set_now_liked(s.liked_ids.contains(&track.video_id));
        app.set_now_downloaded(s.downloaded_ids.contains(&track.video_id));
        s.last_ui_elapsed_secs = Some(elapsed_secs);
        s.last_ui_duration_secs = Some(total_secs);
        app.set_elapsed_label(SharedString::from(format_secs(elapsed_secs)));
        app.set_duration_label(SharedString::from(if total_secs > 0 {
            format_secs(total_secs)
        } else {
            track.duration_label()
        }));

        let lyrics_visible = active_view == "lyrics" || app.get_right_drawer() == "lyrics";
        if lyrics_visible {
            if !s.window_hidden && !s.preview_enabled {
                if s.lyrics_loaded_video_id != track.video_id {
                    s.lyrics_loaded_video_id = track.video_id.clone();
                    s.lyrics_state = LyricsState::Loading;
                    let _ = cmd_tx.send(AppCommand::LoadLyrics {
                        track: track.clone(),
                    });
                } else if s.config.lyrics_romanize
                    && matches!(
                        s.lyrics_state,
                        LyricsState::Synced { .. } | LyricsState::Plain { .. }
                    )
                {
                    maybe_request_lyrics_romanization(s, cmd_tx);
                }
            }
            let elapsed_ms = if s.preview_enabled {
                u64::from(elapsed_secs) * 1000
            } else {
                s.elapsed_ms
            };
            let has_non_latin = crate::lyrics::romanize::lyrics_have_non_latin(&s.lyrics_state);
            app.set_lyrics_romanize(s.config.lyrics_romanize);
            app.set_lyrics_romanize_loading(s.romanize_loading);
            app.set_lyrics_has_non_latin(has_non_latin);
            let rom_slice = if s.config.lyrics_romanize && s.romanized_video_id == track.video_id {
                Some(s.romanized_lines.as_slice())
            } else {
                None
            };
            let (lyrics_status, lyrics_source, active_lyric_idx, lyric_models) =
                match &s.lyrics_state {
                    LyricsState::Idle => ("idle", "", -1, Vec::new()),
                    LyricsState::Loading => ("loading", "", -1, Vec::new()),
                    LyricsState::NotFound => ("not-found", "", -1, Vec::new()),
                    LyricsState::Synced { lines, source } => {
                        let lead_ms = elapsed_ms.saturating_add(LYRIC_TIMING_LEAD_MS);
                        let active_idx = active_line_index(lines, lead_ms);
                        let line_prog = active_idx
                            .map(|i| active_line_progress(lines, i, lead_ms))
                            .unwrap_or(0.0);
                        s.last_active_lyric_idx = active_idx;
                        s.last_active_lyric_progress = line_prog;
                        let (visible_idx, items) = build_synced_lyric_items(
                            lines,
                            rom_slice,
                            active_idx,
                            line_prog,
                            s.config.lyrics_show_instrumental,
                        );
                        ("synced", *source, visible_idx, items)
                    }
                    LyricsState::Plain { lines, source } => {
                        let items = lines
                            .iter()
                            .enumerate()
                            .map(|(i, text)| {
                                let rom_text = rom_slice
                                    .and_then(|r| r.get(i))
                                    .map(String::as_str)
                                    .unwrap_or("");
                                LyricLineItem {
                                    id: i as i32,
                                    time_label: SharedString::from(""),
                                    text: SharedString::from(text),
                                    romanized: SharedString::from(rom_text),
                                    active: false,
                                    is_past: false,
                                    distance: 0,
                                    is_instrumental: false,
                                    seekable: false,
                                    line_progress: 0.0,
                                }
                            })
                            .collect();
                        ("plain", *source, -1, items)
                    }
                };
            app.set_lyrics_status(SharedString::from(lyrics_status));
            app.set_lyrics_source(SharedString::from(lyrics_source));
            app.set_active_lyric_index(active_lyric_idx);
            sync_vec_model(&models.lyric_lines, &lyric_models);
        } else {
            let mut cancel_lyrics = false;
            if s.lyrics_state == LyricsState::Loading {
                s.lyrics_state = LyricsState::Idle;
                s.lyrics_loaded_video_id.clear();
                cancel_lyrics = true;
            }
            if s.romanize_loading {
                s.romanize_loading = false;
                cancel_lyrics = true;
            }
            if cancel_lyrics {
                let _ = cmd_tx.send(AppCommand::CancelLyrics);
            }
            s.last_active_lyric_idx = None;
            app.set_active_lyric_index(-1);
            freed_offscreen |= clear_vec_model_if_nonempty(&models.lyric_lines);
        }
    } else {
        app.set_now_id(SharedString::from(""));
        app.set_now_title(SharedString::from("Nothing playing"));
        app.set_now_subtitle(SharedString::from("Select a track from Home or Search"));
        app.set_now_artist(SharedString::from(""));
        app.set_now_album(SharedString::from(""));
        app.set_now_has_cover(false);
        app.set_now_cover(Image::default());
        app.set_now_has_cover_large(false);
        app.set_now_cover_large(Image::default());
        app.set_now_liked(false);
        app.set_now_downloaded(false);
        s.last_ui_elapsed_secs = None;
        s.last_ui_duration_secs = None;
        app.set_elapsed_label(SharedString::from("0:00"));
        app.set_duration_label(SharedString::from("0:00"));
        app.set_lyrics_status(SharedString::from("idle"));
        app.set_lyrics_source(SharedString::from(""));
        app.set_lyrics_has_non_latin(false);
        app.set_lyrics_romanize_loading(false);
        app.set_has_dynamic_cover(false);
        app.set_lyrics_ambient_color(Color::from_argb_u8(0, 0, 0, 0));
        app.set_lyrics_has_backdrop(false);
        app.set_lyrics_backdrop(Image::default());
        app.set_active_lyric_index(-1);
        sync_vec_model(&models.lyric_lines, &[]);
    }

    if view_switched {
        let was_initialized = !s.last_synced_view.is_empty();
        s.last_synced_view = active_view;
        // Crisp 280ms slide-up + fade-in on page switches (45ms snap window ensures at least
        // 2 rendered frames on 60Hz/144Hz so Slint always animates the full out-transition).
        if was_initialized {
            app.set_page_entering(true);
            let weak_slide = app.as_weak();
            slint::Timer::single_shot(Duration::from_millis(45), move || {
                if let Some(app) = weak_slide.upgrade() {
                    app.set_page_entering(false);
                }
            });
        }
    }
    if freed_offscreen {
        if view_switched {
            crate::core::mem::trim_heap_now();
        } else {
            crate::core::mem::trim_heap();
        }
    }

    if thumbs_only {
        return;
    }

    let show_buf = s.show_buffering_indicator();
    if s.is_buffering && !show_buf && !s.buffering_timer_armed {
        s.buffering_timer_armed = true;
        let weak = app.as_weak();
        slint::Timer::single_shot(Duration::from_millis(410), move || {
            if let Some(app) = weak.upgrade() {
                app.invoke_drain_ui_events();
            }
        });
    }

    app.set_is_playing(s.is_playing);
    app.set_is_buffering(show_buf);
    app.set_shuffle_on(s.queue.is_shuffle());
    app.set_repeat_mode(SharedString::from(s.queue.repeat_mode().as_str()));
    s.last_ui_progress_ratio = s.progress_ratio;
    app.set_progress_ratio(s.progress_ratio);
    app.set_volume_ratio(s.config.volume);
    app.set_muted(s.muted);
    let force_save = !s.is_playing;
    if let Some(snap) = s.take_session_to_save(force_save) {
        let _ = cmd_tx.send(AppCommand::SaveSession(snap));
    }
    sync_media_controls(s, media, true);
    sync_discord_rpc(s, discord);
}

pub(super) fn dispatch_refresh(s: &mut ShellState, cmd_tx: &UnboundedSender<AppCommand>) {
    if s.preview_enabled {
        return;
    }
    s.error_message.clear();
    match s.history.current() {
        "home" => {
            s.content_state = "loading".to_string();
            let mood_params = s
                .live_moods
                .iter()
                .find(|m| m.label == s.active_mood)
                .map(|m| m.params.clone());
            let _ = cmd_tx.send(AppCommand::LoadHome { mood_params });
        }
        "explore" => {
            s.content_state = "loading".to_string();
            let _ = cmd_tx.send(AppCommand::LoadExplore);
        }
        "library" if s.is_authenticated => {
            s.library_state = "loading".to_string();
            s.library_error.clear();
            let _ = cmd_tx.send(AppCommand::LoadLibrary);
        }
        "search" if !s.submitted_query.is_empty() => {
            s.content_state = "loading".to_string();
            let _ = cmd_tx.send(AppCommand::Search {
                query: s.submitted_query.clone(),
                filter: SearchFilter::from_label(&s.search_filter),
            });
        }
        "collection" if !s.collection_browse_id.is_empty() => {
            s.collection_state = "loading".to_string();
            s.collection_error.clear();
            let _ = cmd_tx.send(AppCommand::OpenCollection {
                browse_id: s.collection_browse_id.clone(),
            });
        }
        "artist" if !s.artist_browse_id.is_empty() => {
            s.artist_state = "loading".to_string();
            s.artist_error.clear();
            let _ = cmd_tx.send(AppCommand::OpenArtist {
                browse_id: s.artist_browse_id.clone(),
            });
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lookup_cached_only_does_not_promote_hidden_search_thumbs_over_home() {
        let mut cache = UiImageCache::new();
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let kind = ThumbSize::List(48);

        // Load 18 Home thumbs
        for i in 0..18 {
            let url = format!("https://img.example/home-{i}.jpg");
            assert!(cache.lookup_or_request(Some(&url), kind, &tx).is_none());
            cache.insert(url, kind, Image::default(), [100, 80, 90], None);
        }
        // Navigate to Search and load 18 Search thumbs (evicts oldest 4 Home thumbs since 36 > 32)
        for i in 0..18 {
            let url = format!("https://img.example/search-{i}.jpg");
            assert!(cache.lookup_or_request(Some(&url), kind, &tx).is_none());
            cache.insert(url, kind, Image::default(), [100, 80, 90], None);
        }
        while rx.try_recv().is_ok() {}

        // Return to Home: re-fetch missing Home thumbs while peering at Search cache
        for i in 0..18 {
            let url = format!("https://img.example/home-{i}.jpg");
            if cache.lookup_or_request(Some(&url), kind, &tx).is_none() {
                cache.insert(url, kind, Image::default(), [100, 80, 90], None);
            }
            // Peek hidden Search thumbs (must NOT promote them to MRU)
            let hidden = format!("https://img.example/search-{i}.jpg");
            let _ = cache.lookup_cached_only(Some(&hidden), kind);
        }

        // Every single one of the 18 Home thumbs must now be present with zero re-requests
        while rx.try_recv().is_ok() {}
        for i in 0..18 {
            let url = format!("https://img.example/home-{i}.jpg");
            assert!(
                cache.lookup_or_request(Some(&url), kind, &tx).is_some(),
                "home thumb {i} must stay cached without eviction loop"
            );
        }
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn failed_thumb_clears_requested_and_respects_retry_cooldown() {
        let mut cache = UiImageCache::new();
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let kind = ThumbSize::List(48);
        let url = "https://img.example/flaky.jpg";

        assert!(cache.lookup_or_request(Some(url), kind, &tx).is_none());
        assert!(rx.try_recv().is_ok());

        cache.mark_failed(url.to_string(), kind);
        // During cooldown, do not spam FetchThumb
        assert!(cache.lookup_or_request(Some(url), kind, &tx).is_none());
        assert!(rx.try_recv().is_err());

        // Manual refresh clears failure cooldown and retries cleanly
        cache.clear_failures();
        assert!(cache.lookup_or_request(Some(url), kind, &tx).is_none());
        assert!(rx.try_recv().is_ok());
    }

    #[test]
    fn thumb_budget_and_sidebar_cache_prevent_lru_eviction_blink_loop() {
        let mut cache = UiImageCache::new();
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let list = ThumbSize::List(48);

        // Request 5 sidebar playlist covers: must live outside the 32-entry main LRU
        for i in 0..SIDEBAR_PLAYLIST_LIMIT {
            let url = format!("https://img.example/pl-{i}.jpg");
            assert!(
                cache
                    .lookup_or_request_sidebar_cover(Some(&url), list, true, &tx)
                    .is_none()
            );
            cache.insert(url, list, Image::default(), [40, 40, 40], None);
        }
        assert_eq!(cache.images.len(), 0);
        assert_eq!(cache.sidebar_remote_covers.len(), SIDEBAR_PLAYLIST_LIMIT);

        // Simulate 50 stage items competing in one frame: hard budget caps at MAX_STAGE_THUMB_BUDGET (29)
        let mut budget = ThumbFetchBudget::new(MAX_STAGE_THUMB_BUDGET);
        let mut allowed_urls = Vec::new();
        for i in 0..50 {
            let url = format!("https://img.example/stage-{i}.jpg");
            if budget.allow(Some(&url), list, true) {
                assert!(cache.lookup_or_request(Some(&url), list, &tx).is_none());
                cache.insert(url.clone(), list, Image::default(), [80, 60, 50], None);
                allowed_urls.push(url);
            }
        }
        assert_eq!(allowed_urls.len(), MAX_STAGE_THUMB_BUDGET);
        assert!(allowed_urls.len() + 2 < THUMB_CACHE_CAP);

        // Add Now Playing small + large covers: NONE of the 29 active stage thumbs get evicted!
        let now_url = "https://img.example/now.jpg".to_string();
        let _ = cache.lookup_or_request(Some(&now_url), list, &tx);
        cache.insert(now_url.clone(), list, Image::default(), [90, 70, 60], None);
        let large = ThumbSize::lyrics_cover_hq(true);
        let _ = cache.lookup_or_request(Some(&now_url), large, &tx);
        cache.insert(now_url, large, Image::default(), [90, 70, 60], None);
        while rx.try_recv().is_ok() {}

        // Re-running the exact same frame produces ZERO new FetchThumb commands (0% idle CPU, 0 blinking)
        for url in &allowed_urls {
            assert!(cache.lookup_or_request(Some(url), list, &tx).is_some());
        }
        assert!(rx.try_recv().is_err());
        assert!(!cache.has_pending_requests());
    }

    #[test]
    fn card_shelf_fetch_window_slides_cleanly_across_carousel() {
        assert_eq!(card_shelf_fetch_window(6, 0.0), 0..6);
        assert_eq!(card_shelf_fetch_window(14, 0.0), 0..8);
        assert_eq!(card_shelf_fetch_window(14, 420.0), 2..10);
        assert_eq!(card_shelf_fetch_window(14, 5000.0), 6..14);
    }
}
