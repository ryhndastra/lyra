use std::cell::RefCell;
use std::rc::Rc;

use slint::{ComponentHandle, SharedString};
use tokio::sync::mpsc::UnboundedSender;

use crate::core::AppCommand;
use crate::innertube::{SearchFilter, Track};
use crate::integrations::discord_rpc::DiscordRpcBridge;
use crate::integrations::hotkey::GlobalHotkeyBridge;
use crate::integrations::media_controls::MediaControlsBridge;
use crate::integrations::remote::RemoteBridge;
use crate::integrations::tray::TrayBridge;
use crate::lyrics::LyricsState;
use crate::ui::island::{ActionSink as IslandActionSink, IslandController};
use crate::ui::pet::{DesktopPetController, PetActionSink};
use crate::ui::settings_callbacks::wire_settings;
use crate::ui::state::{QUEUE_PAGE_SIZE, ShellState, filter_placeholder_by_mood};
use crate::ui::transfer_callbacks::wire_transfer;
use crate::ui::{AppWindow, UiImageCache, UiModels, dispatch_refresh, sync_ui};

#[derive(Clone)]
pub(super) struct UiCtx {
    pub(super) state: Rc<RefCell<ShellState>>,
    pub(super) img_cache: Rc<RefCell<UiImageCache>>,
    pub(super) models: Rc<UiModels>,
    pub(super) media: Rc<RefCell<Option<MediaControlsBridge>>>,
    pub(super) discord: Rc<RefCell<DiscordRpcBridge>>,
    pub(super) hotkey: Rc<RefCell<GlobalHotkeyBridge>>,
    pub(super) island: Rc<RefCell<IslandController>>,
    pub(super) island_sink: IslandActionSink,
    pub(super) pet: Rc<RefCell<DesktopPetController>>,
    pub(super) pet_sink: PetActionSink,
    pub(super) remote: Rc<RefCell<RemoteBridge>>,
    pub(super) tray: Rc<TrayBridge>,
    pub(super) cmd_tx: UnboundedSender<AppCommand>,
}

