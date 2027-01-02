use std::collections::HashSet;

use serde_json::Value;

use crate::innertube::models::{
    AccountChannel, AccountProfile, ArtistDetail, CollectionDetail, HomeCardShelf, HomeFeed,
    HomeTrackShelf, InnertubeLyrics, InnertubeTimedLyric, MoodChipModel, SearchPage,
    SearchQuerySuggestion, SearchSuggestionItem, SearchSuggestions, ShelfCard, Track,
    WatchNextPage, is_artist_browse_id,
};

pub enum ParsedShelfItem {
    Track(Track),
    Card(ShelfCard),
}

/// Parses `"3:25"` or `"1:02:03"` into total seconds.
pub fn parse_duration_secs(label: &str) -> Option<u32> {
    let trimmed = label.trim();
    if trimmed.is_empty() {
        return None;
    }
    let parts: Vec<&str> = trimmed.split(':').collect();
    if parts.len() < 2 || parts.len() > 3 {
        return None;
    }
    let mut total: u32 = 0;
    for part in parts {
        if part.is_empty() || !part.chars().all(|c| c.is_ascii_digit()) {
            return None;
        }
        let val = part.parse::<u32>().ok()?;
        total = total.checked_mul(60)?.checked_add(val)?;
    }
    Some(total)
}

fn normalize_thumb_scheme(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.starts_with("//") {
        format!("https:{trimmed}")
    } else {
        trimmed.to_string()
    }
}

/// Selects the smallest thumbnail meeting `target_min_width` (keeps decoded payloads small).
pub fn pick_thumbnail_url(thumbnails: &Value, target_min_width: u64) -> Option<String> {
    let list = thumbnails
        .as_array()
        .or_else(|| thumbnails.get("sources").and_then(Value::as_array))?;
    if list.is_empty() {
        return None;
    }
    for entry in list {
        let width = entry.get("width").and_then(Value::as_u64).unwrap_or(0);
        if width >= target_min_width
            && let Some(url) = entry.get("url").and_then(Value::as_str)
            && !url.trim().is_empty()
        {
            return Some(normalize_thumb_scheme(url));
        }
    }
    list.last()
        .and_then(|e| e.get("url"))
        .and_then(Value::as_str)
        .filter(|u| !u.trim().is_empty())
        .map(normalize_thumb_scheme)
}

/// Upgrades Google image CDN thumbnail size tokens while keeping `=w...` for album art and
/// `=s...` for Google/YouTube account avatars (`yt3.ggpht.com` rejects `=w...` with HTTP 400).
pub fn upgrade_google_thumb_url(url: &str, target_px: u32) -> String {
    let normalized = normalize_thumb_scheme(url);
    if !normalized.contains("googleusercontent.com/") && !normalized.contains("ggpht.com/") {
        return normalized;
    }
    let Some(slash_idx) = normalized.rfind('/') else {
        return normalized;
    };
    let tail = &normalized[slash_idx + 1..];
    let Some(eq_rel) = tail.rfind('=') else {
        return normalized;
    };
    let params = &tail[eq_rel + 1..];
    let base = &normalized[..slash_idx + 1 + eq_rel];
    if params.starts_with('w') {
        return format!("{base}=w{target_px}-h{target_px}-l90-rj");
    }
    if let Some(after_s) = params.strip_prefix('s') {
        let rest = after_s.trim_start_matches(|c: char| c.is_ascii_digit());
        if rest.is_empty() {
            return format!("{base}=s{target_px}-c");
        }
        return format!("{base}=s{target_px}{rest}");
    }
    normalized
}

fn joined_runs(value: &Value) -> String {
    value
        .get("runs")
        .and_then(Value::as_array)
        .map(|runs| {
            runs.iter()
                .filter_map(|r| r.get("text").and_then(Value::as_str))
                .collect::<String>()
        })
        .unwrap_or_default()
        .trim()
        .to_string()
}

fn run_page_type(run: &Value) -> Option<&str> {
    run.pointer(
        "/navigationEndpoint/browseEndpoint/browseEndpointContextSupportedConfigs/browseEndpointContextMusicConfig/pageType",
    )
    .and_then(Value::as_str)
}

fn is_separator_or_type_label(text: &str) -> bool {
    let t = text.trim();
    if t.is_empty() || t == "•" || t == "\u{2022}" || t == "&" || t == "," {
        return true;
    }
    matches!(
        t.to_ascii_lowercase().as_str(),
        "song" | "video" | "single" | "album" | "ep" | "playlist" | "artist" | "podcast"
    )
}

fn is_plays_or_views_text(text: &str) -> bool {
    let lower = text.trim().to_ascii_lowercase();
    lower.ends_with(" plays") || lower.ends_with(" views") || lower.ends_with(" monthly audience")
}

fn parse_metadata_runs(runs: &[Value]) -> (Vec<String>, Option<String>, Option<u32>) {
    let mut artists = Vec::new();
    let mut album = None;
    let mut duration_secs = None;
    let mut fallback_tokens = Vec::new();

    for run in runs {
        let Some(raw_text) = run.get("text").and_then(Value::as_str) else {
            continue;
        };
        let text = raw_text.trim();
        if text.is_empty() || text == "•" || text == "\u{2022}" {
            continue;
        }
        if let Some(secs) = parse_duration_secs(text) {
            duration_secs = Some(secs);
            continue;
        }
        match run_page_type(run) {
            Some("MUSIC_PAGE_TYPE_ARTIST" | "MUSIC_PAGE_TYPE_USER_CHANNEL") => {
                artists.push(text.to_string());
            }
            Some("MUSIC_PAGE_TYPE_ALBUM") => {
                album = Some(text.to_string());
            }
            _ => {
                for part in text.split('\u{2022}') {
                    let piece = part.trim();
                    if piece.is_empty() {
                        continue;
                    }
                    if let Some(secs) = parse_duration_secs(piece) {
                        duration_secs = Some(secs);
                    } else if !is_separator_or_type_label(piece) && !is_plays_or_views_text(piece) {
                        fallback_tokens.push(piece.to_string());
                    }
                }
            }
        }
    }

    if artists.is_empty()
        && let Some(first) = fallback_tokens.first()
    {
        artists.push(first.clone());
        if album.is_none()
            && let Some(second) = fallback_tokens.get(1)
        {
            album = Some(second.clone());
        }
    }

    (artists, album, duration_secs)
}

