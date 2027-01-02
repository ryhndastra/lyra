use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Track {
    pub video_id: String,
    pub title: String,
    pub artists: Vec<String>,
    pub album: Option<String>,
    pub duration_secs: Option<u32>,
    pub thumbnail_url: Option<String>,
    pub is_video: bool,
}

impl Track {
    pub fn subtitle(&self) -> String {
        let artists = self.artists.join(", ");
        match (artists.is_empty(), self.album.as_deref()) {
            (false, Some(album)) if !album.is_empty() => format!("{artists} - {album}"),
            (false, _) => artists,
            (true, Some(album)) if !album.is_empty() => album.to_string(),
            (true, _) => "YouTube Music".to_string(),
        }
    }

    pub fn duration_label(&self) -> String {
        match self.duration_secs {
            Some(secs) => format_duration_secs(secs),
            None => "--:--".to_string(),
        }
    }
}

pub fn format_duration_secs(total_secs: u32) -> String {
    let hours = total_secs / 3600;
    let mins = (total_secs % 3600) / 60;
    let secs = total_secs % 60;
    if hours > 0 {
        format!("{hours}:{mins:02}:{secs:02}")
    } else {
        format!("{mins}:{secs:02}")
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ShelfCard {
    pub id: String,
    pub is_video: bool,
    pub title: String,
    pub subtitle: String,
    pub thumbnail_url: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MoodChipModel {
    pub label: String,
    pub params: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HomeCardShelf {
    pub title: String,
    pub cards: Vec<ShelfCard>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HomeTrackShelf {
    pub title: String,
    pub tracks: Vec<Track>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct HomeFeed {
    pub moods: Vec<MoodChipModel>,
    pub tracks: Vec<Track>,
    pub track_shelves: Vec<HomeTrackShelf>,
    pub cards: Vec<ShelfCard>,
    pub card_shelves: Vec<HomeCardShelf>,
    pub continuation: Option<String>,
}

/// Returns `true` when `browse_id` identifies a YouTube Music Artist channel page.
pub fn is_artist_browse_id(browse_id: &str) -> bool {
    let trimmed = browse_id.trim();
    trimmed.starts_with("UC") || trimmed.starts_with("FEmusic_library_privately_owned_artist")
}

/// Full metadata, Top Songs, Latest Release spotlight, discography, and related artists
/// for an opened YouTube Music Artist page (`UC...`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ArtistDetail {
    pub browse_id: String,
    pub name: String,
    pub subscriber_count: String,
    pub monthly_listeners: String,
    pub description: String,
    pub avatar_url: Option<String>,
    pub subscribed: bool,
    pub channel_id: String,
    pub radio_playlist_id: Option<String>,
    pub shuffle_playlist_id: Option<String>,
    pub top_songs_browse_id: Option<String>,
    pub latest_release: Option<ShelfCard>,
    pub top_songs: Vec<Track>,
    pub albums: Vec<ShelfCard>,
    pub albums_browse_id: Option<String>,
    pub singles: Vec<ShelfCard>,
    pub singles_browse_id: Option<String>,
    pub videos: Vec<Track>,
    pub featured_on: Vec<ShelfCard>,
    pub related_artists: Vec<ShelfCard>,
}

/// Full metadata + tracklist for an opened Playlist, Album, or Mix detail page.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CollectionDetail {
    pub browse_id: String,
    pub kind_label: String,
    pub title: String,
    pub subtitle: String,
    pub second_subtitle: String,
    pub description: String,
    pub thumbnail_url: Option<String>,
    pub tracks: Vec<Track>,
    /// True when the signed-in user owns/can edit this playlist (enables "Remove from playlist").
    pub is_editable: bool,
    /// Maps `video_id -> playlistSetVideoId` required by InnerTube `ACTION_REMOVE_VIDEO`.
    pub set_video_ids: std::collections::HashMap<String, String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AccountChannel {
    pub name: String,
    pub handle: String,
    pub page_id: String,
    pub avatar_url: Option<String>,
    pub selected: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AccountProfile {
    pub name: String,
    pub email: String,
    pub handle: String,
    pub avatar_url: Option<String>,
    pub page_id: String,
    pub channels: Vec<AccountChannel>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LibraryFeed {
    pub liked_tracks: Vec<Track>,
    pub playlists: Vec<ShelfCard>,
    pub history_tracks: Vec<Track>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SearchFilter {
    Songs,
    Albums,
    Artists,
    Playlists,
    All,
}

impl SearchFilter {
    pub fn from_label(label: &str) -> Self {
        match label.trim().to_ascii_lowercase().as_str() {
            "songs" => Self::Songs,
            "albums" => Self::Albums,
            "artists" => Self::Artists,
            "playlists" => Self::Playlists,
            _ => Self::All,
        }
    }

    pub fn innertube_params(self) -> Option<&'static str> {
        match self {
            Self::Songs => Some("EgWKAQIIAWoKEAkQBRAKEAMQBA=="),
            Self::Albums => Some("EgWKAQIYAWoKEAkQChAFEAMQBA=="),
            Self::Artists => Some("EgWKAQIgAWoKEAkQChAFEAMQBA=="),
            Self::Playlists => Some("EgWKAQIoAWoKEAMQBBAJEAoQBQ=="),
            Self::All => None,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SearchPage {
    pub tracks: Vec<Track>,
    pub cards: Vec<ShelfCard>,
    pub top_result_is_card: bool,
    pub continuation: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SearchQuerySuggestion {
    pub query: String,
    pub is_history: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SearchSuggestionItem {
    Track(Track),
    Card(ShelfCard),
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SearchSuggestions {
    pub queries: Vec<SearchQuerySuggestion>,
    pub items: Vec<SearchSuggestionItem>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WatchNextPage {
    pub tracks: Vec<Track>,
    pub lyrics_browse_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InnertubeTimedLyric {
    pub start_ms: u64,
    pub text: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InnertubeLyrics {
    Timed(Vec<InnertubeTimedLyric>),
    Plain(Vec<String>),
}