impl UiCtx {
    pub(super) fn sync(&self, app: &AppWindow) {
        sync_ui(
            &mut self.state.borrow_mut(),
            &mut self.img_cache.borrow_mut(),
            &self.models,
            &mut self.media.borrow_mut(),
            &mut self.discord.borrow_mut(),
            app,
            &self.cmd_tx,
        );
        let s = self.state.borrow();
        if s.config.pet_enabled || self.pet.borrow().is_visible() {
            crate::ui::pet::sync_desktop_pet(&self.pet, &s, &self.pet_sink);
        }
        if self.remote.borrow().is_running() {
            crate::ui::sync_remote_snapshot(&self.remote, &s, &self.img_cache.borrow(), app);
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn wire_callbacks(
    app: &AppWindow,
    state: Rc<RefCell<ShellState>>,
    img_cache: Rc<RefCell<UiImageCache>>,
    models: Rc<UiModels>,
    media: Rc<RefCell<Option<MediaControlsBridge>>>,
    discord: Rc<RefCell<DiscordRpcBridge>>,
    hotkey: Rc<RefCell<GlobalHotkeyBridge>>,
    island: Rc<RefCell<IslandController>>,
    island_sink: IslandActionSink,
    pet: Rc<RefCell<DesktopPetController>>,
    pet_sink: PetActionSink,
    remote: Rc<RefCell<RemoteBridge>>,
    tray: Rc<TrayBridge>,
    cmd_tx: UnboundedSender<AppCommand>,
) {
    let ctx = UiCtx {
        state,
        img_cache,
        models,
        media,
        discord,
        hotkey,
        island,
        island_sink,
        pet,
        pet_sink,
        remote,
        tray,
        cmd_tx,
    };
    wire_navigation(app, &ctx);
    wire_settings(app, &ctx);
    wire_transfer(app, &ctx);
    wire_search(app, &ctx);
    wire_shelves_and_playback(app, &ctx);
}

fn wire_navigation(app: &AppWindow, ctx: &UiCtx) {
    let weak = app.as_weak();
    let c = ctx.clone();
    app.on_navigate(move |view| {
        if let Some(app) = weak.upgrade() {
            {
                let mut s = c.state.borrow_mut();
                s.history.navigate(view.as_str());
                if !s.preview_enabled && view == "explore" && s.live_explore_cards.is_empty() {
                    s.content_state = "loading".to_string();
                    let _ = c.cmd_tx.send(AppCommand::LoadExplore);
                } else if !s.preview_enabled
                    && view == "home"
                    && s.live_home_tracks.is_empty()
                    && s.live_home_track_shelves.is_empty()
                {
                    dispatch_refresh(&mut s, &c.cmd_tx);
                } else if !s.preview_enabled
                    && view == "library"
                    && s.is_authenticated
                    && ((s.library_state != "ready" && s.library_state != "loading")
                        || s.library_dirty)
                {
                    if s.library_state != "ready" {
                        s.library_state = "loading".to_string();
                    }
                    s.library_dirty = false;
                    s.library_error.clear();
                    let _ = c.cmd_tx.send(AppCommand::LoadLibrary);
                }
            }
            c.sync(&app);
        }
    });

    let weak = app.as_weak();
    let c = ctx.clone();
    app.on_go_back(move || {
        if let Some(app) = weak.upgrade() {
            c.state.borrow_mut().history.go_back();
            c.sync(&app);
        }
    });

    let weak = app.as_weak();
    let c = ctx.clone();
    app.on_go_forward(move || {
        if let Some(app) = weak.upgrade() {
            c.state.borrow_mut().history.go_forward();
            c.sync(&app);
        }
    });

    let weak = app.as_weak();
    let c = ctx.clone();
    app.on_refresh_view(move || {
        if let Some(app) = weak.upgrade() {
            c.img_cache.borrow_mut().clear_failures();
            dispatch_refresh(&mut c.state.borrow_mut(), &c.cmd_tx);
            c.sync(&app);
        }
    });

    let weak = app.as_weak();
    let c = ctx.clone();
    app.on_retry_load(move || {
        if let Some(app) = weak.upgrade() {
            c.img_cache.borrow_mut().clear_failures();
            dispatch_refresh(&mut c.state.borrow_mut(), &c.cmd_tx);
            c.sync(&app);
        }
    });

    let weak = app.as_weak();
    let c = ctx.clone();
    app.on_dismiss_notice(move || {
        if let Some(app) = weak.upgrade() {
            c.state.borrow_mut().status_notice.clear();
            c.sync(&app);
        }
    });

    let weak = app.as_weak();
    let c = ctx.clone();
    app.on_toggle_drawer(move |name| {
        if let Some(app) = weak.upgrade() {
            let next = if name.is_empty() || app.get_right_drawer() == name {
                SharedString::from("")
            } else {
                name
            };
            if next.as_str() == "queue" {
                let mut s = c.state.borrow_mut();
                if let Some(idx) = s.queue.current_index() {
                    s.queue_page = (idx / QUEUE_PAGE_SIZE) + 1;
                }
            }
            app.set_right_drawer(next);
            c.sync(&app);
        }
    });

    let weak = app.as_weak();
    let c = ctx.clone();
    app.on_toggle_lyrics_stage(move || {
        if let Some(app) = weak.upgrade() {
            {
                let mut s = c.state.borrow_mut();
                if s.history.current() == "lyrics" {
                    if s.history.can_go_back() {
                        s.history.go_back();
                    } else {
                        s.history.navigate("home");
                    }
                } else {
                    if app.get_right_drawer() == "lyrics" {
                        app.set_right_drawer(SharedString::from(""));
                    }
                    s.history.navigate("lyrics");
                }
            }
            c.sync(&app);
        }
    });
}

fn wire_search(app: &AppWindow, ctx: &UiCtx) {
    let weak = app.as_weak();
    let c = ctx.clone();
    app.on_search_text_edited(move |text| {
        if let Some(app) = weak.upgrade() {
            let trimmed = text.trim().to_string();
            let cache_key = trimmed.to_ascii_lowercase();
            let debounce_req: Option<(u64, String)> = {
                let mut s = c.state.borrow_mut();
                s.suggestions_debounce_gen = s.suggestions_debounce_gen.wrapping_add(1);
                let seq = s.suggestions_debounce_gen;
                if trimmed.is_empty() || s.preview_enabled {
                    s.suggestions_input.clear();
                    s.suggestions_open = false;
                    s.live_suggestions = Default::default();
                    let _ = c.cmd_tx.send(AppCommand::CancelSearchSuggestions);
                    None
                } else {
                    s.suggestions_input = trimmed.clone();
                    s.suggestions_open = true;
                    if let Some(cached) = s.suggestions_cache.get(&cache_key).cloned() {
                        s.live_suggestions = cached;
                        if s.live_suggestions.items.is_empty() {
                            s.live_suggestions.items = s.local_suggestion_matches(&trimmed);
                        }
                        let _ = c.cmd_tx.send(AppCommand::CancelSearchSuggestions);
                        None
                    } else {
                        // Show instant local song hits + matching prefix queries on every character
                        // while debouncing live YouTube requests (260 ms) to avoid request spam.
                        let local = s.local_suggestion_matches(&trimmed);
                        let prefix_qs = s.cached_prefix_queries(&trimmed);
                        s.live_suggestions.queries = prefix_qs;
                        s.live_suggestions.items = local;
                        Some((seq, trimmed))
                    }
                }
            };
            c.sync(&app);

            if let Some((my_gen, query)) = debounce_req {
                let weak_d = weak.clone();
                let c_d = c.clone();
                slint::Timer::single_shot(std::time::Duration::from_millis(260), move || {
                    if weak_d.upgrade().is_none() {
                        return;
                    }
                    let s = c_d.state.borrow();
                    if s.suggestions_debounce_gen == my_gen
                        && s.suggestions_open
                        && s.suggestions_input == query
                    {
                        let _ = c_d
                            .cmd_tx
                            .send(AppCommand::FetchSearchSuggestions { query });
                    }
                });
            }
        }
    });

    let weak = app.as_weak();
    let c = ctx.clone();
    app.on_close_suggestions(move || {
        if let Some(app) = weak.upgrade() {
            {
                let mut s = c.state.borrow_mut();
                s.suggestions_debounce_gen = s.suggestions_debounce_gen.wrapping_add(1);
                s.suggestions_open = false;
                s.live_suggestions = Default::default();
                let _ = c.cmd_tx.send(AppCommand::CancelSearchSuggestions);
            }
            c.sync(&app);
        }
    });

    let weak = app.as_weak();
    let c = ctx.clone();
    app.on_select_suggestion_query(move |query| {
        if let Some(app) = weak.upgrade() {
            let trimmed = query.trim().to_string();
            app.set_search_query(SharedString::from(&trimmed));
            {
                let mut s = c.state.borrow_mut();
                s.suggestions_open = false;
                s.live_suggestions = Default::default();
                s.submitted_query = trimmed.clone();
                s.history.navigate("search");
                if !s.preview_enabled && !trimmed.is_empty() {
                    s.content_state = "loading".to_string();
                    let _ = c.cmd_tx.send(AppCommand::Search {
                        query: trimmed,
                        filter: SearchFilter::from_label(&s.search_filter),
                    });
                }
            }
            c.sync(&app);
        }
    });

    let weak = app.as_weak();
    let c = ctx.clone();
    app.on_select_suggestion_item(move |id, is_track| {
        if let Some(app) = weak.upgrade() {
            let id_str = id.to_string();
            if is_track {
                let maybe_track = {
                    let mut s = c.state.borrow_mut();
                    let found = s.find_track(&id_str);
                    s.suggestions_open = false;
                    s.live_suggestions = Default::default();
                    found
                };
                if let Some(track) = maybe_track {
                    let mut s = c.state.borrow_mut();
                    if let Some(first) = s.play_track_list(vec![track], 0)
                        && !s.preview_enabled
                    {
                        let _ = c.cmd_tx.send(AppCommand::PlayTrack { track: first });
                        if let Some(next_id) = s.next_queue_video_id() {
                            let _ = c.cmd_tx.send(AppCommand::PrefetchTrack { video_id: next_id });
                        }
                        if let Some(seed) = s.take_autoplay_seed_if_needed() {
                            let _ = c.cmd_tx.send(AppCommand::LoadAutoplayRadio {
                                seed_video_id: seed,
                            });
                        }
                    }
                }
                c.sync(&app);
            } else {
                let maybe_card = {
                    let mut s = c.state.borrow_mut();
                    let card = s.live_suggestions.items.iter().find_map(|it| match it {
                        crate::innertube::SearchSuggestionItem::Card(card) if card.id == id_str => {
                            Some(card.clone())
                        }
                        _ => None,
                    });
                    s.suggestions_open = false;
                    s.live_suggestions = Default::default();
                    card
                };
                if let Some(card) = maybe_card {
                    if crate::innertube::is_artist_browse_id(&card.id) {
                        let mut s = c.state.borrow_mut();
                        s.start_loading_artist(card.id.clone());
                        let _ = c
                            .cmd_tx
                            .send(AppCommand::OpenArtist { browse_id: card.id });
                    } else {
                        let mut s = c.state.borrow_mut();
                        s.collection_browse_id = card.id.clone();
                        s.collection_state = "loading".to_string();
                        s.collection_error.clear();
                        s.collection_filter.clear();
                        s.collection_page = 1;
                        s.live_collection = None;
                        s.history.navigate("collection");
                        let _ = c
                            .cmd_tx
                            .send(AppCommand::OpenCollection { browse_id: card.id });
                    }
                }
                c.sync(&app);
            }
        }
    });

    let weak = app.as_weak();
    let c = ctx.clone();
    app.on_submit_search(move |query| {
        if let Some(app) = weak.upgrade() {
            {
                let mut s = c.state.borrow_mut();
                s.suggestions_open = false;
                s.live_suggestions = Default::default();
            }
            let trimmed = query.trim().to_string();
            if let Some(link) = crate::transfer::sources::detect_external_music_url(&trimmed) {
                if link.is_single_track() {
                    {
                        let mut s = c.state.borrow_mut();
                        s.submitted_query = trimmed.clone();
                        s.history.navigate("search");
                        s.content_state = "loading".to_string();
                        let _ = c.cmd_tx.send(AppCommand::ResolveExternalMusicLink {
                            url: trimmed,
                        });
                    }
                    c.sync(&app);
                    return;
                } else {
                    {
                        let mut s = c.state.borrow_mut();
                        s.history.navigate("transfer");
                        s.transfer_status = "matching".to_string();
                        s.transfer_message.clear();
                        s.transfer_current_song.clear();
                        s.transfer_done = 0;
                        s.transfer_total = 0;
                        s.transfer_session = None;
                        s.inspect_row_index = None;
                        s.created_playlist_id.clear();
                    }
                    app.set_settings_open(false);
                    app.set_transfer_input(SharedString::from(&trimmed));
                    let _ = c.cmd_tx.send(AppCommand::StartPlaylistTransfer {
                        input: trimmed,
                    });
                    c.sync(&app);
                    return;
                }
            }
            {
                let mut s = c.state.borrow_mut();
                s.submitted_query = trimmed;
                s.history.navigate("search");
                if !s.preview_enabled && !s.submitted_query.is_empty() {
                    s.content_state = "loading".to_string();
                    let _ = c.cmd_tx.send(AppCommand::Search {
                        query: s.submitted_query.clone(),
                        filter: SearchFilter::from_label(&s.search_filter),
                    });
                }
            }
            c.sync(&app);
        }
    });

    let weak = app.as_weak();
    let c = ctx.clone();
    app.on_clear_search(move || {
        if let Some(app) = weak.upgrade() {
            {
                let mut s = c.state.borrow_mut();
                s.suggestions_open = false;
                s.suggestions_input.clear();
                s.live_suggestions = Default::default();
                s.submitted_query.clear();
                s.live_search_tracks.clear();
                s.live_search_cards.clear();
                s.live_search_top_is_card = false;
                app.set_search_query(SharedString::from(""));
            }
            c.sync(&app);
        }
    });

    let weak = app.as_weak();
    let c = ctx.clone();
    app.on_set_search_filter(move |flt| {
        if let Some(app) = weak.upgrade() {
            {
                let mut s = c.state.borrow_mut();
                s.search_filter = flt.to_string();
                if !s.preview_enabled && !s.submitted_query.is_empty() {
                    s.content_state = "loading".to_string();
                    let _ = c.cmd_tx.send(AppCommand::Search {
                        query: s.submitted_query.clone(),
                        filter: SearchFilter::from_label(&s.search_filter),
                    });
                }
            }
            c.sync(&app);
        }
    });

    let weak = app.as_weak();
    let c = ctx.clone();
    app.on_select_mood(move |mood| {
        if let Some(app) = weak.upgrade() {
            {
                let mut s = c.state.borrow_mut();
                if s.active_mood == mood.as_str() {
                    s.active_mood.clear();
                } else {
                    s.active_mood = mood.to_string();
                }
                s.mixes_page = 1;
                if !s.preview_enabled {
                    dispatch_refresh(&mut s, &c.cmd_tx);
                }
            }
            c.sync(&app);
        }
    });
}

fn wire_shelves_and_playback(app: &AppWindow, ctx: &UiCtx) {
    let weak = app.as_weak();
    let c = ctx.clone();
    app.on_load_more_home(move || {
        if let Some(app) = weak.upgrade() {
            let triggered = {
                let mut s = c.state.borrow_mut();
                if !s.preview_enabled
                    && !s.home_loading_more
                    && s.live_home_card_shelves.len() < crate::ui::state::MAX_HOME_CARD_SHELVES
                    && let Some(token) = s.home_continuation.take()
                {
                    s.home_loading_more = true;
                    let _ = c
                        .cmd_tx
                        .send(AppCommand::LoadMoreHome { continuation: token });
                    true
                } else {
                    false
                }
            };
            if triggered {
                c.sync(&app);
            }
        }
    });

    // 180ms single-shot scroll-settle debounce: skips mid-scroll thumbnail downloads/decodes
    // while flying past intermediate shelves, slashing scroll CPU & RAM spikes dramatically!
    let weak = app.as_weak();
    let c = ctx.clone();
    app.on_home_scroll_changed(move |scroll_px, max_scroll_px| {
        if weak.upgrade().is_some() {
            let my_gen = {
                let mut s = c.state.borrow_mut();
                s.home_scroll_px = scroll_px.max(0.0);
                s.home_scroll_gen = s.home_scroll_gen.wrapping_add(1);
                s.home_scroll_gen
            };
            let weak_t = weak.clone();
            let c_t = c.clone();
            slint::Timer::single_shot(std::time::Duration::from_millis(180), move || {
                let Some(app) = weak_t.upgrade() else {
                    return;
                };
                let should_sync = {
                    let mut s = c_t.state.borrow_mut();
                    if s.home_scroll_gen != my_gen || s.history.current() != "home" {
                        return;
                    }
                    let mut sync_needed =
                        (s.home_scroll_px - s.home_last_synced_scroll_px).abs() >= 140.0;
                    if !s.preview_enabled
                        && !s.home_loading_more
                        && max_scroll_px > 40.0
                        && s.home_scroll_px >= max_scroll_px - 280.0
                        && s.live_home_card_shelves.len()
                            < crate::ui::state::MAX_HOME_CARD_SHELVES
                        && let Some(token) = s.home_continuation.take()
                    {
                        s.home_loading_more = true;
                        let _ = c_t
                            .cmd_tx
                            .send(AppCommand::LoadMoreHome { continuation: token });
                        sync_needed = true;
                    }
                    if sync_needed {
                        s.home_last_synced_scroll_px = s.home_scroll_px;
                    }
                    sync_needed
                };
                if should_sync {
                    c_t.sync(&app);
                }
            });
        }
    });

    let weak = app.as_weak();
    let c = ctx.clone();
    app.on_home_shelf_scrolled(move |idx, px| {
        if let Some(app) = weak.upgrade()
            && let Ok(slot) = usize::try_from(idx)
        {
            let should_sync = {
                let mut s = c.state.borrow_mut();
                let next = px.max(0.0);
                let prev = s.home_card_shelf_scroll_px.get(&slot).copied().unwrap_or(0.0);
                if (next - prev).abs() >= 140.0 || (next < 2.0 && prev >= 140.0) {
                    s.home_card_shelf_scroll_px.insert(slot, next);
                    true
                } else {
                    false
                }
            };
            if should_sync {
                c.sync(&app);
            }
        }
    });

    let weak = app.as_weak();
    let c = ctx.clone();
    app.on_explore_shelf_scrolled(move |idx, px| {
        if let Some(app) = weak.upgrade()
            && let Ok(slot) = usize::try_from(idx)
        {
            let should_sync = {
                let mut s = c.state.borrow_mut();
                let next = px.max(0.0);
                let prev = s
                    .explore_card_shelf_scroll_px
                    .get(&slot)
                    .copied()
                    .unwrap_or(0.0);
                if (next - prev).abs() >= 140.0 || (next < 2.0 && prev >= 140.0) {
                    s.explore_card_shelf_scroll_px.insert(slot, next);
                    true
                } else {
                    false
                }
            };
            if should_sync {
                c.sync(&app);
            }
        }
    });

    let weak = app.as_weak();
    let c = ctx.clone();
    app.on_search_shelf_scrolled(move |px| {
        if let Some(app) = weak.upgrade() {
            let should_sync = {
                let mut s = c.state.borrow_mut();
                let next = px.max(0.0);
                if (next - s.search_card_shelf_scroll_px).abs() >= 140.0
                    || (next < 2.0 && s.search_card_shelf_scroll_px >= 140.0)
                {
                    s.search_card_shelf_scroll_px = next;
                    true
                } else {
                    false
                }
            };
            if should_sync {
                c.sync(&app);
            }
        }
    });

    let weak = app.as_weak();
    let c = ctx.clone();
    app.on_pick_playlist_cover(move |pl_id| {
        if weak.upgrade().is_some() {
            let _ = c.cmd_tx.send(AppCommand::PickPlaylistCover {
                playlist_id: pl_id.to_string(),
            });
        }
    });

    let weak = app.as_weak();
    let c = ctx.clone();
    app.on_play_all_mixes(move || {
        if let Some(app) = weak.upgrade() {
            {
                let mut s = c.state.borrow_mut();
                let tracks: Vec<Track> = if s.preview_enabled {
                    let mood = s.active_mood.clone();
                    filter_placeholder_by_mood(&s.placeholder_catalog().tracks, &mood)
                        .into_iter()
                        .cloned()
                        .collect()
                } else if let Some(first_sh) = s.live_home_track_shelves.first() {
                    first_sh.tracks.clone()
                } else {
                    s.live_home_tracks.clone()
                };
                if let Some(first) = s.play_track_list(tracks, 0)
                    && !s.preview_enabled
                {
                    let _ = c.cmd_tx.send(AppCommand::PlayTrack { track: first });
                    if let Some(next_id) = s.next_queue_video_id() {
                        let _ = c.cmd_tx.send(AppCommand::PrefetchTrack { video_id: next_id });
                    }
                    if let Some(seed) = s.take_autoplay_seed_if_needed() {
                        let _ = c.cmd_tx.send(AppCommand::LoadAutoplayRadio {
                            seed_video_id: seed,
                        });
                    }
                }
            }
            c.sync(&app);
        }
    });

    let weak = app.as_weak();
    let c = ctx.clone();
    app.on_play_all_home_tracks_2(move || {
        if let Some(app) = weak.upgrade() {
            {
                let mut s = c.state.borrow_mut();
                let tracks: Vec<Track> = if s.live_home_track_shelves.len() >= 2 {
                    s.live_home_track_shelves[1].tracks.clone()
                } else if s.live_home_tracks.len() > 12 {
                    s.live_home_tracks[12..].to_vec()
                } else {
                    Vec::new()
                };
                if let Some(first) = s.play_track_list(tracks, 0)
                    && !s.preview_enabled
                {
                    let _ = c.cmd_tx.send(AppCommand::PlayTrack { track: first });
                    if let Some(next_id) = s.next_queue_video_id() {
                        let _ = c.cmd_tx.send(AppCommand::PrefetchTrack { video_id: next_id });
                    }
                    if let Some(seed) = s.take_autoplay_seed_if_needed() {
                        let _ = c.cmd_tx.send(AppCommand::LoadAutoplayRadio {
                            seed_video_id: seed,
                        });
                    }
                }
            }
            c.sync(&app);
        }
    });

    let weak = app.as_weak();
    let c = ctx.clone();
    app.on_history_prev_page(move || {
        if let Some(app) = weak.upgrade() {
            {
                let mut s = c.state.borrow_mut();
                s.history_page = s.history_page.saturating_sub(1).max(1);
            }
            c.sync(&app);
        }
    });

    let weak = app.as_weak();
    let c = ctx.clone();
    app.on_history_next_page(move || {
        if let Some(app) = weak.upgrade() {
            {
                let mut s = c.state.borrow_mut();
                s.history_page = s.history_page.saturating_add(1);
            }
            c.sync(&app);
        }
    });

    let weak = app.as_weak();
    let c = ctx.clone();
    app.on_play_track(move |id| {
        if let Some(app) = weak.upgrade() {
            {
                let mut s = c.state.borrow_mut();
                if s.now_track
                    .as_ref()
                    .is_some_and(|t| t.video_id == id.as_str())
                    && s.stream_active
                {
                    s.is_playing = !s.is_playing;
                    if !s.preview_enabled {
                        let _ = c.cmd_tx.send(if s.is_playing {
                            AppCommand::AudioResume
                        } else {
                            AppCommand::AudioPause
                        });
                    }
                } else if let Some(track) = s.find_track(id.as_str()) {
                    s.select_track(track.clone());
                    if !s.preview_enabled {
                        let _ = c.cmd_tx.send(AppCommand::PlayTrack { track });
                        if let Some(next_id) = s.next_queue_video_id() {
                            let _ = c.cmd_tx.send(AppCommand::PrefetchTrack { video_id: next_id });
                        }
                        if let Some(seed) = s.take_autoplay_seed_if_needed() {
                            let _ = c.cmd_tx.send(AppCommand::LoadAutoplayRadio {
                                seed_video_id: seed,
                            });
                        }
                    }
                }
            }
            c.sync(&app);
        }
    });

    let c = ctx.clone();
    app.on_hover_track(move |id| {
        let s = c.state.borrow();
        let vid = id.trim();
        if s.preview_enabled || vid.is_empty() {
            return;
        }
        if s.now_track.as_ref().is_some_and(|t| t.video_id == vid) {
            return;
        }
        let _ = c.cmd_tx.send(AppCommand::HoverPrefetchTrack {
            video_id: vid.to_string(),
        });
    });

    let weak = app.as_weak();
    let c = ctx.clone();
    app.on_toggle_like_track(move |id| {
        if let Some(app) = weak.upgrade() {
            {
                let mut s = c.state.borrow_mut();
                let key = id.to_string();
                let liked = if s.liked_ids.remove(&key) {
                    s.live_liked_tracks.retain(|t| t.video_id != key);
                    false
                } else {
                    s.liked_ids.insert(key.clone());
                    if let Some(track) = s.find_track(&key)
                        && !s.live_liked_tracks.iter().any(|t| t.video_id == key)
                    {
                        s.live_liked_tracks.insert(0, track);
                    }
                    true
                };
                if s.is_authenticated && !s.preview_enabled {
                    let _ = c.cmd_tx.send(AppCommand::SetTrackLiked {
                        video_id: key,
                        liked,
                    });
                }
            }
            c.sync(&app);
        }
    });

    let weak = app.as_weak();
    let c = ctx.clone();
    app.on_toggle_like_now(move || {
        if let Some(app) = weak.upgrade() {
            {
                let mut s = c.state.borrow_mut();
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
                        let _ = c.cmd_tx.send(AppCommand::SetTrackLiked {
                            video_id: id,
                            liked,
                        });
                    }
                }
            }
            c.sync(&app);
        }
    });

    let weak = app.as_weak();
    let c = ctx.clone();
    app.on_download_track(move |id| {
        if let Some(app) = weak.upgrade() {
            {
                let mut s = c.state.borrow_mut();
                if !s.preview_enabled
                    && let Some(track) = s.find_track(id.as_str())
                {
                    s.download_status = format!("Queued offline download: {}...", track.title);
                    let _ = c.cmd_tx.send(AppCommand::DownloadTrack { track });
                }
            }
            c.sync(&app);
        }
    });

    let weak = app.as_weak();
    let c = ctx.clone();
    app.on_download_now(move || {
        if let Some(app) = weak.upgrade() {
            {
                let mut s = c.state.borrow_mut();
                if !s.preview_enabled
                    && let Some(track) = s.now_track.clone()
                {
                    s.download_status = format!("Queued offline download: {}...", track.title);
                    let _ = c.cmd_tx.send(AppCommand::DownloadTrack { track });
                }
            }
            c.sync(&app);
        }
    });

    let weak = app.as_weak();
    let c = ctx.clone();
    app.on_remove_download(move |id| {
        if let Some(app) = weak.upgrade() {
            let _ = c.cmd_tx.send(AppCommand::RemoveDownload {
                video_id: id.to_string(),
            });
            c.sync(&app);
        }
    });

    let weak = app.as_weak();
    let c = ctx.clone();
    app.on_play_all_liked(move || {
        if let Some(app) = weak.upgrade() {
            {
                let mut s = c.state.borrow_mut();
                let tracks: Vec<Track> = if s.preview_enabled {
                    s.placeholder_catalog()
                        .tracks
                        .iter()
                        .map(|(t, _)| t.clone())
                        .collect()
                } else {
                    s.live_liked_tracks.clone()
                };
                if let Some(first) = s.play_track_list(tracks, 0)
                    && !s.preview_enabled
                {
                    let _ = c.cmd_tx.send(AppCommand::PlayTrack { track: first });
                    if let Some(next_id) = s.next_queue_video_id() {
                        let _ = c.cmd_tx.send(AppCommand::PrefetchTrack { video_id: next_id });
                    }
                }
            }
            c.sync(&app);
        }
    });

    let weak = app.as_weak();
    let c = ctx.clone();
    app.on_library_prev_page(move || {
        if let Some(app) = weak.upgrade() {
            {
                let mut s = c.state.borrow_mut();
                s.library_page = s.library_page.saturating_sub(1).max(1);
            }
            c.sync(&app);
        }
    });

    let weak = app.as_weak();
    let c = ctx.clone();
    app.on_library_next_page(move || {
        if let Some(app) = weak.upgrade() {
            {
                let mut s = c.state.borrow_mut();
                s.library_page = s.library_page.saturating_add(1);
            }
            c.sync(&app);
        }
    });

    let weak = app.as_weak();
    let c = ctx.clone();
    app.on_library_pl_prev_page(move || {
        if let Some(app) = weak.upgrade() {
            {
                let mut s = c.state.borrow_mut();
                s.library_pl_page = s.library_pl_page.saturating_sub(1).max(1);
            }
            c.sync(&app);
        }
    });

    let weak = app.as_weak();
    let c = ctx.clone();
    app.on_library_pl_next_page(move || {
        if let Some(app) = weak.upgrade() {
            {
                let mut s = c.state.borrow_mut();
                s.library_pl_page = s.library_pl_page.saturating_add(1);
            }
            c.sync(&app);
        }
    });

    let weak = app.as_weak();
    let c = ctx.clone();
    app.on_play_all_downloads(move || {
        if let Some(app) = weak.upgrade() {
            {
                let mut s = c.state.borrow_mut();
                let tracks: Vec<Track> = s.downloads.iter().map(|d| d.to_track()).collect();
                if let Some(first) = s.play_track_list(tracks, 0) {
                    let _ = c.cmd_tx.send(AppCommand::PlayTrack { track: first });
                }
            }
            c.sync(&app);
        }
    });

    let weak = app.as_weak();
    let c = ctx.clone();
    app.on_downloads_prev_page(move || {
        if let Some(app) = weak.upgrade() {
            {
                let mut s = c.state.borrow_mut();
                s.downloads_page = s.downloads_page.saturating_sub(1).max(1);
            }
            c.sync(&app);
        }
    });

    let weak = app.as_weak();
    let c = ctx.clone();
    app.on_downloads_next_page(move || {
        if let Some(app) = weak.upgrade() {
            {
                let mut s = c.state.borrow_mut();
                s.downloads_page = s.downloads_page.saturating_add(1);
            }
            c.sync(&app);
        }
    });

    let weak = app.as_weak();
    let c = ctx.clone();
    app.on_open_shelf_card(move |card_id| {
        if let Some(app) = weak.upgrade() {
            {
                let mut s = c.state.borrow_mut();
                if s.preview_enabled {
                    let mood = s
                        .placeholder_catalog()
                        .cards
                        .iter()
                        .find(|(card, _)| card.id == card_id.as_str())
                        .map(|(_, m)| m.clone())
                        .unwrap_or_default();
                    let tracks: Vec<Track> =
                        filter_placeholder_by_mood(&s.placeholder_catalog().tracks, &mood)
                            .into_iter()
                            .cloned()
                            .collect();
                    if s.play_track_list(tracks, 0).is_some() {
                        app.set_right_drawer(SharedString::from("queue"));
                    }
                } else if s.is_video_shelf_card(card_id.as_str())
                    && let Some(track) = s.find_track(card_id.as_str())
                {
                    // Song square tiles (e.g. inside Listen again) play immediately on click.
                    if let Some(first) = s.play_track_list(vec![track], 0) {
                        let _ = c.cmd_tx.send(AppCommand::PlayTrack { track: first });
                        if let Some(next_id) = s.next_queue_video_id() {
                            let _ = c.cmd_tx.send(AppCommand::PrefetchTrack { video_id: next_id });
                        }
                        if let Some(seed) = s.take_autoplay_seed_if_needed() {
                            let _ = c.cmd_tx.send(AppCommand::LoadAutoplayRadio {
                                seed_video_id: seed,
                            });
                        }
                    }
                } else if crate::innertube::is_artist_browse_id(card_id.as_str()) {
                    s.start_loading_artist(card_id.to_string());
                    let _ = c.cmd_tx.send(AppCommand::OpenArtist {
                        browse_id: card_id.to_string(),
                    });
                } else {
                    s.collection_browse_id = card_id.to_string();
                    s.collection_state = "loading".to_string();
                    s.collection_error.clear();
                    s.collection_filter.clear();
                    s.collection_page = 1;
                    s.live_collection = None;
                    s.history.navigate("collection");
                    let _ = c.cmd_tx.send(AppCommand::OpenCollection {
                        browse_id: card_id.to_string(),
                    });
                }
            }
            c.sync(&app);
        }
    });

    let weak = app.as_weak();
    let c = ctx.clone();
    app.on_open_playlist(move |pl_id| {
        if let Some(app) = weak.upgrade() {
            {
                let mut s = c.state.borrow_mut();
                if s.preview_enabled {
                    let mood = s
                        .placeholder_catalog()
                        .playlists
                        .iter()
                        .find(|p| p.id == pl_id.as_str())
                        .map(|p| p.mood.clone())
                        .unwrap_or_default();
                    let tracks: Vec<Track> =
                        filter_placeholder_by_mood(&s.placeholder_catalog().tracks, &mood)
                            .into_iter()
                            .cloned()
                            .collect();
                    if s.play_track_list(tracks, 0).is_some() {
                        app.set_right_drawer(SharedString::from("queue"));
                    }
                } else {
                    s.collection_browse_id = pl_id.to_string();
                    s.collection_state = "loading".to_string();
                    s.collection_error.clear();
                    s.collection_filter.clear();
                    s.collection_page = 1;
                    s.live_collection = None;
                    s.history.navigate("collection");
                    let _ = c.cmd_tx.send(AppCommand::OpenCollection {
                        browse_id: pl_id.to_string(),
                    });
                }
            }
            c.sync(&app);
        }
    });

    // --- Collection Detail View callbacks ---
    let weak = app.as_weak();
    let c = ctx.clone();
    app.on_play_collection(move || {
        if let Some(app) = weak.upgrade() {
            {
                let mut s = c.state.borrow_mut();
                let tracks = s
                    .live_collection
                    .as_ref()
                    .map(|col| col.tracks.clone())
                    .unwrap_or_default();
                if let Some(first) = s.play_track_list(tracks, 0)
                    && !s.preview_enabled
                {
                    let _ = c.cmd_tx.send(AppCommand::PlayTrack { track: first });
                    if let Some(next_id) = s.next_queue_video_id() {
                        let _ = c.cmd_tx.send(AppCommand::PrefetchTrack { video_id: next_id });
                    }
                    if let Some(seed) = s.take_autoplay_seed_if_needed() {
                        let _ = c.cmd_tx.send(AppCommand::LoadAutoplayRadio {
                            seed_video_id: seed,
                        });
                    }
                }
            }
            c.sync(&app);
        }
    });

    let weak = app.as_weak();
    let c = ctx.clone();
    app.on_shuffle_collection(move || {
        if let Some(app) = weak.upgrade() {
            {
                let mut s = c.state.borrow_mut();
                let tracks = s
                    .live_collection
                    .as_ref()
                    .map(|col| col.tracks.clone())
                    .unwrap_or_default();
                if !tracks.is_empty() {
                    let start = (std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH)
                        .map(|d| d.subsec_nanos() as usize)
                        .unwrap_or(0))
                        % tracks.len();
                    if let Some(first) = s.play_track_list(tracks, start) {
                        if !s.queue.is_shuffle() {
                            s.queue.toggle_shuffle();
                        }
                        if !s.preview_enabled {
                            let _ = c.cmd_tx.send(AppCommand::PlayTrack { track: first });
                            if let Some(next_id) = s.next_queue_video_id() {
                                let _ = c
                                    .cmd_tx
                                    .send(AppCommand::PrefetchTrack { video_id: next_id });
                            }
                        }
                    }
                }
            }
            c.sync(&app);
        }
    });