pub fn parse_responsive_track(item: &Value) -> Option<Track> {
    let video_id = item
        .pointer("/playlistItemData/videoId")
        .or_else(|| {
            item.pointer("/overlay/musicItemThumbnailOverlayRenderer/content/musicPlayButtonRenderer/playNavigationEndpoint/watchEndpoint/videoId")
        })
        .or_else(|| {
            item.pointer("/flexColumns/0/musicResponsiveListItemFlexColumnRenderer/text/runs/0/navigationEndpoint/watchEndpoint/videoId")
        })
        .or_else(|| item.pointer("/navigationEndpoint/watchEndpoint/videoId"))
        .and_then(Value::as_str)?
        .to_string();

    let title = item
        .pointer("/flexColumns/0/musicResponsiveListItemFlexColumnRenderer/text")
        .map(joined_runs)
        .filter(|t| !t.is_empty())?;

    let mut artists = Vec::new();
    let mut album = None;
    let mut duration_secs = None;

    if let Some(flex_cols) = item.get("flexColumns").and_then(Value::as_array) {
        for (idx, col) in flex_cols.iter().enumerate().skip(1) {
            let Some(runs) = col
                .pointer("/musicResponsiveListItemFlexColumnRenderer/text/runs")
                .and_then(Value::as_array)
            else {
                continue;
            };
            let (extra_a, extra_alb, extra_dur) = parse_metadata_runs(runs);
            if idx == 1 {
                artists = extra_a;
                album = extra_alb;
                duration_secs = extra_dur;
            } else {
                if extra_alb.is_some() {
                    album = extra_alb;
                } else if artists.is_empty() && !extra_a.is_empty() {
                    artists = extra_a;
                } else if album.is_none() && !extra_a.is_empty() {
                    album = extra_a.into_iter().next();
                }
                if duration_secs.is_none() {
                    duration_secs = extra_dur;
                }
            }
        }
    }

    if duration_secs.is_none()
        && let Some(dur_text) = item
            .pointer("/fixedColumns/0/musicResponsiveListItemFixedColumnRenderer/text/runs/0/text")
            .and_then(Value::as_str)
    {
        duration_secs = parse_duration_secs(dur_text);
    }

    let thumbnail_url = item
        .pointer("/thumbnail/musicThumbnailRenderer/thumbnail/thumbnails")
        .and_then(|t| pick_thumbnail_url(t, 96))
        .map(|u| upgrade_google_thumb_url(&u, 96));

    let video_type = item
        .pointer("/overlay/musicItemThumbnailOverlayRenderer/content/musicPlayButtonRenderer/playNavigationEndpoint/watchEndpoint/watchEndpointMusicSupportedConfigs/watchEndpointMusicConfig/musicVideoType")
        .or_else(|| {
            item.pointer("/flexColumns/0/musicResponsiveListItemFlexColumnRenderer/text/runs/0/navigationEndpoint/watchEndpoint/watchEndpointMusicSupportedConfigs/watchEndpointMusicConfig/musicVideoType")
        })
        .and_then(Value::as_str)
        .unwrap_or("");
    let has_video_run = item
        .pointer("/flexColumns/1/musicResponsiveListItemFlexColumnRenderer/text/runs")
        .and_then(Value::as_array)
        .is_some_and(|runs| {
            runs.iter()
                .filter_map(|r| r.get("text").and_then(Value::as_str))
                .any(|t| t.trim().eq_ignore_ascii_case("video"))
        });
    let is_video = matches!(
        video_type,
        "MUSIC_VIDEO_TYPE_UGC" | "MUSIC_VIDEO_TYPE_OMV"
    ) || has_video_run;

    Some(Track {
        video_id,
        title,
        artists,
        album,
        duration_secs,
        thumbnail_url,
        is_video,
    })
}

pub fn parse_responsive_card(item: &Value) -> Option<ShelfCard> {
    let browse_id = item
        .pointer("/navigationEndpoint/browseEndpoint/browseId")
        .or_else(|| {
            item.pointer("/flexColumns/0/musicResponsiveListItemFlexColumnRenderer/text/runs/0/navigationEndpoint/browseEndpoint/browseId")
        })
        .and_then(Value::as_str)?
        .to_string();

    let title = item
        .pointer("/flexColumns/0/musicResponsiveListItemFlexColumnRenderer/text")
        .map(joined_runs)
        .filter(|t| !t.is_empty())?;

    let subtitle = item
        .pointer("/flexColumns/1/musicResponsiveListItemFlexColumnRenderer/text")
        .map(joined_runs)
        .unwrap_or_default();

    let thumbnail_url = item
        .pointer("/thumbnail/musicThumbnailRenderer/thumbnail/thumbnails")
        .and_then(|t| pick_thumbnail_url(t, 224))
        .map(|u| upgrade_google_thumb_url(&u, 256));

    Some(ShelfCard {
        id: browse_id,
        is_video: false,
        title,
        subtitle,
        thumbnail_url,
    })
}

pub fn parse_two_row_item(item: &Value) -> Option<ParsedShelfItem> {
    let title = item
        .get("title")
        .map(joined_runs)
        .filter(|t| !t.is_empty())?;
    let subtitle = item.get("subtitle").map(joined_runs).unwrap_or_default();
    let thumbs = item.pointer("/thumbnailRenderer/musicThumbnailRenderer/thumbnail/thumbnails");

    if let Some(video_id) = item
        .pointer("/navigationEndpoint/watchEndpoint/videoId")
        .or_else(|| {
            item.pointer("/thumbnailOverlay/musicItemThumbnailOverlayRenderer/content/musicPlayButtonRenderer/playNavigationEndpoint/watchEndpoint/videoId")
        })
        .and_then(Value::as_str)
    {
        let thumbnail_url = thumbs
            .and_then(|t| pick_thumbnail_url(t, 224))
            .map(|u| upgrade_google_thumb_url(&u, 256));
        let (artists, album, duration_secs) = item
            .pointer("/subtitle/runs")
            .and_then(Value::as_array)
            .map(|r| parse_metadata_runs(r))
            .unwrap_or_default();
        return Some(ParsedShelfItem::Track(Track {
            video_id: video_id.to_string(),
            title,
            artists,
            album,
            duration_secs,
            thumbnail_url,
            is_video: false,
        }));
    }

    if let Some(browse_id) = item
        .pointer("/navigationEndpoint/browseEndpoint/browseId")
        .and_then(Value::as_str)
    {
        let thumbnail_url = thumbs
            .and_then(|t| pick_thumbnail_url(t, 224))
            .map(|u| upgrade_google_thumb_url(&u, 256));
        return Some(ParsedShelfItem::Card(ShelfCard {
            id: browse_id.to_string(),
            is_video: false,
            title,
            subtitle,
            thumbnail_url,
        }));
    }

    None
}

fn find_continuation(container: &Value) -> Option<String> {
    container
        .pointer("/continuations/0/nextContinuationData/continuation")
        .and_then(Value::as_str)
        .map(ToString::to_string)
}

fn is_podcast_episode_item(renderer: &Value) -> bool {
    let page_type = renderer
        .pointer("/navigationEndpoint/browseEndpoint/browseEndpointContextSupportedConfigs/browseEndpointContextMusicConfig/pageType")
        .or_else(|| {
            renderer.pointer("/flexColumns/0/musicResponsiveListItemFlexColumnRenderer/text/runs/0/navigationEndpoint/browseEndpoint/browseEndpointContextSupportedConfigs/browseEndpointContextMusicConfig/pageType")
        })
        .and_then(Value::as_str)
        .unwrap_or("");
    if matches!(
        page_type,
        "MUSIC_PAGE_TYPE_PODCAST_EPISODE"
            | "MUSIC_PAGE_TYPE_PODCAST_SHOW_DETAIL_PAGE"
            | "MUSIC_PAGE_TYPE_NON_MUSIC_AUDIO_TRACK_PAGE"
    ) {
        return true;
    }
    renderer
        .pointer("/flexColumns/1/musicResponsiveListItemFlexColumnRenderer/text/runs")
        .and_then(Value::as_array)
        .is_some_and(|runs| {
            runs.iter()
                .filter_map(|r| r.get("text").and_then(Value::as_str))
                .any(|t| {
                    let trimmed = t.trim();
                    trimmed.eq_ignore_ascii_case("episode")
                        || trimmed.eq_ignore_ascii_case("podcast")
                })
        })
}

