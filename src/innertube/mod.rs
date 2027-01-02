pub mod client;
pub mod models;
pub mod parse;

#[cfg(test)]
mod tests;

use std::fmt;

pub use client::InnertubeClient;
pub use models::{
    AccountProfile, ArtistDetail, CollectionDetail, HomeCardShelf, HomeFeed, HomeTrackShelf,
    InnertubeLyrics, LibraryFeed, MoodChipModel, SearchFilter, SearchPage, SearchSuggestionItem,
    SearchSuggestions, ShelfCard, Track, is_artist_browse_id,
};

#[derive(Debug, Clone)]
pub enum InnertubeError {
    Http(String),
    Parse(String),
}

impl fmt::Display for InnertubeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Http(msg) => write!(f, "Network request failed: {msg}"),
            Self::Parse(msg) => write!(f, "Could not read YouTube Music response: {msg}"),
        }
    }
}

impl std::error::Error for InnertubeError {}