    let weak = app.as_weak();
    let c = ctx.clone();
    app.on_radio_collection(move || {
        if let Some(app) = weak.upgrade() {
            {
                let mut s = c.state.borrow_mut();
                if let Some(first_track) = s
                    .live_collection
                    .as_ref()
                    .and_then(|col| col.tracks.first().cloned())
                {
                    let seed = first_track.video_id.clone();
                    s.select_track(first_track.clone());
                    if !s.preview_enabled {
                        let _ = c.cmd_tx.send(AppCommand::PlayTrack { track: first_track });
                        let _ = c
                            .cmd_tx
                            .send(AppCommand::LoadAutoplayRadio { seed_video_id: seed });
                    }
                }
            }
            c.sync(&app);
        }
    });

    let weak = app.as_weak();
    let c = ctx.clone();
    app.on_rename_collection(move || {
        if let Some(app) = weak.upgrade() {
            let title_opt = {
                let mut s = c.state.borrow_mut();
                if let Some(col) = s.live_collection.as_ref()
                    && crate::ui::state::ShellState::is_deletable_playlist(&col.browse_id)
                    && s.is_authenticated
                    && !s.preview_enabled
                {
                    let title = col.title.clone();
                    s.rename_playlist_id = Some(col.browse_id.clone());
                    Some(title)
                } else {
                    None
                }
            };
            if let Some(title) = title_opt {
                app.set_rename_playlist_title(SharedString::from(title));
                c.sync(&app);
            }
        }
    });