#[allow(clippy::too_many_arguments)]
fn parse_card_shelf_top_result(
    card_shelf: &Value,
    tracks: &mut Vec<Track>,
    cards: &mut Vec<ShelfCard>,
    sub_tracks: &mut Vec<Track>,
    sub_cards: &mut Vec<ShelfCard>,
    seen_tracks: &mut HashSet<String>,
    seen_cards: &mut HashSet<String>,
    top_result_is_card: &mut bool,
) {
    let title = card_shelf
        .get("title")
        .map(joined_runs)
        .unwrap_or_default();

    let watch_video_id = card_shelf
        .pointer("/onTap/watchEndpoint/videoId")
        .or_else(|| {
            card_shelf.pointer("/title/runs/0/navigationEndpoint/watchEndpoint/videoId")
        })
        .or_else(|| {
            card_shelf.pointer("/thumbnailOverlay/musicItemThumbnailOverlayRenderer/content/musicPlayButtonRenderer/playNavigationEndpoint/watchEndpoint/videoId")
        })
        .or_else(|| {
            card_shelf
                .get("buttons")
                .and_then(Value::as_array)
                .and_then(|btns| {
                    btns.iter().find_map(|b| {
                        b.pointer("/buttonRenderer/command/watchEndpoint/videoId")
                            .or_else(|| {
                                b.pointer("/buttonRenderer/navigationEndpoint/watchEndpoint/videoId")
                            })
                            .or_else(|| {
                                b.pointer("/buttonRenderer/command/watchPlaylistEndpoint/videoId")
                            })
                    })
                })
        })
        .or_else(|| {
            card_shelf
                .pointer("/menu/menuRenderer/items")
                .and_then(Value::as_array)
                .and_then(|items| {
                    items.iter().find_map(|it| {
                        it.pointer("/menuNavigationItemRenderer/navigationEndpoint/watchEndpoint/videoId")
                    })
                })
        })
        .and_then(Value::as_str);

    let mut card_artist_name: Option<String> = None;

    if !title.is_empty() {
        if let Some(video_id) = watch_video_id {
            if seen_tracks.insert(video_id.to_string()) {
                let (artists, album, duration_secs) = card_shelf
                    .pointer("/subtitle/runs")
                    .and_then(Value::as_array)
                    .map(|r| parse_metadata_runs(r))
                    .unwrap_or_default();
                let thumbnail_url = card_shelf
                    .pointer("/thumbnail/musicThumbnailRenderer/thumbnail/thumbnails")
                    .and_then(|t| pick_thumbnail_url(t, 96))
                    .map(|u| upgrade_google_thumb_url(&u, 96));
                let video_type = card_shelf
                    .pointer("/onTap/watchEndpoint/watchEndpointMusicSupportedConfigs/watchEndpointMusicConfig/musicVideoType")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                let has_video_run = card_shelf
                    .pointer("/subtitle/runs")
                    .and_then(Value::as_array)
                    .is_some_and(|runs| {
                        runs.iter()
                            .filter_map(|r| r.get("text").and_then(Value::as_str))
                            .any(|t| t.trim().eq_ignore_ascii_case("video"))
                    });
                let is_video = matches!(
                    video_type,
                    "MUSIC_VIDEO_TYPE_UGC" | "MUSIC_VIDEO_TYPE_OMV"
                ) || has_video_run;

                tracks.push(Track {
                    video_id: video_id.to_string(),
                    title: title.clone(),
                    artists,
                    album,
                    duration_secs,
                    thumbnail_url,
                    is_video,
                });
            }
        } else if let Some(browse_id) = card_shelf
            .pointer("/onTap/browseEndpoint/browseId")
            .or_else(|| {
                card_shelf.pointer("/title/runs/0/navigationEndpoint/browseEndpoint/browseId")
            })
            .and_then(Value::as_str)
        {
            let subtitle = card_shelf
                .get("subtitle")
                .map(joined_runs)
                .unwrap_or_default();
            let sub_low = subtitle.to_ascii_lowercase();
            let is_generic_chart = sub_low.starts_with("chart") || sub_low.contains("youtube charts");
            if is_artist_browse_id(browse_id) || sub_low.starts_with("artist") {
                card_artist_name = Some(title.clone());
            }
            let thumbnail_url = card_shelf
                .pointer("/thumbnail/musicThumbnailRenderer/thumbnail/thumbnails")
                .and_then(|t| pick_thumbnail_url(t, 224))
                .map(|u| upgrade_google_thumb_url(&u, 256));
            let card = ShelfCard {
                id: browse_id.to_string(),
                is_video: false,
                title,
                subtitle,
                thumbnail_url,
            };
            if is_generic_chart {
                sub_cards.push(card);
            } else if seen_cards.insert(browse_id.to_string()) {
                cards.push(card);
                *top_result_is_card = true;
            }
        }
    }

    // Related items inside the Top Result card go after the primary catalog Songs shelf
    // so artist-related hits do not displace exact song matches.
    if let Some(items) = card_shelf.get("contents").and_then(Value::as_array) {
        let before_len = sub_tracks.len();
        let mut sub_seen_t = HashSet::new();
        let mut sub_seen_c = HashSet::new();
        collect_responsive_entries(
            items,
            sub_tracks,
            sub_cards,
            &mut sub_seen_t,
            &mut sub_seen_c,
        );
        if let Some(artist) = card_artist_name {
            for t in &mut sub_tracks[before_len..] {
                if t.artists.is_empty() {
                    t.artists.push(artist.clone());
                }
            }
        }
    }
}