    let weak = app.as_weak();
    let c = ctx.clone();
    app.on_delete_collection(move || {
        if let Some(app) = weak.upgrade() {
            {
                let mut s = c.state.borrow_mut();
                if let Some(col) = s.live_collection.as_ref()
                    && crate::ui::state::ShellState::is_deletable_playlist(&col.browse_id)
                    && s.is_authenticated
                    && !s.preview_enabled
                {
                    let pid = col.browse_id.clone();
                    let title = col.title.clone();
                    s.status_notice = format!("Deleting playlist \"{title}\"...");
                    let _ = c.cmd_tx.send(AppCommand::DeletePlaylist {
                        playlist_id: pid,
                        title,
                    });
                }
            }
            c.sync(&app);
        }
    });

    let weak = app.as_weak();
    let c = ctx.clone();
    app.on_collection_filter_edited(move |q| {
        if let Some(app) = weak.upgrade() {
            {
                let mut s = c.state.borrow_mut();
                s.collection_filter = q.to_string();
                s.collection_page = 1;
            }
            c.sync(&app);
        }
    });

    let weak = app.as_weak();
    let c = ctx.clone();
    app.on_play_collection_track(move |video_id| {
        if let Some(app) = weak.upgrade() {
            {
                let mut s = c.state.borrow_mut();
                if s.now_track
                    .as_ref()
                    .is_some_and(|t| t.video_id == video_id.as_str())
                    && s.stream_active
                {
                    s.is_playing = !s.is_playing;
                    if !s.preview_enabled {
                        let _ = c.cmd_tx.send(if s.is_playing {
                            AppCommand::AudioResume
                        } else {
                            AppCommand::AudioPause
                        });
                    }
                } else if let Some(col) = s.live_collection.clone()
                    && let Some(idx) = col
                        .tracks
                        .iter()
                        .position(|t| t.video_id == video_id.as_str())
                    && let Some(first) = s.play_track_list(col.tracks, idx)
                    && !s.preview_enabled
                {
                    let _ = c.cmd_tx.send(AppCommand::PlayTrack { track: first });
                    if let Some(next_id) = s.next_queue_video_id() {
                        let _ = c.cmd_tx.send(AppCommand::PrefetchTrack { video_id: next_id });
                    }
                    if let Some(seed) = s.take_autoplay_seed_if_needed() {
                        let _ = c.cmd_tx.send(AppCommand::LoadAutoplayRadio {
                            seed_video_id: seed,
                        });
                    }
                }
            }
            c.sync(&app);
        }
    });

    let weak = app.as_weak();
    let c = ctx.clone();
    app.on_collection_prev_page(move || {
        if let Some(app) = weak.upgrade() {
            {
                let mut s = c.state.borrow_mut();
                s.collection_page = s.collection_page.saturating_sub(1).max(1);
            }
            c.sync(&app);
        }
    });

    let weak = app.as_weak();
    let c = ctx.clone();
    app.on_collection_next_page(move || {
        if let Some(app) = weak.upgrade() {
            {
                let mut s = c.state.borrow_mut();
                s.collection_page = s.collection_page.saturating_add(1);
            }
            c.sync(&app);
        }
    });

    // Dedicated Artist Page actions
    let weak = app.as_weak();
    let c = ctx.clone();
    app.on_play_artist(move || {
        if let Some(app) = weak.upgrade() {
            {
                let mut s = c.state.borrow_mut();
                if let Some(art) = s.live_artist.clone() {
                    if !art.top_songs.is_empty() {
                        if let Some(first) = s.play_track_list(art.top_songs, 0)
                            && !s.preview_enabled
                        {
                            let _ = c.cmd_tx.send(AppCommand::PlayTrack { track: first });
                            if let Some(next_id) = s.next_queue_video_id() {
                                let _ = c
                                    .cmd_tx
                                    .send(AppCommand::PrefetchTrack { video_id: next_id });
                            }
                            if let Some(seed) = s.take_autoplay_seed_if_needed() {
                                let _ = c.cmd_tx.send(s.autoplay_command_for_seed(seed));
                            }
                        }
                    } else if let Some(pl) = art.shuffle_playlist_id.or(art.top_songs_browse_id) {
                        let _ = c.cmd_tx.send(AppCommand::PlayCollectionNow {
                            browse_id: pl,
                            shuffle: false,
                        });
                    }
                }
            }
            c.sync(&app);
        }
    });

    let weak = app.as_weak();
    let c = ctx.clone();
    app.on_shuffle_artist(move || {
        if let Some(app) = weak.upgrade() {
            {
                let mut s = c.state.borrow_mut();
                if let Some(art) = s.live_artist.clone() {
                    if !art.top_songs.is_empty() {
                        if !s.queue.is_shuffle() {
                            s.queue.toggle_shuffle();
                        }
                        if let Some(first) = s.play_track_list(art.top_songs, 0)
                            && !s.preview_enabled
                        {
                            let _ = c.cmd_tx.send(AppCommand::PlayTrack { track: first });
                            if let Some(next_id) = s.next_queue_video_id() {
                                let _ = c
                                    .cmd_tx
                                    .send(AppCommand::PrefetchTrack { video_id: next_id });
                            }
                            if let Some(seed) = s.take_autoplay_seed_if_needed() {
                                let _ = c.cmd_tx.send(s.autoplay_command_for_seed(seed));
                            }
                        }
                    } else if let Some(pl) = art.shuffle_playlist_id.or(art.top_songs_browse_id) {
                        let _ = c.cmd_tx.send(AppCommand::PlayCollectionNow {
                            browse_id: pl,
                            shuffle: true,
                        });
                    }
                }
            }
            c.sync(&app);
        }
    });

    let weak = app.as_weak();
    let c = ctx.clone();
    app.on_radio_artist(move || {
        if let Some(app) = weak.upgrade() {
            {
                let mut s = c.state.borrow_mut();
                if let Some(art) = s.live_artist.clone() {
                    if let Some(radio_pl) = art.radio_playlist_id {
                        let _ = c.cmd_tx.send(AppCommand::PlayCollectionNow {
                            browse_id: radio_pl,
                            shuffle: false,
                        });
                    } else if let Some(first_song) = art.top_songs.first().cloned() {
                        s.queue.play_single(first_song.clone());
                        s.select_track(first_song.clone());
                        let _ = c.cmd_tx.send(AppCommand::PlayTrack {
                            track: first_song.clone(),
                        });
                        let _ = c.cmd_tx.send(AppCommand::LoadAutoplayRadio {
                            seed_video_id: first_song.video_id,
                        });
                    }
                }
            }
            c.sync(&app);
        }
    });

    let weak = app.as_weak();
    let c = ctx.clone();
    app.on_toggle_artist_subscribe(move || {
        if let Some(app) = weak.upgrade() {
            {
                let mut s = c.state.borrow_mut();
                if let Some(art) = s.live_artist.as_mut() {
                    let next = !art.subscribed;
                    let channel_id = art.channel_id.clone();
                    art.subscribed = next;
                    let _ = c.cmd_tx.send(AppCommand::SetArtistSubscribed {
                        channel_id,
                        subscribe: next,
                    });
                }
            }
            c.sync(&app);
        }
    });

    let weak = app.as_weak();
    let c = ctx.clone();
    app.on_open_artist_latest_release(move || {
        if let Some(app) = weak.upgrade() {
            let latest_id = {
                let s = c.state.borrow();
                s.live_artist
                    .as_ref()
                    .and_then(|a| a.latest_release.as_ref())
                    .map(|c| c.id.clone())
            };
            if let Some(browse_id) = latest_id {
                {
                    let mut s = c.state.borrow_mut();
                    s.collection_browse_id = browse_id.clone();
                    s.collection_state = "loading".to_string();
                    s.collection_error.clear();
                    s.collection_filter.clear();
                    s.collection_page = 1;
                    s.live_collection = None;
                    s.history.navigate("collection");
                    let _ = c.cmd_tx.send(AppCommand::OpenCollection { browse_id });
                }
                c.sync(&app);
            }
        }
    });

    let weak = app.as_weak();
    let c = ctx.clone();
    app.on_play_artist_latest_release(move || {
        if let Some(app) = weak.upgrade() {
            let latest_id = {
                let s = c.state.borrow();
                s.live_artist
                    .as_ref()
                    .and_then(|a| a.latest_release.as_ref())
                    .map(|c| c.id.clone())
            };
            if let Some(browse_id) = latest_id {
                let _ = c.cmd_tx.send(AppCommand::PlayCollectionNow {
                    browse_id,
                    shuffle: false,
                });
                c.sync(&app);
            }
        }
    });

    let weak = app.as_weak();
    let c = ctx.clone();
    app.on_toggle_artist_expand_songs(move || {
        if let Some(app) = weak.upgrade() {
            {
                let mut s = c.state.borrow_mut();
                s.artist_top_songs_expanded = !s.artist_top_songs_expanded;
            }
            c.sync(&app);
        }
    });

    let weak = app.as_weak();
    let c = ctx.clone();
    app.on_open_all_artist_songs(move || {
        if let Some(app) = weak.upgrade() {
            let browse_id = {
                let s = c.state.borrow();
                s.live_artist
                    .as_ref()
                    .and_then(|a| a.top_songs_browse_id.clone())
            };
            if let Some(browse_id) = browse_id {
                {
                    let mut s = c.state.borrow_mut();
                    s.collection_browse_id = browse_id.clone();
                    s.collection_state = "loading".to_string();
                    s.collection_error.clear();
                    s.collection_filter.clear();
                    s.collection_page = 1;
                    s.live_collection = None;
                    s.history.navigate("collection");
                    let _ = c.cmd_tx.send(AppCommand::OpenCollection { browse_id });
                }
                c.sync(&app);
            }
        }
    });

    let weak = app.as_weak();
    let c = ctx.clone();
    app.on_artist_shelf_scrolled(move |idx, px| {
        if let Some(app) = weak.upgrade()
            && let Ok(slot) = usize::try_from(idx)
        {
            let should_sync = {
                let mut s = c.state.borrow_mut();
                let next = px.max(0.0);
                let prev = s
                    .artist_shelf_scroll_px
                    .get(&slot)
                    .copied()
                    .unwrap_or(0.0);
                if (next - prev).abs() >= 140.0 || (next < 2.0 && prev >= 140.0) {
                    s.artist_shelf_scroll_px.insert(slot, next);
                    true
                } else {
                    false
                }
            };
            if should_sync {
                c.sync(&app);
            }
        }
    });

    let weak = app.as_weak();
    let c = ctx.clone();
    app.on_open_now_artist(move || {
        if let Some(app) = weak.upgrade() {
            let artist_name = {
                let s = c.state.borrow();
                s.now_track
                    .as_ref()
                    .and_then(|t| t.artists.first().cloned())
                    .filter(|a| !a.trim().is_empty())
            };
            if let Some(name) = artist_name {
                {
                    let mut s = c.state.borrow_mut();
                    s.start_loading_artist(String::new());
                    let _ = c.cmd_tx.send(AppCommand::OpenArtistByName { name });
                }
                c.sync(&app);
            }
        }
    });

    let weak = app.as_weak();
    let c = ctx.clone();
    app.on_refresh_collection_suggestions(move || {
        if let Some(app) = weak.upgrade() {
            {
                let mut s = c.state.borrow_mut();
                if let Some(col) = s.live_collection.clone()
                    && !s.preview_enabled
                {
                    let (seed_ids, exclude_ids) = s.playlist_suggestion_seeds(&col);
                    if !seed_ids.is_empty() {
                        s.collection_suggestions_loading = true;
                        let _ = c.cmd_tx.send(AppCommand::LoadCollectionSuggestions {
                            browse_id: col.browse_id,
                            seed_ids,
                            exclude_ids,
                        });
                    }
                }
            }
            c.sync(&app);
        }
    });

    let weak = app.as_weak();
    let c = ctx.clone();
    app.on_add_suggested_track(move |video_id| {
        if let Some(app) = weak.upgrade() {
            {
                let mut s = c.state.borrow_mut();
                let vid = video_id.as_str();
                if s.is_authenticated
                    && !s.preview_enabled
                    && let Some(pos) = s
                        .live_collection_suggestions
                        .iter()
                        .position(|t| t.video_id == vid)
                {
                    let track = s.live_collection_suggestions.remove(pos);
                    if let Some(col) = s.live_collection.as_mut() {
                        let pl_id = col.browse_id.clone();
                        let pl_title = col.title.clone();
                        let track_title = track.title.clone();
                        if !col.tracks.iter().any(|t| t.video_id == track.video_id) {
                            col.tracks.push(track.clone());
                        }
                        s.status_notice = format!("Adding \"{track_title}\" to {pl_title}...");
                        let _ = c.cmd_tx.send(AppCommand::AddTrackToPlaylist {
                            playlist_id: pl_id,
                            playlist_title: pl_title,
                            video_id: track.video_id,
                            track_title,
                        });
                    }
                    // Auto-top-up fresh suggestions when only 1 suggestion remains.
                    if s.live_collection_suggestions.len() <= 1
                        && !s.collection_suggestions_loading
                        && let Some(col) = s.live_collection.clone()
                    {
                        let (seed_ids, exclude_ids) = s.playlist_suggestion_seeds(&col);
                        if !seed_ids.is_empty() {
                            s.collection_suggestions_loading = true;
                            let _ = c.cmd_tx.send(AppCommand::LoadCollectionSuggestions {
                                browse_id: col.browse_id,
                                seed_ids,
                                exclude_ids,
                            });
                        }
                    }
                }
            }
            c.sync(&app);
        }
    });