pub fn parse_search_response(root: &Value) -> SearchPage {
    let mut page = SearchPage::default();
    let mut seen_tracks = HashSet::new();
    let mut seen_cards = HashSet::new();

    if let Some(cont_shelf) = root.pointer("/continuationContents/musicShelfContinuation") {
        page.continuation = find_continuation(cont_shelf);
        if let Some(contents) = cont_shelf.get("contents").and_then(Value::as_array) {
            collect_responsive_entries(
                contents,
                &mut page.tracks,
                &mut page.cards,
                &mut seen_tracks,
                &mut seen_cards,
            );
        }
        return page;
    }

    let Some(tabs) = root
        .pointer("/contents/tabbedSearchResultsRenderer/tabs")
        .and_then(Value::as_array)
    else {
        return page;
    };

    let mut deferred_tracks: Vec<Track> = Vec::new();
    let mut deferred_cards: Vec<ShelfCard> = Vec::new();
    let mut deferred_seen_t = HashSet::new();
    let mut deferred_seen_c = HashSet::new();

    for tab in tabs {
        let Some(section_list) = tab.pointer("/tabRenderer/content/sectionListRenderer") else {
            continue;
        };
        if page.continuation.is_none() {
            page.continuation = find_continuation(section_list);
        }
        let Some(sections) = section_list.get("contents").and_then(Value::as_array) else {
            continue;
        };
        let mut flat_sections: Vec<&Value> = Vec::with_capacity(sections.len());
        for sec in sections {
            if let Some(inner) = sec
                .pointer("/itemSectionRenderer/contents")
                .and_then(Value::as_array)
            {
                flat_sections.extend(inner.iter());
            } else {
                flat_sections.push(sec);
            }
        }
        for section in flat_sections {
            if let Some(card_shelf) = section.get("musicCardShelfRenderer") {
                parse_card_shelf_top_result(
                    card_shelf,
                    &mut page.tracks,
                    &mut page.cards,
                    &mut deferred_tracks,
                    &mut deferred_cards,
                    &mut seen_tracks,
                    &mut seen_cards,
                    &mut page.top_result_is_card,
                );
            }
            if let Some(resp) = section.get("musicResponsiveListItemRenderer")
                && !is_podcast_episode_item(resp)
            {
                if let Some(track) = parse_responsive_track(resp) {
                    if seen_tracks.insert(track.video_id.clone()) {
                        page.tracks.push(track);
                    }
                } else if let Some(card) = parse_responsive_card(resp)
                    && seen_cards.insert(card.id.clone())
                {
                    page.cards.push(card);
                }
            }
            if let Some(two_row) = section.get("musicTwoRowItemRenderer")
                && let Some(parsed) = parse_two_row_item(two_row)
            {
                match parsed {
                    ParsedShelfItem::Track(track) => {
                        if seen_tracks.insert(track.video_id.clone()) {
                            page.tracks.push(track);
                        }
                    }
                    ParsedShelfItem::Card(card) => {
                        if seen_cards.insert(card.id.clone()) {
                            page.cards.push(card);
                        }
                    }
                }
            }
            if let Some(shelf) = section.get("musicShelfRenderer") {
                let shelf_title = shelf
                    .get("title")
                    .map(joined_runs)
                    .unwrap_or_default()
                    .to_ascii_lowercase();
                let is_personal_shelf = shelf_title.contains("from your library")
                    || shelf_title == "library"
                    || shelf_title == "uploads";

                if !is_personal_shelf && page.continuation.is_none() {
                    page.continuation = find_continuation(shelf);
                }
                if let Some(items) = shelf.get("contents").and_then(Value::as_array) {
                    if is_personal_shelf {
                        collect_responsive_entries(
                            items,
                            &mut deferred_tracks,
                            &mut deferred_cards,
                            &mut deferred_seen_t,
                            &mut deferred_seen_c,
                        );
                    } else {
                        collect_responsive_entries(
                            items,
                            &mut page.tracks,
                            &mut page.cards,
                            &mut seen_tracks,
                            &mut seen_cards,
                        );
                    }
                }
            }
            if let Some(carousel_items) = section
                .pointer("/musicCarouselShelfRenderer/contents")
                .and_then(Value::as_array)
            {
                for item in carousel_items {
                    if let Some(resp) = item.get("musicResponsiveListItemRenderer")
                        && !is_podcast_episode_item(resp)
                    {
                        if let Some(track) = parse_responsive_track(resp) {
                            if seen_tracks.insert(track.video_id.clone()) {
                                page.tracks.push(track);
                            }
                        } else if let Some(card) = parse_responsive_card(resp)
                            && seen_cards.insert(card.id.clone())
                        {
                            page.cards.push(card);
                        }
                    } else if let Some(two_row) = item.get("musicTwoRowItemRenderer")
                        && let Some(parsed) = parse_two_row_item(two_row)
                    {
                        match parsed {
                            ParsedShelfItem::Track(track) => {
                                if seen_tracks.insert(track.video_id.clone()) {
                                    page.tracks.push(track);
                                }
                            }
                            ParsedShelfItem::Card(card) => {
                                if seen_cards.insert(card.id.clone()) {
                                    page.cards.push(card);
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    for track in deferred_tracks {
        if seen_tracks.insert(track.video_id.clone()) {
            page.tracks.push(track);
        }
    }
    for card in deferred_cards {
        if seen_cards.insert(card.id.clone()) {
            page.cards.push(card);
        }
    }

    // Prioritize official songs ahead of UGC/music videos while preserving YouTube Music's
    // relevance order within each group.
    if page.tracks.iter().any(|t| !t.is_video) && page.tracks.iter().any(|t| t.is_video) {
        let mut songs = Vec::with_capacity(page.tracks.len());
        let mut videos = Vec::new();
        for t in page.tracks.drain(..) {
            if t.is_video {
                videos.push(t);
            } else {
                songs.push(t);
            }
        }
        songs.extend(videos);
        page.tracks = songs;
    }

    page
}

fn collect_responsive_entries(
    items: &[Value],
    tracks: &mut Vec<Track>,
    cards: &mut Vec<ShelfCard>,
    seen_tracks: &mut HashSet<String>,
    seen_cards: &mut HashSet<String>,
) {
    for entry in items {
        let Some(renderer) = entry.get("musicResponsiveListItemRenderer") else {
            continue;
        };
        if is_podcast_episode_item(renderer) {
            continue;
        }
        if let Some(track) = parse_responsive_track(renderer) {
            if seen_tracks.insert(track.video_id.clone()) {
                tracks.push(track);
            }
        } else if let Some(card) = parse_responsive_card(renderer)
            && seen_cards.insert(card.id.clone())
        {
            cards.push(card);
        }
    }
}

/// Parses `https://suggestqueries-clients6.youtube.com/complete/search?client=firefox&ds=yt`
/// JSON array (`["query", ["suggestion 1", ...]]`) as a rock-solid fallback when InnerTube
/// `music/get_search_suggestions` returns empty query completions.
pub fn parse_youtube_complete_suggestions(root: &Value) -> Vec<SearchQuerySuggestion> {
    let Some(arr) = root.as_array() else {
        return Vec::new();
    };
    let Some(list) = arr.get(1).and_then(Value::as_array) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for entry in list {
        if out.len() >= 6 {
            break;
        }
        let Some(text) = entry.as_str().map(str::trim).filter(|s| !s.is_empty()) else {
            continue;
        };
        if seen.insert(text.to_ascii_lowercase()) {
            out.push(SearchQuerySuggestion {
                query: text.to_string(),
                is_history: false,
            });
        }
    }
    out
}

/// Parses InnerTube `music/get_search_suggestions` into query text completions
/// (history + query suggestions) and direct clickable Track / Artist / Album / Playlist items.
pub fn parse_search_suggestions(root: &Value) -> SearchSuggestions {
    let mut out = SearchSuggestions::default();
    let mut seen_queries = HashSet::new();
    let mut seen_items = HashSet::new();

    let Some(sections) = root.get("contents").and_then(Value::as_array) else {
        return out;
    };

    for section in sections {
        let Some(items) = section
            .pointer("/searchSuggestionsSectionRenderer/contents")
            .and_then(Value::as_array)
        else {
            continue;
        };

        for entry in items {
            if let Some(renderer) = entry
                .get("searchSuggestionRenderer")
                .or_else(|| entry.get("historySuggestionRenderer"))
            {
                if out.queries.len() >= 6 {
                    continue;
                }
                let is_history = entry.get("historySuggestionRenderer").is_some();
                let query = renderer
                    .pointer("/navigationEndpoint/searchEndpoint/query")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(ToString::to_string)
                    .unwrap_or_else(|| {
                        renderer
                            .get("suggestion")
                            .map(joined_runs)
                            .unwrap_or_default()
                    });
                let key = query.to_ascii_lowercase();
                if !query.is_empty() && seen_queries.insert(key) {
                    out.queries.push(SearchQuerySuggestion { query, is_history });
                }
            } else if let Some(resp) = entry.get("musicResponsiveListItemRenderer") {
                if out.items.len() >= 5 {
                    continue;
                }
                if let Some(track) = parse_responsive_track(resp) {
                    if seen_items.insert(format!("t:{}", track.video_id)) {
                        out.items.push(SearchSuggestionItem::Track(track));
                    }
                } else if let Some(card) = parse_responsive_card(resp)
                    && seen_items.insert(format!("c:{}", card.id))
                {
                    out.items.push(SearchSuggestionItem::Card(card));
                }
            }
        }
    }

    out
}

pub fn parse_home_or_explore(root: &Value) -> HomeFeed {
    let mut feed = HomeFeed::default();
    let mut seen_tracks = HashSet::new();
    let mut seen_cards = HashSet::new();

    let section_list = root
        .pointer("/contents/singleColumnBrowseResultsRenderer/tabs/0/tabRenderer/content/sectionListRenderer")
        .or_else(|| root.pointer("/continuationContents/sectionListContinuation"));
    let Some(section_list) = section_list else {
        return feed;
    };

    feed.continuation = find_continuation(section_list);

    if let Some(chips) = section_list
        .pointer("/header/chipCloudRenderer/chips")
        .and_then(Value::as_array)
    {
        for chip in chips {
            let Some(renderer) = chip.get("chipCloudChipRenderer") else {
                continue;
            };
            let label = renderer.get("text").map(joined_runs).unwrap_or_default();
            let params = renderer
                .pointer("/navigationEndpoint/browseEndpoint/params")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string();
            if !label.is_empty() && !params.is_empty() {
                feed.moods.push(MoodChipModel { label, params });
            }
        }
    }

    let Some(sections) = section_list.get("contents").and_then(Value::as_array) else {
        return feed;
    };

    for section in sections {
        let shelf_title = section
            .pointer("/musicCarouselShelfRenderer/header/musicCarouselShelfBasicHeaderRenderer/title")
            .or_else(|| section.pointer("/musicShelfRenderer/title"))
            .map(joined_runs)
            .unwrap_or_default();
        let items = section
            .pointer("/musicCarouselShelfRenderer/contents")
            .or_else(|| section.pointer("/musicShelfRenderer/contents"))
            .and_then(Value::as_array);
        let Some(items) = items else {
            continue;
        };

        let mut shelf_tracks: Vec<Track> = Vec::new();
        let mut shelf_cards: Vec<ShelfCard> = Vec::new();
        for item in items {
            if let Some(resp) = item.get("musicResponsiveListItemRenderer") {
                if let Some(track) = parse_responsive_track(resp)
                    && seen_tracks.insert(track.video_id.clone())
                {
                    if shelf_tracks.len() < 16 {
                        shelf_tracks.push(track.clone());
                    }
                    feed.tracks.push(track);
                }
            } else if let Some(two_row) = item.get("musicTwoRowItemRenderer")
                && let Some(parsed) = parse_two_row_item(two_row)
            {
                match parsed {
                    ParsedShelfItem::Track(track) => {
                        // Keep `musicTwoRowItemRenderer` song tiles together inside the square
                        // card shelf (e.g. YouTube Music's "Listen again" mixes Replay Mix with
                        // square song tiles) so the shelf renders full edge-to-edge instead of
                        // stranding 1 lonely Mix card on its own row!
                        let card_thumb = two_row
                            .pointer("/thumbnailRenderer/musicThumbnailRenderer/thumbnail/thumbnails")
                            .and_then(|t| pick_thumbnail_url(t, 224))
                            .map(|u| upgrade_google_thumb_url(&u, 256))
                            .or_else(|| track.thumbnail_url.clone());
                        let sub = track.subtitle();
                        let card = ShelfCard {
                            id: track.video_id.clone(),
                            is_video: true,
                            title: track.title.clone(),
                            subtitle: if sub.is_empty() {
                                "Song".to_string()
                            } else {
                                format!("Song • {sub}")
                            },
                            thumbnail_url: card_thumb,
                        };
                        if seen_cards.insert(card.id.clone()) {
                            if shelf_cards.len() < 16 {
                                shelf_cards.push(card.clone());
                            }
                            feed.cards.push(card);
                        }
                        if seen_tracks.insert(track.video_id.clone()) {
                            feed.tracks.push(track);
                        }
                    }
                    ParsedShelfItem::Card(card) => {
                        if seen_cards.insert(card.id.clone()) {
                            if shelf_cards.len() < 16 {
                                shelf_cards.push(card.clone());
                            }
                            feed.cards.push(card);
                        }
                    }
                }
            }
        }

        if !shelf_tracks.is_empty() && feed.track_shelves.len() < 3 {
            let title = if shelf_title.is_empty() {
                "Quick picks".to_string()
            } else {
                shelf_title.clone()
            };
            feed.track_shelves.push(HomeTrackShelf {
                title,
                tracks: shelf_tracks,
            });
        }

        if !shelf_cards.is_empty() && feed.card_shelves.len() < 4 {
            let title = if shelf_title.is_empty() {
                "Listen again".to_string()
            } else {
                shelf_title
            };
            feed.card_shelves.push(HomeCardShelf {
                title,
                cards: shelf_cards,
            });
        }
    }

    feed
}

pub fn parse_collection_detail(root: &Value, browse_id: &str) -> CollectionDetail {
    let is_editable_header = root
        .pointer("/contents/twoColumnBrowseResultsRenderer/tabs/0/tabRenderer/content/sectionListRenderer/contents/0/musicEditablePlaylistDetailHeaderRenderer")
        .or_else(|| root.pointer("/header/musicEditablePlaylistDetailHeaderRenderer"))
        .is_some();

    let header = root
        .pointer("/header/musicDetailHeaderRenderer")
        .or_else(|| root.pointer("/header/musicResponsiveHeaderRenderer"))
        .or_else(|| {
            root.pointer("/contents/twoColumnBrowseResultsRenderer/tabs/0/tabRenderer/content/sectionListRenderer/contents/0/musicResponsiveHeaderRenderer")
        })
        .or_else(|| {
            root.pointer("/contents/twoColumnBrowseResultsRenderer/tabs/0/tabRenderer/content/sectionListRenderer/contents/0/musicEditablePlaylistDetailHeaderRenderer/header/musicResponsiveHeaderRenderer")
        })
        .or_else(|| {
            root.pointer("/header/musicEditablePlaylistDetailHeaderRenderer/header/musicDetailHeaderRenderer")
        });

    let title = header
        .and_then(|h| h.get("title"))
        .map(joined_runs)
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "Collection".to_string());

    let subtitle = header
        .and_then(|h| h.get("subtitle"))
        .map(joined_runs)
        .unwrap_or_default();

    let second_subtitle = header
        .and_then(|h| h.get("secondSubtitle"))
        .map(joined_runs)
        .unwrap_or_default();

    let description = header
        .and_then(|h| {
            h.pointer("/description/musicDescriptionShelfRenderer/description")
                .or_else(|| h.get("description"))
        })
        .map(joined_runs)
        .unwrap_or_default();

    let thumbnail_url = header
        .and_then(|h| {
            h.pointer("/thumbnail/croppedSquareThumbnailRenderer/thumbnail/thumbnails")
                .or_else(|| h.pointer("/thumbnail/musicThumbnailRenderer/thumbnail/thumbnails"))
        })
        .and_then(|t| pick_thumbnail_url(t, 256))
        .map(|u| upgrade_google_thumb_url(&u, 256));

    let sub_lower = subtitle.to_ascii_lowercase();
    let is_album_like = browse_id.starts_with("MPREb")
        || browse_id.starts_with("OLAK")
        || sub_lower.contains("album")
        || sub_lower.contains("ep")
        || sub_lower.contains("single");
    let kind_label = if browse_id.starts_with("MPREb")
        || browse_id.starts_with("OLAK")
        || sub_lower.contains("album")
    {
        "ALBUM".to_string()
    } else if sub_lower.contains("ep") {
        "EP".to_string()
    } else if sub_lower.contains("single") {
        "SINGLE".to_string()
    } else if title.to_ascii_lowercase().contains("mix") {
        "MIX".to_string()
    } else {
        "PLAYLIST".to_string()
    };

    let (tracks, set_video_ids) = parse_collection_tracks_and_set_ids(root, is_album_like);
    let is_editable = is_editable_header || !set_video_ids.is_empty();

    let second_subtitle = if !second_subtitle.is_empty() {
        second_subtitle
    } else if !tracks.is_empty() {
        let total_secs: u64 = tracks
            .iter()
            .filter_map(|t| t.duration_secs.map(u64::from))
            .sum();
        let count_str = if tracks.len() == 1 {
            "1 song".to_string()
        } else {
            format!("{} songs", tracks.len())
        };
        if total_secs >= 3600 {
            let hrs = total_secs / 3600;
            let mins = (total_secs % 3600) / 60;
            format!("{count_str} • {hrs} hr, {mins} min")
        } else if total_secs >= 60 {
            let mins = total_secs / 60;
            format!("{count_str} • {mins} min")
        } else {
            count_str
        }
    } else {
        String::new()
    };

    let fallback_thumb = thumbnail_url.or_else(|| {
        tracks
            .iter()
            .find_map(|t| t.thumbnail_url.clone())
            .map(|u| upgrade_google_thumb_url(&u, 256))
    });

    CollectionDetail {
        browse_id: browse_id.to_string(),
        kind_label,
        title,
        subtitle,
        second_subtitle,
        description,
        thumbnail_url: fallback_thumb,
        tracks,
        is_editable,
        set_video_ids,
    }
}

fn parse_collection_tracks_and_set_ids(
    root: &Value,
    fallback_album_to_header: bool,
) -> (Vec<Track>, std::collections::HashMap<String, String>) {
    let header_title = if fallback_album_to_header {
        root.pointer("/header/musicDetailHeaderRenderer/title")
            .or_else(|| root.pointer("/header/musicResponsiveHeaderRenderer/title"))
            .or_else(|| {
                root.pointer("/contents/twoColumnBrowseResultsRenderer/tabs/0/tabRenderer/content/sectionListRenderer/contents/0/musicResponsiveHeaderRenderer/title")
            })
            .map(joined_runs)
            .filter(|s| !s.is_empty())
    } else {
        None
    };

    let sections = root
        .pointer("/contents/twoColumnBrowseResultsRenderer/secondaryContents/sectionListRenderer/contents")
        .or_else(|| root.pointer("/contents/singleColumnBrowseResultsRenderer/tabs/0/tabRenderer/content/sectionListRenderer/contents"))
        .and_then(Value::as_array);

    let Some(sections) = sections else {
        return (Vec::new(), std::collections::HashMap::new());
    };

    let mut tracks = Vec::new();
    let mut set_video_ids = std::collections::HashMap::new();
    let mut seen = HashSet::new();

    for section in sections {
        let items = section
            .pointer("/musicPlaylistShelfRenderer/contents")
            .or_else(|| section.pointer("/musicShelfRenderer/contents"))
            .and_then(Value::as_array);
        let Some(items) = items else {
            continue;
        };
        for entry in items {
            if let Some(resp) = entry.get("musicResponsiveListItemRenderer")
                && let Some(mut track) = parse_responsive_track(resp)
                && seen.insert(track.video_id.clone())
            {
                let set_id = resp
                    .pointer("/playlistItemData/playlistSetVideoId")
                    .and_then(Value::as_str)
                    .or_else(|| {
                        resp.pointer("/menu/menuRenderer/items")
                            .and_then(Value::as_array)
                            .and_then(|menu_items| {
                                menu_items.iter().find_map(|mi| {
                                    let actions = mi
                                        .pointer("/menuServiceItemRenderer/serviceEndpoint/playlistEditEndpoint/actions")
                                        .and_then(Value::as_array)?;
                                    actions.iter().find_map(|act| {
                                        if act.get("action").and_then(Value::as_str)
                                            == Some("ACTION_REMOVE_VIDEO")
                                        {
                                            act.get("setVideoId").and_then(Value::as_str)
                                        } else {
                                            None
                                        }
                                    })
                                })
                            })
                    });
                if let Some(sid) = set_id.filter(|s| !s.is_empty()) {
                    set_video_ids.insert(track.video_id.clone(), sid.to_string());
                }
                if track.album.is_none() && fallback_album_to_header {
                    track.album = header_title.clone();
                }
                tracks.push(track);
            }
        }
    }

    (tracks, set_video_ids)
}

pub fn parse_collection_tracks(root: &Value) -> Vec<Track> {
    parse_collection_tracks_and_set_ids(root, true).0
}

/// Parses `FEmusic_liked_playlists` (user library playlists from `gridRenderer`,
/// `musicShelfRenderer`, or `musicCarouselShelfRenderer`), filtering out synthetic action cards.
pub fn parse_library_playlists(root: &Value) -> Vec<ShelfCard> {
    let mut playlists = Vec::new();
    let mut seen = HashSet::new();

    let Some(tabs) = root
        .pointer("/contents/singleColumnBrowseResultsRenderer/tabs")
        .and_then(Value::as_array)
    else {
        return playlists;
    };

    let mut push_card = |card: ShelfCard| {
        if card.id.is_empty() || card.id == "VLSE" || card.id == "SE" {
            return;
        }
        if seen.insert(card.id.clone()) {
            playlists.push(card);
        }
    };

    let mut collect_items = |items: &[Value]| {
        for item in items {
            if let Some(two_row) = item.get("musicTwoRowItemRenderer") {
                if let Some(ParsedShelfItem::Card(card)) = parse_two_row_item(two_row) {
                    push_card(card);
                }
            } else if let Some(resp) = item.get("musicResponsiveListItemRenderer")
                && let Some(card) = parse_responsive_card(resp)
            {
                push_card(card);
            }
        }
    };

    for tab in tabs {
        let Some(sections) = tab
            .pointer("/tabRenderer/content/sectionListRenderer/contents")
            .and_then(Value::as_array)
        else {
            continue;
        };

        for section in sections {
            if let Some(items) = section
                .pointer("/gridRenderer/items")
                .or_else(|| section.pointer("/musicShelfRenderer/contents"))
                .or_else(|| section.pointer("/musicCarouselShelfRenderer/contents"))
                .and_then(Value::as_array)
            {
                collect_items(items);
            }
            if let Some(item_sections) = section
                .pointer("/itemSectionRenderer/contents")
                .and_then(Value::as_array)
            {
                for inner in item_sections {
                    if let Some(items) = inner
                        .pointer("/gridRenderer/items")
                        .or_else(|| inner.pointer("/musicShelfRenderer/contents"))
                        .and_then(Value::as_array)
                    {
                        collect_items(items);
                    }
                }
            }
        }
    }

    playlists
}

pub fn parse_watch_next(root: &Value) -> WatchNextPage {
    let mut page = WatchNextPage::default();
    let Some(tabs) = root
        .pointer("/contents/singleColumnMusicWatchNextResultsRenderer/tabbedRenderer/watchNextTabbedResultsRenderer/tabs")
        .and_then(Value::as_array)
    else {
        return page;
    };

    let mut seen = HashSet::new();
    for tab in tabs {
        let Some(renderer) = tab.get("tabRenderer") else {
            continue;
        };

        // Check for Lyrics tab browseId
        let title = renderer.get("title").and_then(Value::as_str).unwrap_or("");
        let page_type = renderer
            .pointer("/endpoint/browseEndpoint/browseEndpointContextSupportedConfigs/browseEndpointContextMusicConfig/pageType")
            .and_then(Value::as_str);
        if (title.eq_ignore_ascii_case("Lyrics") || page_type == Some("MUSIC_PAGE_TYPE_TRACK_LYRICS"))
            && let Some(browse_id) = renderer
                .pointer("/endpoint/browseEndpoint/browseId")
                .and_then(Value::as_str)
        {
            page.lyrics_browse_id = Some(browse_id.to_string());
        }

        // Parse Up Next / Radio playlist panel
        let Some(items) = renderer
            .pointer("/content/musicQueueRenderer/content/playlistPanelRenderer/contents")
            .and_then(Value::as_array)
        else {
            continue;
        };

        for item in items {
            let Some(video) = item
                .pointer("/playlistPanelVideoWrapperRenderer/primaryRenderer/playlistPanelVideoRenderer")
                .or_else(|| item.get("playlistPanelVideoRenderer"))
            else {
                continue;
            };
            let Some(video_id) = video.get("videoId").and_then(Value::as_str) else {
                continue;
            };
            if !seen.insert(video_id.to_string()) {
                continue;
            }
            let Some(title) = video.get("title").map(joined_runs).filter(|s| !s.is_empty()) else {
                continue;
            };
            let (artists, album, _) = video
                .pointer("/longBylineText/runs")
                .and_then(Value::as_array)
                .map(|r| parse_metadata_runs(r))
                .unwrap_or_default();
            let duration_secs = video
                .pointer("/lengthText/runs/0/text")
                .and_then(Value::as_str)
                .and_then(parse_duration_secs);
            let thumbnail_url = video
                .pointer("/thumbnail/thumbnails")
                .and_then(|t| pick_thumbnail_url(t, 96))
                .map(|u| upgrade_google_thumb_url(&u, 96));

            page.tracks.push(Track {
                video_id: video_id.to_string(),
                title,
                artists,
                album,
                duration_secs,
                thumbnail_url,
                is_video: false,
            });
        }
    }

    page
}

fn find_json_field<'a>(value: &'a Value, target_key: &str) -> Option<&'a Value> {
    match value {
        Value::Object(map) => {
            if let Some(found) = map.get(target_key) {
                return Some(found);
            }
            for child in map.values() {
                if let Some(found) = find_json_field(child, target_key) {
                    return Some(found);
                }
            }
            None
        }
        Value::Array(items) => {
            for item in items {
                if let Some(found) = find_json_field(item, target_key) {
                    return Some(found);
                }
            }
            None
        }
        _ => None,
    }
}

fn parse_u64_value(val: &Value) -> Option<u64> {
    val.as_u64()
        .or_else(|| val.as_str().and_then(|s| s.trim().parse::<u64>().ok()))
}

/// Parses InnerTube `browse` responses for a track's lyrics tab (timed or plain text).
pub fn parse_lyrics_response(root: &Value) -> Option<InnertubeLyrics> {
    if let Some(timed_items) = find_json_field(root, "timedLyricsData").and_then(Value::as_array) {
        let mut timed = Vec::new();
        for item in timed_items {
            let text = item
                .get("lyricLine")
                .and_then(Value::as_str)
                .map(str::trim)
                .unwrap_or("");
            if text.is_empty() || text == "♪" {
                continue;
            }
            let Some(start_ms) = item
                .pointer("/cueRange/startTimeMilliseconds")
                .and_then(parse_u64_value)
            else {
                continue;
            };
            timed.push(InnertubeTimedLyric {
                start_ms,
                text: text.to_string(),
            });
        }
        if !timed.is_empty() {
            timed.sort_by_key(|l| l.start_ms);
            return Some(InnertubeLyrics::Timed(timed));
        }
    }

    let sections = root
        .pointer("/contents/sectionListRenderer/contents")
        .and_then(Value::as_array);
    if let Some(sections) = sections {
        for section in sections {
            if let Some(desc) = section.pointer("/musicDescriptionShelfRenderer/description") {
                let raw = joined_runs(desc);
                let lines: Vec<String> = raw
                    .lines()
                    .map(str::trim)
                    .filter(|line| !line.is_empty())
                    .map(ToString::to_string)
                    .collect();
                if !lines.is_empty() {
                    return Some(InnertubeLyrics::Plain(lines));
                }
            }
        }
    }

    None
}

fn text_or_runs(value: &Value) -> String {
    if let Some(simple) = value.get("simpleText").and_then(Value::as_str) {
        let trimmed = simple.trim();
        if !trimmed.is_empty() {
            return trimmed.to_string();
        }
    }
    joined_runs(value)
}

/// Parses InnerTube `account/account_menu` (`activeAccountHeaderRenderer`).
pub fn parse_account_menu(root: &Value) -> Option<AccountProfile> {
    let header = find_json_field(root, "activeAccountHeaderRenderer")?;
    let name = header
        .get("accountName")
        .map(text_or_runs)
        .unwrap_or_default();
    let email = header.get("email").map(text_or_runs).unwrap_or_default();
    let handle = header
        .get("channelHandle")
        .map(text_or_runs)
        .unwrap_or_default();
    let avatar_url = header
        .pointer("/accountPhoto/thumbnails")
        .or_else(|| header.pointer("/avatar/thumbnails"))
        .or_else(|| header.pointer("/avatar/image"))
        .and_then(|t| pick_thumbnail_url(t, 88))
        .map(|u| upgrade_google_thumb_url(&u, 96));

    if name.is_empty() && email.is_empty() && handle.is_empty() {
        return None;
    }

    Some(AccountProfile {
        name: if name.is_empty() {
            handle.clone()
        } else {
            name
        },
        email,
        handle,
        avatar_url,
        page_id: String::new(),
        channels: Vec::new(),
    })
}

fn collect_account_items(node: &Value, out: &mut Vec<AccountChannel>, seen: &mut HashSet<String>) {
    match node {
        Value::Object(map) => {
            if let Some(item) = map.get("accountItem").and_then(Value::as_object) {
                let name = item
                    .get("accountName")
                    .map(text_or_runs)
                    .unwrap_or_default();
                if !name.is_empty() {
                    let handle = item
                        .get("channelHandle")
                        .map(text_or_runs)
                        .filter(|s| !s.is_empty())
                        .or_else(|| {
                            item.get("accountByline")
                                .map(text_or_runs)
                                .filter(|s| !s.is_empty())
                        })
                        .unwrap_or_default();
                    let avatar_url = item
                        .get("accountPhoto")
                        .and_then(|p| p.get("thumbnails"))
                        .and_then(|t| pick_thumbnail_url(t, 88))
                        .map(|u| upgrade_google_thumb_url(&u, 96));
                    let selected = item
                        .get("isSelected")
                        .and_then(Value::as_bool)
                        .unwrap_or(false);
                    let page_id = item
                        .get("serviceEndpoint")
                        .and_then(|se| {
                            se.pointer("/selectActiveIdentityEndpoint/supportedTokens")
                        })
                        .and_then(Value::as_array)
                        .and_then(|tokens| {
                            tokens.iter().find_map(|tok| {
                                tok.pointer("/pageIdToken/pageId")
                                    .and_then(Value::as_str)
                                    .map(str::trim)
                                    .filter(|s| !s.is_empty())
                                    .map(ToString::to_string)
                            })
                        })
                        .unwrap_or_default();

                    let key = format!("{page_id}:{name}");
                    if seen.insert(key) {
                        out.push(AccountChannel {
                            name,
                            handle,
                            page_id,
                            avatar_url,
                            selected,
                        });
                    }
                }
            }
            for child in map.values() {
                collect_account_items(child, out, seen);
            }
        }
        Value::Array(items) => {
            for child in items {
                collect_account_items(child, out, seen);
            }
        }
        _ => {}
    }
}

/// Parses InnerTube `account/accounts_list` to enumerate personal and Brand YouTube channels.
pub fn parse_accounts_list(root: &Value) -> Vec<AccountChannel> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    collect_account_items(root, &mut out, &mut seen);
    out
}

/// Extracts a 4-digit release year (`1950..=2035`) from a card subtitle like `"Album • 2025"` or `"2024"`.
pub fn extract_release_year(subtitle: &str) -> Option<u16> {
    for tok in subtitle.split(|c: char| !c.is_ascii_digit()) {
        if tok.len() == 4
            && let Ok(yr) = tok.parse::<u16>()
            && (1950..=2035).contains(&yr)
        {
            return Some(yr);
        }
    }
    None
}

fn pick_latest_release(
    explicit: Option<ShelfCard>,
    albums: &[ShelfCard],
    singles: &[ShelfCard],
) -> Option<ShelfCard> {
    if explicit.is_some() {
        return explicit;
    }
    let best_album = albums
        .iter()
        .enumerate()
        .max_by_key(|(idx, c)| (extract_release_year(&c.subtitle).unwrap_or(0), usize::MAX - *idx))
        .map(|(_, c)| c);
    let best_single = singles
        .iter()
        .enumerate()
        .max_by_key(|(idx, c)| (extract_release_year(&c.subtitle).unwrap_or(0), usize::MAX - *idx))
        .map(|(_, c)| c);

    match (best_album, best_single) {
        (Some(a), Some(s)) => {
            let ay = extract_release_year(&a.subtitle).unwrap_or(0);
            let sy = extract_release_year(&s.subtitle).unwrap_or(0);
            if sy > ay {
                Some(s.clone())
            } else {
                Some(a.clone())
            }
        }
        (Some(a), None) => Some(a.clone()),
        (None, Some(s)) => Some(s.clone()),
        (None, None) => None,
    }
}

/// Parses an InnerTube `WEB_REMIX` Artist page (`browseId = "UC..."`) into a structured
/// `ArtistDetail` containing header metadata, Top Songs, Latest Release spotlight, Albums,
/// Singles & EPs, Videos, Featured On, and Related Artists.
pub fn parse_artist_detail(root: &Value, browse_id: &str) -> ArtistDetail {
    let header = root
        .pointer("/header/musicImmersiveHeaderRenderer")
        .or_else(|| root.pointer("/header/musicVisualHeaderRenderer"))
        .or_else(|| root.pointer("/header/musicHeaderRenderer"));

    let name = header
        .and_then(|h| h.get("title"))
        .map(joined_runs)
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "Artist".to_string());

    let mut description = header
        .and_then(|h| h.get("description"))
        .map(joined_runs)
        .unwrap_or_default();

    let mut monthly_listeners = header
        .and_then(|h| h.get("monthlyListenerCount"))
        .map(joined_runs)
        .unwrap_or_default();

    let sub_btn = header.and_then(|h| h.pointer("/subscriptionButton/subscribeButtonRenderer"));
    let subscriber_count = sub_btn
        .and_then(|b| {
            b.get("longSubscriberCountText")
                .or_else(|| b.get("subscriberCountText"))
                .or_else(|| b.get("shortSubscriberCountText"))
        })
        .map(joined_runs)
        .unwrap_or_default();
    let subscribed = sub_btn
        .and_then(|b| b.get("subscribed"))
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let channel_id = sub_btn
        .and_then(|b| b.get("channelId"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(browse_id)
        .to_string();

    let avatar_url = header
        .and_then(|h| {
            h.pointer("/foregroundThumbnail/musicThumbnailRenderer/thumbnail/thumbnails")
                .or_else(|| h.pointer("/thumbnail/musicThumbnailRenderer/thumbnail/thumbnails"))
        })
        .and_then(|t| pick_thumbnail_url(t, 256))
        .map(|u| upgrade_google_thumb_url(&u, 256));

    let shuffle_playlist_id = header
        .and_then(|h| {
            h.pointer("/playButton/buttonRenderer/navigationEndpoint/watchEndpoint/playlistId")
                .or_else(|| {
                    h.pointer(
                        "/playButton/buttonRenderer/navigationEndpoint/watchPlaylistEndpoint/playlistId",
                    )
                })
        })
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string);

    let radio_playlist_id = header
        .and_then(|h| {
            h.pointer(
                "/startRadioButton/buttonRenderer/navigationEndpoint/watchEndpoint/playlistId",
            )
            .or_else(|| {
                h.pointer(
                    "/startRadioButton/buttonRenderer/navigationEndpoint/watchPlaylistEndpoint/playlistId",
                )
            })
        })
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string);

    let mut top_songs = Vec::new();
    let mut top_songs_browse_id = None;
    let mut explicit_latest_release: Option<ShelfCard> = None;
    let mut albums = Vec::new();
    let mut albums_browse_id = None;
    let mut singles = Vec::new();
    let mut singles_browse_id = None;
    let mut videos = Vec::new();
    let mut featured_on = Vec::new();
    let mut related_artists = Vec::new();

    let sections = root
        .pointer("/contents/singleColumnBrowseResultsRenderer/tabs/0/tabRenderer/content/sectionListRenderer/contents")
        .or_else(|| {
            root.pointer(
                "/contents/twoColumnBrowseResultsRenderer/secondaryContents/sectionListRenderer/contents",
            )
        })
        .or_else(|| {
            root.pointer(
                "/contents/twoColumnBrowseResultsRenderer/tabs/0/tabRenderer/content/sectionListRenderer/contents",
            )
        })
        .and_then(Value::as_array);

    if let Some(sections) = sections {
        let mut seen_tracks = HashSet::new();
        let mut seen_albums = HashSet::new();
        let mut seen_singles = HashSet::new();
        let mut seen_featured = HashSet::new();
        let mut seen_related = HashSet::new();
        let mut seen_videos = HashSet::new();

        for section in sections {
            if let Some(desc_shelf) = section.get("musicDescriptionShelfRenderer") {
                let bio = desc_shelf
                    .get("description")
                    .map(joined_runs)
                    .unwrap_or_default();
                if bio.len() > description.len() {
                    description = bio;
                }
                if monthly_listeners.is_empty() {
                    let sub = desc_shelf
                        .get("subheader")
                        .map(joined_runs)
                        .unwrap_or_default();
                    if !sub.is_empty() {
                        monthly_listeners = sub;
                    }
                }
                continue;
            }

            if let Some(shelf) = section.get("musicShelfRenderer") {
                if top_songs_browse_id.is_none() {
                    top_songs_browse_id = shelf
                        .pointer("/bottomEndpoint/browseEndpoint/browseId")
                        .or_else(|| {
                            shelf.pointer(
                                "/title/runs/0/navigationEndpoint/browseEndpoint/browseId",
                            )
                        })
                        .and_then(Value::as_str)
                        .filter(|s| !s.is_empty())
                        .map(ToString::to_string);
                }
                if let Some(items) = shelf.get("contents").and_then(Value::as_array) {
                    for item in items {
                        if let Some(resp) = item.get("musicResponsiveListItemRenderer")
                            && let Some(mut track) = parse_responsive_track(resp)
                            && seen_tracks.insert(track.video_id.clone())
                        {
                            if track.artists.is_empty() && name != "Artist" {
                                track.artists.push(name.clone());
                            }
                            top_songs.push(track);
                            if top_songs.len() >= 15 {
                                break;
                            }
                        }
                    }
                }
                continue;
            }

            if let Some(carousel) = section.get("musicCarouselShelfRenderer") {
                let header_renderer =
                    carousel.pointer("/header/musicCarouselShelfBasicHeaderRenderer");
                let raw_title = header_renderer
                    .and_then(|h| h.get("title"))
                    .map(joined_runs)
                    .unwrap_or_default();
                let title_lower = raw_title.to_ascii_lowercase();
                let more_browse_id = header_renderer
                    .and_then(|h| {
                        h.pointer(
                            "/moreContentButton/buttonRenderer/navigationEndpoint/browseEndpoint/browseId",
                        )
                        .or_else(|| {
                            h.pointer("/title/runs/0/navigationEndpoint/browseEndpoint/browseId")
                        })
                    })
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                    .map(ToString::to_string);

                let Some(items) = carousel.get("contents").and_then(Value::as_array) else {
                    continue;
                };

                let is_latest = title_lower.contains("latest") || title_lower.contains("new release");
                let is_albums = title_lower == "albums" || title_lower.contains("album");
                let is_singles = title_lower.contains("single") || title_lower.contains("ep");
                let is_videos = title_lower.contains("video");
                let is_related = title_lower.contains("fans might also like")
                    || title_lower.contains("similar")
                    || title_lower.contains("related");
                let is_featured = title_lower.contains("featured")
                    || title_lower.contains("appears on")
                    || title_lower.contains("playlist")
                    || title_lower.contains("live");

                if is_albums && albums_browse_id.is_none() {
                    albums_browse_id = more_browse_id.clone();
                } else if is_singles && singles_browse_id.is_none() {
                    singles_browse_id = more_browse_id.clone();
                }

                for item in items {
                    let Some(two_row) = item.get("musicTwoRowItemRenderer") else {
                        continue;
                    };
                    let Some(parsed) = parse_two_row_item(two_row) else {
                        continue;
                    };
                    match parsed {
                        ParsedShelfItem::Track(mut track) => {
                            if track.artists.is_empty() && name != "Artist" {
                                track.artists.push(name.clone());
                            }
                            if is_videos || track.is_video {
                                track.is_video = true;
                                if seen_videos.insert(track.video_id.clone()) && videos.len() < 12 {
                                    videos.push(track);
                                }
                            } else if seen_tracks.insert(track.video_id.clone())
                                && top_songs.len() < 15
                            {
                                top_songs.push(track);
                            }
                        }
                        ParsedShelfItem::Card(card) => {
                            if is_latest && explicit_latest_release.is_none() {
                                explicit_latest_release = Some(card.clone());
                            }
                            if is_related || is_artist_browse_id(&card.id) {
                                if card.id != browse_id
                                    && seen_related.insert(card.id.clone())
                                    && related_artists.len() < 14
                                {
                                    related_artists.push(card);
                                }
                            } else if is_albums {
                                if seen_albums.insert(card.id.clone()) && albums.len() < 16 {
                                    albums.push(card);
                                }
                            } else if is_singles {
                                if seen_singles.insert(card.id.clone()) && singles.len() < 16 {
                                    singles.push(card);
                                }
                            } else if is_featured {
                                if seen_featured.insert(card.id.clone()) && featured_on.len() < 14 {
                                    featured_on.push(card);
                                }
                            } else {
                                let sub_l = card.subtitle.to_ascii_lowercase();
                                if sub_l.contains("single") || sub_l.contains("ep") {
                                    if seen_singles.insert(card.id.clone()) && singles.len() < 16 {
                                        singles.push(card);
                                    }
                                } else if card.id.starts_with("MPREb") || card.id.starts_with("OLAK")
                                {
                                    if seen_albums.insert(card.id.clone()) && albums.len() < 16 {
                                        albums.push(card);
                                    }
                                } else if seen_featured.insert(card.id.clone())
                                    && featured_on.len() < 14
                                {
                                    featured_on.push(card);
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    let latest_release = pick_latest_release(explicit_latest_release, &albums, &singles);
    let fallback_avatar = avatar_url.or_else(|| {
        latest_release
            .as_ref()
            .and_then(|c| c.thumbnail_url.clone())
            .or_else(|| top_songs.iter().find_map(|t| t.thumbnail_url.clone()))
            .map(|u| upgrade_google_thumb_url(&u, 256))
    });

    ArtistDetail {
        browse_id: browse_id.to_string(),
        name,
        subscriber_count,
        monthly_listeners,
        description,
        avatar_url: fallback_avatar,
        subscribed,
        channel_id,
        radio_playlist_id,
        shuffle_playlist_id,
        top_songs_browse_id,
        latest_release,
        top_songs,
        albums,
        albums_browse_id,
        singles,
        singles_browse_id,
        videos,
        featured_on,
        related_artists,
    }
}