    // --- Cat-Themed Track Context Menu callbacks ---
    let weak = app.as_weak();
    let c = ctx.clone();
    app.on_open_track_menu(move |id| {
        if let Some(app) = weak.upgrade() {
            {
                let mut s = c.state.borrow_mut();
                s.playlist_menu_id = None;
                s.track_menu_track = s.find_track(id.as_str());
            }
            app.set_track_menu_playlists_expanded(false);
            app.set_track_menu_creating_playlist(false);
            app.set_track_menu_new_playlist_title(SharedString::from(""));
            c.sync(&app);
        }
    });

    let weak = app.as_weak();
    let c = ctx.clone();
    app.on_close_track_menu(move || {
        if let Some(app) = weak.upgrade() {
            {
                c.state.borrow_mut().track_menu_track = None;
            }
            app.set_track_menu_playlists_expanded(false);
            app.set_track_menu_creating_playlist(false);
            c.sync(&app);
        }
    });

    let weak = app.as_weak();
    let c = ctx.clone();
    app.on_menu_toggle_dislike(move || {
        if let Some(app) = weak.upgrade() {
            {
                let mut s = c.state.borrow_mut();
                if let Some(track) = s.track_menu_track.take() {
                    let key = track.video_id.clone();
                    let disliked = if s.disliked_ids.remove(&key) {
                        s.config.disliked_track_ids.retain(|id| id != &key);
                        false
                    } else {
                        s.disliked_ids.insert(key.clone());
                        if !s.config.disliked_track_ids.contains(&key) {
                            s.config.disliked_track_ids.push(key.clone());
                        }
                        if s.liked_ids.remove(&key) {
                            s.live_liked_tracks.retain(|t| t.video_id != key);
                        }
                        true
                    };
                    let _ = c.cmd_tx.send(AppCommand::UpdateConfig(Box::new(s.config.clone())));
                    if s.is_authenticated && !s.preview_enabled {
                        let _ = c.cmd_tx.send(AppCommand::SetTrackDisliked {
                            video_id: key,
                            disliked,
                        });
                    }
                    s.status_notice = if disliked {
                        format!("Disliked \"{}\".", track.title)
                    } else {
                        format!("Removed dislike from \"{}\".", track.title)
                    };
                }
            }
            c.sync(&app);
        }
    });

    let weak = app.as_weak();
    let c = ctx.clone();
    app.on_menu_hide_song(move || {
        if let Some(app) = weak.upgrade() {
            {
                let mut s = c.state.borrow_mut();
                if let Some(track) = s.track_menu_track.take() {
                    let key = track.video_id.clone();
                    if s.hidden_track_ids.insert(key.clone()) {
                        s.config.hidden_track_ids.push(key);
                        let _ = c.cmd_tx.send(AppCommand::UpdateConfig(Box::new(s.config.clone())));
                    }
                    s.status_notice = format!("Hidden \"{}\" from recommendations.", track.title);
                }
            }
            c.sync(&app);
        }
    });

    let weak = app.as_weak();
    let c = ctx.clone();
    app.on_menu_go_to_artist(move || {
        if let Some(app) = weak.upgrade() {
            let artist_name = {
                let mut s = c.state.borrow_mut();
                s.track_menu_track
                    .take()
                    .and_then(|t| t.artists.first().cloned())
                    .filter(|a| !a.trim().is_empty())
            };
            if let Some(name) = artist_name {
                {
                    let mut s = c.state.borrow_mut();
                    s.start_loading_artist(String::new());
                    let _ = c.cmd_tx.send(AppCommand::OpenArtistByName { name });
                }
            }
            c.sync(&app);
        }
    });

    let weak = app.as_weak();
    let c = ctx.clone();
    app.on_menu_hide_artist(move || {
        if let Some(app) = weak.upgrade() {
            {
                let mut s = c.state.borrow_mut();
                if let Some(track) = s.track_menu_track.take()
                    && let Some(artist) = track.artists.first().cloned()
                {
                    let norm = artist.trim().to_ascii_lowercase();
                    if !norm.is_empty() && s.hidden_artists.insert(norm) {
                        s.config.hidden_artists.push(artist.clone());
                        let _ = c.cmd_tx.send(AppCommand::UpdateConfig(Box::new(s.config.clone())));
                    }
                    s.status_notice = format!("Hidden artist \"{artist}\" from recommendations.");
                }
            }
            c.sync(&app);
        }
    });

    let weak = app.as_weak();
    let c = ctx.clone();
    app.on_menu_copy_track_link(move || {
        if let Some(app) = weak.upgrade() {
            {
                let mut s = c.state.borrow_mut();
                if let Some(track) = s.track_menu_track.take() {
                    let url = format!("https://music.youtube.com/watch?v={}", track.video_id);
                    let _ = c.cmd_tx.send(AppCommand::CopyToClipboard {
                        text: url,
                        label: "song link".to_string(),
                    });
                }
            }
            c.sync(&app);
        }
    });

    let weak = app.as_weak();
    let c = ctx.clone();
    app.on_menu_create_playlist_and_add(move |title| {
        if let Some(app) = weak.upgrade() {
            let clean = title.trim().to_string();
            if clean.is_empty() {
                return;
            }
            {
                let mut s = c.state.borrow_mut();
                if let Some(track) = s.track_menu_track.take()
                    && s.is_authenticated
                    && !s.preview_enabled
                {
                    s.status_notice = format!("Creating playlist \"{clean}\"...");
                    let _ = c.cmd_tx.send(AppCommand::CreatePlaylistWithTrack {
                        title: clean,
                        video_id: track.video_id,
                        track_title: track.title,
                        thumbnail_url: track.thumbnail_url,
                    });
                }
            }
            app.set_track_menu_playlists_expanded(false);
            app.set_track_menu_creating_playlist(false);
            app.set_track_menu_new_playlist_title(SharedString::from(""));
            c.sync(&app);
        }
    });

    let weak = app.as_weak();
    let c = ctx.clone();
    app.on_menu_remove_from_playlist(move || {
        if let Some(app) = weak.upgrade() {
            {
                let mut s = c.state.borrow_mut();
                if let Some(track) = s.track_menu_track.take()
                    && let Some(col) = s.live_collection.as_mut()
                    && col.is_editable
                    && let Some(set_id) = col.set_video_ids.remove(&track.video_id)
                {
                    let pl_id = col.browse_id.clone();
                    col.tracks.retain(|t| t.video_id != track.video_id);
                    s.status_notice = format!("Removing \"{}\" from playlist...", track.title);
                    let _ = c.cmd_tx.send(AppCommand::RemoveTrackFromPlaylist {
                        playlist_id: pl_id,
                        video_id: track.video_id,
                        set_video_id: set_id,
                        track_title: track.title,
                    });
                }
            }
            c.sync(&app);
        }
    });

    // --- Cursor-Anchored Playlist Context Menu callbacks ---
    let weak = app.as_weak();
    let c = ctx.clone();
    app.on_open_playlist_menu(move |pl_id| {
        if let Some(app) = weak.upgrade() {
            {
                let mut s = c.state.borrow_mut();
                s.track_menu_track = None;
                s.playlist_menu_id = Some(pl_id.to_string());
            }
            c.sync(&app);
        }
    });

    let weak = app.as_weak();
    let c = ctx.clone();
    app.on_close_playlist_menu(move || {
        if let Some(app) = weak.upgrade() {
            {
                c.state.borrow_mut().playlist_menu_id = None;
            }
            c.sync(&app);
        }
    });

    let weak = app.as_weak();
    let c = ctx.clone();
    app.on_playlist_menu_play(move || {
        if let Some(app) = weak.upgrade() {
            {
                let mut s = c.state.borrow_mut();
                if let Some(pid) = s.playlist_menu_id.take()
                    && !s.preview_enabled
                {
                    s.status_notice = "Starting playlist...".to_string();
                    let _ = c.cmd_tx.send(AppCommand::PlayCollectionNow {
                        browse_id: pid,
                        shuffle: false,
                    });
                }
            }
            c.sync(&app);
        }
    });

    let weak = app.as_weak();
    let c = ctx.clone();
    app.on_playlist_menu_shuffle(move || {
        if let Some(app) = weak.upgrade() {
            {
                let mut s = c.state.borrow_mut();
                if let Some(pid) = s.playlist_menu_id.take()
                    && !s.preview_enabled
                {
                    s.status_notice = "Shuffling playlist...".to_string();
                    let _ = c.cmd_tx.send(AppCommand::PlayCollectionNow {
                        browse_id: pid,
                        shuffle: true,
                    });
                }
            }
            c.sync(&app);
        }
    });

    let weak = app.as_weak();
    let c = ctx.clone();
    app.on_playlist_menu_play_next(move || {
        if let Some(app) = weak.upgrade() {
            {
                let mut s = c.state.borrow_mut();
                if let Some(pid) = s.playlist_menu_id.take()
                    && !s.preview_enabled
                {
                    s.status_notice = "Queueing playlist next...".to_string();
                    let _ = c.cmd_tx.send(AppCommand::QueueCollection {
                        browse_id: pid,
                        play_next: true,
                    });
                }
            }
            c.sync(&app);
        }
    });

    let weak = app.as_weak();
    let c = ctx.clone();
    app.on_playlist_menu_add_to_queue(move || {
        if let Some(app) = weak.upgrade() {
            {
                let mut s = c.state.borrow_mut();
                if let Some(pid) = s.playlist_menu_id.take()
                    && !s.preview_enabled
                {
                    s.status_notice = "Adding playlist to queue...".to_string();
                    let _ = c.cmd_tx.send(AppCommand::QueueCollection {
                        browse_id: pid,
                        play_next: false,
                    });
                }
            }
            c.sync(&app);
        }
    });

    let weak = app.as_weak();
    let c = ctx.clone();
    app.on_playlist_menu_toggle_pin(move || {
        if let Some(app) = weak.upgrade() {
            {
                let mut s = c.state.borrow_mut();
                if let Some(pid) = s.playlist_menu_id.take() {
                    let bare = crate::ui::state::ShellState::strip_vl(&pid).to_string();
                    let pinned = if s.is_playlist_pinned(&pid) {
                        s.config
                            .pinned_playlist_ids
                            .retain(|p| crate::ui::state::ShellState::strip_vl(p) != bare);
                        false
                    } else {
                        s.config.pinned_playlist_ids.push(pid);
                        true
                    };
                    let _ = c.cmd_tx.send(AppCommand::UpdateConfig(Box::new(s.config.clone())));
                    s.status_notice = if pinned {
                        "Pinned playlist to top of sidebar.".to_string()
                    } else {
                        "Unpinned playlist.".to_string()
                    };
                }
            }
            c.sync(&app);
        }
    });

    let weak = app.as_weak();
    let c = ctx.clone();
    app.on_playlist_menu_toggle_hide(move || {
        if let Some(app) = weak.upgrade() {
            {
                let mut s = c.state.borrow_mut();
                if let Some(pid) = s.playlist_menu_id.take() {
                    let bare = crate::ui::state::ShellState::strip_vl(&pid).to_string();
                    let hidden = if s.is_playlist_hidden(&pid) {
                        s.config
                            .hidden_sidebar_playlist_ids
                            .retain(|p| crate::ui::state::ShellState::strip_vl(p) != bare);
                        false
                    } else {
                        s.config.hidden_sidebar_playlist_ids.push(pid);
                        true
                    };
                    let _ = c.cmd_tx.send(AppCommand::UpdateConfig(Box::new(s.config.clone())));
                    s.status_notice = if hidden {
                        "Hidden playlist from sidebar.".to_string()
                    } else {
                        "Restored playlist to sidebar.".to_string()
                    };
                }
            }
            c.sync(&app);
        }
    });

    let weak = app.as_weak();
    let c = ctx.clone();
    app.on_playlist_menu_open_page(move || {
        if let Some(app) = weak.upgrade() {
            {
                let mut s = c.state.borrow_mut();
                if let Some(pid) = s.playlist_menu_id.take()
                    && !s.preview_enabled
                {
                    s.collection_browse_id = pid.clone();
                    s.collection_state = "loading".to_string();
                    s.collection_error.clear();
                    s.collection_filter.clear();
                    s.collection_page = 1;
                    s.live_collection = None;
                    s.history.navigate("collection");
                    let _ = c
                        .cmd_tx
                        .send(AppCommand::OpenCollection { browse_id: pid });
                }
            }
            c.sync(&app);
        }
    });

    let weak = app.as_weak();
    let c = ctx.clone();
    app.on_playlist_menu_rename(move || {
        if let Some(app) = weak.upgrade() {
            let title_opt = {
                let mut s = c.state.borrow_mut();
                if let Some(pid) = s.playlist_menu_id.take()
                    && crate::ui::state::ShellState::is_deletable_playlist(&pid)
                    && s.is_authenticated
                    && !s.preview_enabled
                {
                    let bare = crate::ui::state::ShellState::strip_vl(&pid);
                    let title = s
                        .live_library_playlists
                        .iter()
                        .find(|p| crate::ui::state::ShellState::strip_vl(&p.id) == bare)
                        .map(|p| p.title.clone())
                        .unwrap_or_default();
                    s.rename_playlist_id = Some(pid);
                    Some(title)
                } else {
                    None
                }
            };
            if let Some(title) = title_opt {
                app.set_rename_playlist_title(SharedString::from(title));
            }
            c.sync(&app);
        }
    });

    let weak = app.as_weak();
    let c = ctx.clone();
    app.on_confirm_rename_playlist(move |new_name| {
        if let Some(app) = weak.upgrade() {
            let trimmed = new_name.trim().to_string();
            {
                let mut s = c.state.borrow_mut();
                if let Some(pid) = s.rename_playlist_id.take()
                    && !trimmed.is_empty()
                    && s.is_authenticated
                    && !s.preview_enabled
                {
                    s.status_notice = format!("Renaming playlist to \"{trimmed}\"...");
                    let _ = c.cmd_tx.send(AppCommand::RenamePlaylist {
                        playlist_id: pid,
                        new_title: trimmed,
                    });
                }
            }
            c.sync(&app);
        }
    });

    let weak = app.as_weak();
    let c = ctx.clone();
    app.on_close_rename_playlist(move || {
        if let Some(app) = weak.upgrade() {
            c.state.borrow_mut().rename_playlist_id = None;
            c.sync(&app);
        }
    });

    let weak = app.as_weak();
    let c = ctx.clone();
    app.on_playlist_menu_change_photo(move || {
        if let Some(app) = weak.upgrade() {
            let pid = c.state.borrow_mut().playlist_menu_id.take();
            if let Some(playlist_id) = pid {
                let _ = c
                    .cmd_tx
                    .send(AppCommand::PickPlaylistCover { playlist_id });
            }
            c.sync(&app);
        }
    });

    let weak = app.as_weak();
    let c = ctx.clone();
    app.on_playlist_menu_copy_link(move || {
        if let Some(app) = weak.upgrade() {
            {
                let mut s = c.state.borrow_mut();
                if let Some(pid) = s.playlist_menu_id.take() {
                    let bare = pid.strip_prefix("VL").unwrap_or(&pid);
                    let url = format!("https://music.youtube.com/playlist?list={bare}");
                    let _ = c.cmd_tx.send(AppCommand::CopyToClipboard {
                        text: url,
                        label: "playlist link".to_string(),
                    });
                }
            }
            c.sync(&app);
        }
    });

    let weak = app.as_weak();
    let c = ctx.clone();
    app.on_playlist_menu_delete(move || {
        if let Some(app) = weak.upgrade() {
            {
                let mut s = c.state.borrow_mut();
                if let Some(pid) = s.playlist_menu_id.take()
                    && crate::ui::state::ShellState::is_deletable_playlist(&pid)
                    && s.is_authenticated
                    && !s.preview_enabled
                {
                    let title = s
                        .live_library_playlists
                        .iter()
                        .find(|p| p.id == pid)
                        .map(|p| p.title.clone())
                        .unwrap_or_else(|| "Playlist".to_string());
                    s.status_notice = format!("Deleting playlist \"{title}\"...");
                    let _ = c.cmd_tx.send(AppCommand::DeletePlaylist {
                        playlist_id: pid,
                        title,
                    });
                }
            }
            c.sync(&app);
        }
    });

    let weak = app.as_weak();
    let c = ctx.clone();
    app.on_menu_play_next(move || {
        if let Some(app) = weak.upgrade() {
            {
                let mut s = c.state.borrow_mut();
                if let Some(track) = s.track_menu_track.take() {
                    let was_empty = s.queue.items().is_empty();
                    let title = track.title.clone();
                    s.queue.play_next(track.clone());
                    if was_empty {
                        s.select_track(track.clone());
                        if !s.preview_enabled {
                            let _ = c.cmd_tx.send(AppCommand::PlayTrack { track });
                        }
                    } else {
                        s.status_notice = format!("Playing \"{title}\" next.");
                        if let Some(next_id) = s.next_queue_video_id() {
                            let _ = c.cmd_tx.send(AppCommand::PrefetchTrack { video_id: next_id });
                        }
                    }
                }
            }
            c.sync(&app);
        }
    });

    let weak = app.as_weak();
    let c = ctx.clone();
    app.on_menu_add_to_queue(move || {
        if let Some(app) = weak.upgrade() {
            {
                let mut s = c.state.borrow_mut();
                if let Some(track) = s.track_menu_track.take() {
                    let was_empty = s.queue.items().is_empty();
                    let title = track.title.clone();
                    s.queue.add_to_end(track.clone());
                    if was_empty {
                        s.select_track(track.clone());
                        if !s.preview_enabled {
                            let _ = c.cmd_tx.send(AppCommand::PlayTrack { track });
                        }
                    } else {
                        s.status_notice = format!("Added \"{title}\" to queue.");
                    }
                }
            }
            c.sync(&app);
        }
    });

    let weak = app.as_weak();
    let c = ctx.clone();
    app.on_menu_toggle_like(move || {
        if let Some(app) = weak.upgrade() {
            {
                let mut s = c.state.borrow_mut();
                if let Some(track) = s.track_menu_track.take() {
                    let key = track.video_id.clone();
                    let liked = if s.liked_ids.remove(&key) {
                        s.live_liked_tracks.retain(|t| t.video_id != key);
                        false
                    } else {
                        s.liked_ids.insert(key.clone());
                        if !s.live_liked_tracks.iter().any(|t| t.video_id == key) {
                            s.live_liked_tracks.insert(0, track);
                        }
                        true
                    };
                    if s.is_authenticated && !s.preview_enabled {
                        let _ = c.cmd_tx.send(AppCommand::SetTrackLiked {
                            video_id: key,
                            liked,
                        });
                    }
                }
            }
            c.sync(&app);
        }
    });

    let weak = app.as_weak();
    let c = ctx.clone();
    app.on_menu_toggle_download(move || {
        if let Some(app) = weak.upgrade() {
            {
                let mut s = c.state.borrow_mut();
                if let Some(track) = s.track_menu_track.take()
                    && !s.preview_enabled
                {
                    if s.downloaded_ids.contains(&track.video_id) {
                        let _ = c.cmd_tx.send(AppCommand::RemoveDownload {
                            video_id: track.video_id,
                        });
                    } else {
                        s.download_status = format!("Queued offline download: {}...", track.title);
                        s.status_notice = s.download_status.clone();
                        let _ = c.cmd_tx.send(AppCommand::DownloadTrack { track });
                    }
                }
            }
            c.sync(&app);
        }
    });

    let weak = app.as_weak();
    let c = ctx.clone();
    app.on_menu_add_to_playlist(move |pl_id| {
        if let Some(app) = weak.upgrade() {
            {
                let mut s = c.state.borrow_mut();
                if let Some(track) = s.track_menu_track.take()
                    && s.is_authenticated
                    && !s.preview_enabled
                {
                    let pl_title = s
                        .live_library_playlists
                        .iter()
                        .find(|p| p.id == pl_id.as_str())
                        .map(|p| p.title.clone())
                        .unwrap_or_else(|| "playlist".to_string());
                    s.status_notice = format!("Adding \"{}\" to {pl_title}...", track.title);
                    let _ = c.cmd_tx.send(AppCommand::AddTrackToPlaylist {
                        playlist_id: pl_id.to_string(),
                        playlist_title: pl_title,
                        video_id: track.video_id,
                        track_title: track.title,
                    });
                }
            }
            c.sync(&app);
        }
    });

    let weak = app.as_weak();
    let c = ctx.clone();
    app.on_toggle_play_pause(move || {
        if let Some(app) = weak.upgrade() {
            let changed = {
                let mut s = c.state.borrow_mut();
                if let Some(track) = s.now_track.clone() {
                    s.is_playing = !s.is_playing;
                    if !s.preview_enabled {
                        if s.is_playing {
                            if s.stream_active {
                                let _ = c.cmd_tx.send(AppCommand::AudioResume);
                            } else {
                                s.stream_active = true;
                                s.set_buffering(true);
                                s.status_notice.clear();
                                let start_at_secs = s.elapsed_secs as f32;
                                if start_at_secs > 1.0 {
                                    s.seek_hold_until = Some(
                                        std::time::Instant::now()
                                            + std::time::Duration::from_millis(900),
                                    );
                                }
                                let _ = c.cmd_tx.send(AppCommand::PlayTrackAt {
                                    track,
                                    start_at_secs,
                                });
                                if let Some(next_id) = s.next_queue_video_id() {
                                    let _ = c
                                        .cmd_tx
                                        .send(AppCommand::PrefetchTrack { video_id: next_id });
                                }
                                if let Some(seed) = s.take_autoplay_seed_if_needed() {
                                    let _ = c.cmd_tx.send(AppCommand::LoadAutoplayRadio {
                                        seed_video_id: seed,
                                    });
                                }
                            }
                        } else {
                            let _ = c.cmd_tx.send(AppCommand::AudioPause);
                        }
                    }
                    true
                } else {
                    false
                }
            };
            if changed {
                c.sync(&app);
            }
        }
    });

    let weak = app.as_weak();
    let c = ctx.clone();
    app.on_prev_track(move || {
        if let Some(app) = weak.upgrade() {
            {
                let mut s = c.state.borrow_mut();
                if let Some(track) = s.step_queue(-1)
                    && !s.preview_enabled
                {
                    let _ = c.cmd_tx.send(AppCommand::PlayTrack { track });
                }
            }
            c.sync(&app);
        }
    });

    let weak = app.as_weak();
    let c = ctx.clone();
    app.on_next_track(move || {
        if let Some(app) = weak.upgrade() {
            {
                let mut s = c.state.borrow_mut();
                if let Some(track) = s.step_queue(1)
                    && !s.preview_enabled
                {
                    let _ = c.cmd_tx.send(AppCommand::PlayTrack { track });
                    if let Some(next_id) = s.next_queue_video_id() {
                        let _ = c.cmd_tx.send(AppCommand::PrefetchTrack { video_id: next_id });
                    }
                    if let Some(seed) = s.take_autoplay_seed_if_needed() {
                        let _ = c.cmd_tx.send(AppCommand::LoadAutoplayRadio {
                            seed_video_id: seed,
                        });
                    }
                }
            }
            c.sync(&app);
        }
    });

    let weak = app.as_weak();
    let c = ctx.clone();
    app.on_toggle_shuffle(move || {
        if let Some(app) = weak.upgrade() {
            {
                let mut s = c.state.borrow_mut();
                s.queue.toggle_shuffle();
                if !s.preview_enabled
                    && let Some(next_id) = s.next_queue_video_id()
                {
                    let _ = c.cmd_tx.send(AppCommand::PrefetchTrack { video_id: next_id });
                }
            }
            c.sync(&app);
        }
    });

    let weak = app.as_weak();
    let c = ctx.clone();
    app.on_cycle_repeat(move || {
        if let Some(app) = weak.upgrade() {
            c.state.borrow_mut().queue.cycle_repeat();
            c.sync(&app);
        }
    });

    let weak = app.as_weak();
    let c = ctx.clone();
    app.on_remove_queue_item(move |id| {
        if let Some(app) = weak.upgrade() {
            let removed = {
                let mut s = c.state.borrow_mut();
                if s.queue.remove_by_id(id.as_str()) {
                    if let Some(seed) = s.take_autoplay_seed_if_needed() {
                        let _ = c.cmd_tx.send(AppCommand::LoadAutoplayRadio {
                            seed_video_id: seed,
                        });
                    }
                    true
                } else {
                    false
                }
            };
            if removed {
                c.sync(&app);
            }
        }
    });

    let weak = app.as_weak();
    let c = ctx.clone();
    app.on_clear_upcoming_queue(move || {
        if let Some(app) = weak.upgrade() {
            {
                let mut s = c.state.borrow_mut();
                s.queue.clear_upcoming();
                s.queue_page = 1;
                s.autoplay_inflight_seed = None;
                s.queue_vibe = crate::core::queue::RadioVibe::Normal;
                s.vibe_steering = false;
            }
            c.sync(&app);
        }
    });

    let weak = app.as_weak();
    let c = ctx.clone();
    app.on_steer_vibe(move |vibe_raw| {
        if let Some(app) = weak.upgrade() {
            let next_vibe = crate::core::queue::RadioVibe::from_str_lossy(&vibe_raw);
            let cmd = {
                let mut s = c.state.borrow_mut();
                s.queue_vibe = next_vibe;
                if s.preview_enabled {
                    s.vibe_steering = false;
                    None
                } else if let Some(track) = s.now_track.clone() {
                    s.vibe_steering = true;
                    s.autoplay_inflight_seed = Some(track.video_id.clone());
                    Some(AppCommand::SteerAutoplayVibe {
                        seed_video_id: track.video_id,
                        seed_title: track.title,
                        seed_artist: track.artists.join(" "),
                        vibe: next_vibe.as_str().to_string(),
                        replace_upcoming: true,
                    })
                } else {
                    s.vibe_steering = false;
                    None
                }
            };
            if let Some(cmd) = cmd {
                let _ = c.cmd_tx.send(cmd);
            }
            c.sync(&app);
        }
    });

    let weak = app.as_weak();
    let c = ctx.clone();
    app.on_queue_prev_page(move || {
        if let Some(app) = weak.upgrade() {
            {
                let mut s = c.state.borrow_mut();
                s.queue_page = s.queue_page.saturating_sub(1).max(1);
            }
            c.sync(&app);
        }
    });

    let weak = app.as_weak();
    let c = ctx.clone();
    app.on_queue_next_page(move || {
        if let Some(app) = weak.upgrade() {
            {
                let mut s = c.state.borrow_mut();
                s.queue_page = s.queue_page.saturating_add(1);
            }
            c.sync(&app);
        }
    });

    let weak = app.as_weak();
    let c = ctx.clone();
    app.on_seek_by_secs(move |delta| {
        if let Some(app) = weak.upgrade() {
            let updated = {
                let mut s = c.state.borrow_mut();
                let dur = s
                    .live_duration_secs
                    .or_else(|| s.now_track.as_ref().and_then(|t| t.duration_secs));
                if let Some(dur) = dur.filter(|&d| d > 0) {
                    let target_secs = (i64::from(s.elapsed_secs) + i64::from(delta))
                        .clamp(0, i64::from(dur)) as u32;
                    let r = (target_secs as f32 / dur as f32).clamp(0.0, 1.0);
                    s.progress_ratio = r;
                    s.elapsed_secs = target_secs;
                    s.elapsed_ms = u64::from(target_secs) * 1000;
                    s.seek_hold_until =
                        Some(std::time::Instant::now() + std::time::Duration::from_millis(900));
                    if !s.preview_enabled {
                        let _ = c.cmd_tx.send(AppCommand::AudioSeek(r));
                    }
                    true
                } else {
                    false
                }
            };
            if updated {
                c.sync(&app);
            }
        }
    });

    let weak = app.as_weak();
    let c = ctx.clone();
    app.on_seek_to(move |ratio| {
        if let Some(app) = weak.upgrade() {
            let updated = {
                let mut s = c.state.borrow_mut();
                if s.now_track.is_some() {
                    let r = ratio.clamp(0.0, 1.0);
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
                        let _ = c.cmd_tx.send(AppCommand::AudioSeek(r));
                    }
                    true
                } else {
                    false
                }
            };
            if updated {
                c.sync(&app);
            }
        }
    });

    let weak = app.as_weak();
    let c = ctx.clone();
    app.on_preview_volume(move |ratio| {
        if let Some(app) = weak.upgrade() {
            let (vol, muted) = {
                let mut s = c.state.borrow_mut();
                s.config.volume = ratio.clamp(0.0, 1.0);
                s.muted = s.config.volume <= 0.001;
                let _ = c.cmd_tx.send(AppCommand::AudioVolume {
                    volume: s.config.volume,
                    muted: s.muted,
                });
                (s.config.volume, s.muted)
            };
            app.set_volume_ratio(vol);
            app.set_muted(muted);
        }
    });

    let weak = app.as_weak();
    let c = ctx.clone();
    app.on_set_volume(move |ratio| {
        if let Some(app) = weak.upgrade() {
            let (vol, muted) = {
                let mut s = c.state.borrow_mut();
                s.config.volume = ratio.clamp(0.0, 1.0);
                s.muted = s.config.volume <= 0.001;
                let _ = c.cmd_tx.send(AppCommand::AudioVolume {
                    volume: s.config.volume,
                    muted: s.muted,
                });
                let _ = c.cmd_tx.send(AppCommand::UpdateConfig(Box::new(s.config.clone())));
                (s.config.volume, s.muted)
            };
            app.set_volume_ratio(vol);
            app.set_muted(muted);
        }
    });

    let weak = app.as_weak();
    let c = ctx.clone();
    app.on_toggle_mute(move || {
        if let Some(app) = weak.upgrade() {
            {
                let mut s = c.state.borrow_mut();
                s.muted = !s.muted;
                let _ = c.cmd_tx.send(AppCommand::AudioVolume {
                    volume: s.config.volume,
                    muted: s.muted,
                });
            }
            c.sync(&app);
        }
    });

    let weak = app.as_weak();
    let c = ctx.clone();
    app.on_select_lyric_line(move |line_id| {
        if let Some(app) = weak.upgrade() {
            let updated = {
                let mut s = c.state.borrow_mut();
                let duration = s
                    .live_duration_secs
                    .or_else(|| s.now_track.as_ref().and_then(|t| t.duration_secs));
                let target_ms = match &s.lyrics_state {
                    LyricsState::Synced { lines, .. } => usize::try_from(line_id)
                        .ok()
                        .and_then(|idx| lines.get(idx))
                        .and_then(|l| l.timestamp_ms),
                    _ => None,
                };
                if let (Some(duration), Some(ts_ms)) = (duration.filter(|&d| d > 0), target_ms) {
                    let r = (ts_ms as f32 / (duration as f32 * 1000.0)).clamp(0.0, 1.0);
                    s.progress_ratio = r;
                    s.seek_hold_until =
                        Some(std::time::Instant::now() + std::time::Duration::from_millis(900));
                    s.elapsed_ms = ts_ms;
                    s.elapsed_secs = (ts_ms / 1000) as u32;
                    if !s.preview_enabled {
                        let _ = c.cmd_tx.send(AppCommand::AudioSeek(r));
                    }
                    true
                } else {
                    false
                }
            };
            if updated {
                c.sync(&app);
            }
        }
    });
}
