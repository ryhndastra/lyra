use serde_json::json;

use crate::innertube::models::{InnertubeLyrics, InnertubeTimedLyric, SearchSuggestionItem};
use crate::innertube::parse::{
    parse_collection_detail, parse_collection_tracks, parse_duration_secs, parse_home_or_explore,
    parse_lyrics_response, parse_search_response, parse_search_suggestions, parse_watch_next,
    parse_youtube_complete_suggestions, upgrade_google_thumb_url,
};

#[test]
fn parses_duration_mm_ss_and_hh_mm_ss() {
    assert_eq!(parse_duration_secs("3:25"), Some(205));
    assert_eq!(parse_duration_secs("0:09"), Some(9));
    assert_eq!(parse_duration_secs("1:02:03"), Some(3723));
    assert_eq!(parse_duration_secs("Song"), None);
    assert_eq!(parse_duration_secs("704M plays"), None);
    assert_eq!(parse_duration_secs(""), None);
}

#[test]
fn parses_search_songs_fixture_and_continuation() {
    let fixture = json!({
        "contents": {
            "tabbedSearchResultsRenderer": {
                "tabs": [{
                    "tabRenderer": {
                        "content": {
                            "sectionListRenderer": {
                                "contents": [{
                                    "musicShelfRenderer": {
                                        "continuations": [{
                                            "nextContinuationData": {
                                                "continuation": "token_next_page_1"
                                            }
                                        }],
                                        "contents": [{
                                            "musicResponsiveListItemRenderer": {
                                                "playlistItemData": { "videoId": "abc123XYZ01" },
                                                "thumbnail": {
                                                    "musicThumbnailRenderer": {
                                                        "thumbnail": {
                                                            "thumbnails": [
                                                                { "url": "https://img/60.jpg", "width": 60, "height": 60 },
                                                                { "url": "https://img/120.jpg", "width": 120, "height": 120 },
                                                                { "url": "https://img/544.jpg", "width": 544, "height": 544 }
                                                            ]
                                                        }
                                                    }
                                                },
                                                "flexColumns": [
                                                    {
                                                        "musicResponsiveListItemFlexColumnRenderer": {
                                                            "text": { "runs": [{ "text": "Paris in the Rain" }] }
                                                        }
                                                    },
                                                    {
                                                        "musicResponsiveListItemFlexColumnRenderer": {
                                                            "text": {
                                                                "runs": [
                                                                    {
                                                                        "text": "Lauv",
                                                                        "navigationEndpoint": {
                                                                            "browseEndpoint": {
                                                                                "browseEndpointContextSupportedConfigs": {
                                                                                    "browseEndpointContextMusicConfig": {
                                                                                        "pageType": "MUSIC_PAGE_TYPE_ARTIST"
                                                                                    }
                                                                                }
                                                                            }
                                                                        }
                                                                    },
                                                                    { "text": " • " },
                                                                    {
                                                                        "text": "I met you when I was 18.",
                                                                        "navigationEndpoint": {
                                                                            "browseEndpoint": {
                                                                                "browseEndpointContextSupportedConfigs": {
                                                                                    "browseEndpointContextMusicConfig": {
                                                                                        "pageType": "MUSIC_PAGE_TYPE_ALBUM"
                                                                                    }
                                                                                }
                                                                            }
                                                                        }
                                                                    },
                                                                    { "text": " • " },
                                                                    { "text": "3:25" }
                                                                ]
                                                            }
                                                        }
                                                    }
                                                ]
                                            }
                                        }]
                                    }
                                }]
                            }
                        }
                    }
                }]
            }
        }
    });

    let page = parse_search_response(&fixture);
    assert_eq!(page.continuation.as_deref(), Some("token_next_page_1"));
    assert_eq!(page.tracks.len(), 1);
    let track = &page.tracks[0];
    assert_eq!(track.video_id, "abc123XYZ01");
    assert_eq!(track.title, "Paris in the Rain");
    assert_eq!(track.artists, vec!["Lauv"]);
    assert_eq!(track.album.as_deref(), Some("I met you when I was 18."));
    assert_eq!(track.duration_secs, Some(205));
    assert_eq!(track.thumbnail_url.as_deref(), Some("https://img/120.jpg"));
}

#[test]
fn parses_home_feed_mood_chips_tracks_and_album_cards() {
    let fixture = json!({
        "contents": {
            "singleColumnBrowseResultsRenderer": {
                "tabs": [{
                    "tabRenderer": {
                        "content": {
                            "sectionListRenderer": {
                                "header": {
                                    "chipCloudRenderer": {
                                        "chips": [{
                                            "chipCloudChipRenderer": {
                                                "text": { "runs": [{ "text": "Focus" }] },
                                                "navigationEndpoint": {
                                                    "browseEndpoint": {
                                                        "browseId": "FEmusic_home",
                                                        "params": "ggMPOg1uX1JOQWZFeDByc2Jm"
                                                    }
                                                }
                                            }
                                        }]
                                    }
                                },
                                "contents": [
                                    {
                                        "musicCarouselShelfRenderer": {
                                            "contents": [{
                                                "musicResponsiveListItemRenderer": {
                                                    "playlistItemData": { "videoId": "vid_home_1" },
                                                    "flexColumns": [
                                                        {
                                                            "musicResponsiveListItemFlexColumnRenderer": {
                                                                "text": { "runs": [{ "text": "Night Drive" }] }
                                                            }
                                                        },
                                                        {
                                                            "musicResponsiveListItemFlexColumnRenderer": {
                                                                "text": {
                                                                    "runs": [
                                                                        { "text": "Artist A" },
                                                                        { "text": " • " },
                                                                        { "text": "12M plays" }
                                                                    ]
                                                                }
                                                            }
                                                        }
                                                    ]
                                                }
                                            }]
                                        }
                                    },
                                    {
                                        "musicCarouselShelfRenderer": {
                                            "contents": [{
                                                "musicTwoRowItemRenderer": {
                                                    "title": { "runs": [{ "text": "Replay Mix" }] },
                                                    "subtitle": { "runs": [{ "text": "Playlist • YouTube Music" }] },
                                                    "navigationEndpoint": {
                                                        "browseEndpoint": { "browseId": "VLRDCLAK5uy" }
                                                    },
                                                    "thumbnailRenderer": {
                                                        "musicThumbnailRenderer": {
                                                            "thumbnail": {
                                                                "thumbnails": [{ "url": "https://img/card.jpg", "width": 226, "height": 226 }]
                                                            }
                                                        }
                                                    }
                                                }
                                            }]
                                        }
                                    }
                                ]
                            }
                        }
                    }
                }]
            }
        }
    });

    let feed = parse_home_or_explore(&fixture);
    assert_eq!(feed.moods.len(), 1);
    assert_eq!(feed.moods[0].label, "Focus");
    assert_eq!(feed.moods[0].params, "ggMPOg1uX1JOQWZFeDByc2Jm");
    assert_eq!(feed.tracks.len(), 1);
    assert_eq!(feed.tracks[0].video_id, "vid_home_1");
    assert_eq!(feed.tracks[0].artists, vec!["Artist A"]);
    assert_eq!(feed.tracks[0].album, None); // plays text must not become album
    assert_eq!(feed.cards.len(), 1);
    assert_eq!(feed.cards[0].id, "VLRDCLAK5uy");
    assert_eq!(feed.cards[0].title, "Replay Mix");
}

#[test]
fn parses_two_column_playlist_browse_fixture() {
    let fixture = json!({
        "contents": {
            "twoColumnBrowseResultsRenderer": {
                "tabs": [{
                    "tabRenderer": {
                        "content": {
                            "sectionListRenderer": {
                                "contents": [{
                                    "musicResponsiveHeaderRenderer": {
                                        "title": { "runs": [{ "text": "Late Night Album" }] }
                                    }
                                }]
                            }
                        }
                    }
                }],
                "secondaryContents": {
                    "sectionListRenderer": {
                        "contents": [{
                            "musicPlaylistShelfRenderer": {
                                "contents": [{
                                    "musicResponsiveListItemRenderer": {
                                        "playlistItemData": { "videoId": "pl_track_1" },
                                        "flexColumns": [
                                            {
                                                "musicResponsiveListItemFlexColumnRenderer": {
                                                    "text": { "runs": [{ "text": "Opening Track" }] }
                                                }
                                            },
                                            {
                                                "musicResponsiveListItemFlexColumnRenderer": {
                                                    "text": { "runs": [{ "text": "Band X" }] }
                                                }
                                            }
                                        ],
                                        "fixedColumns": [{
                                            "musicResponsiveListItemFixedColumnRenderer": {
                                                "text": { "runs": [{ "text": "4:10" }] }
                                            }
                                        }]
                                    }
                                }]
                            }
                        }]
                    }
                }
            }
        }
    });

    let tracks = parse_collection_tracks(&fixture);
    assert_eq!(tracks.len(), 1);
    assert_eq!(tracks[0].video_id, "pl_track_1");
    assert_eq!(tracks[0].album.as_deref(), Some("Late Night Album"));
    assert_eq!(tracks[0].duration_secs, Some(250));
}

#[test]
fn parses_watch_next_queue_and_lyrics_browse_id() {
    let fixture = json!({
        "contents": {
            "singleColumnMusicWatchNextResultsRenderer": {
                "tabbedRenderer": {
                    "watchNextTabbedResultsRenderer": {
                        "tabs": [
                            {
                                "tabRenderer": {
                                    "title": "Up next",
                                    "content": {
                                        "musicQueueRenderer": {
                                            "content": {
                                                "playlistPanelRenderer": {
                                                    "contents": [
                                                        {
                                                            "playlistPanelVideoRenderer": {
                                                                "videoId": "next_vid_1",
                                                                "title": { "runs": [{ "text": "Radio Followup" }] },
                                                                "longBylineText": { "runs": [{ "text": "Artist B" }] },
                                                                "lengthText": { "runs": [{ "text": "2:58" }] }
                                                            }
                                                        },
                                                        {
                                                            "playlistPanelVideoWrapperRenderer": {
                                                                "primaryRenderer": {
                                                                    "playlistPanelVideoRenderer": {
                                                                        "videoId": "next_vid_2",
                                                                        "title": { "runs": [{ "text": "Wrapped Radio Song" }] },
                                                                        "longBylineText": { "runs": [{ "text": "Artist C" }] },
                                                                        "lengthText": { "runs": [{ "text": "3:12" }] }
                                                                    }
                                                                }
                                                            }
                                                        }
                                                    ]
                                                }
                                            }
                                        }
                                    }
                                }
                            },
                            {
                                "tabRenderer": {
                                    "title": "Lyrics",
                                    "endpoint": {
                                        "browseEndpoint": {
                                            "browseId": "MPLYt_abc123",
                                            "browseEndpointContextSupportedConfigs": {
                                                "browseEndpointContextMusicConfig": {
                                                    "pageType": "MUSIC_PAGE_TYPE_TRACK_LYRICS"
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        ]
                    }
                }
            }
        }
    });

    let next = parse_watch_next(&fixture);
    assert_eq!(next.lyrics_browse_id.as_deref(), Some("MPLYt_abc123"));
    assert_eq!(next.tracks.len(), 2);
    assert_eq!(next.tracks[0].video_id, "next_vid_1");
    assert_eq!(next.tracks[0].duration_secs, Some(178));
    assert_eq!(next.tracks[1].video_id, "next_vid_2");
    assert_eq!(next.tracks[1].duration_secs, Some(192));
}

#[test]
fn upgrades_google_cdn_thumbnail_dimensions_without_touching_ytimg() {
    let lh3 = "https://lh3.googleusercontent.com/abc123=w120-h120-l90-rj";
    assert_eq!(
        upgrade_google_thumb_url(lh3, 320),
        "https://lh3.googleusercontent.com/abc123=w320-h320-l90-rj"
    );

    let ytimg = "https://i.ytimg.com/vi/abc123/hqdefault.jpg";
    assert_eq!(upgrade_google_thumb_url(ytimg, 320), ytimg);

    let avatar_s88 = "https://yt3.ggpht.com/ytc/avatar=s88-c-k-c0x00ffffff-no-rj";
    assert_eq!(
        upgrade_google_thumb_url(avatar_s88, 96),
        "https://yt3.ggpht.com/ytc/avatar=s96-c-k-c0x00ffffff-no-rj"
    );
    assert_eq!(
        upgrade_google_thumb_url("//yt3.ggpht.com/a=s88", 96),
        "https://yt3.ggpht.com/a=s96-c"
    );
}

#[test]
fn parses_innertube_plain_and_timed_lyrics_fixtures() {
    let plain_fixture = json!({
        "contents": {
            "sectionListRenderer": {
                "contents": [{
                    "musicDescriptionShelfRenderer": {
                        "description": {
                            "runs": [{ "text": "Line one\n\n  Line two  \nLine three" }]
                        }
                    }
                }]
            }
        }
    });
    assert_eq!(
        parse_lyrics_response(&plain_fixture),
        Some(InnertubeLyrics::Plain(vec![
            "Line one".to_string(),
            "Line two".to_string(),
            "Line three".to_string(),
        ]))
    );

    let timed_fixture = json!({
        "contents": {
            "elementRenderer": {
                "newElement": {
                    "type": {
                        "componentType": {
                            "model": {
                                "timedLyricsModel": {
                                    "lyricsData": {
                                        "timedLyricsData": [
                                            {
                                                "lyricLine": "Second line",
                                                "cueRange": { "startTimeMilliseconds": "15200" }
                                            },
                                            {
                                                "lyricLine": "First line",
                                                "cueRange": { "startTimeMilliseconds": "4100" }
                                            }
                                        ]
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
    });
    assert_eq!(
        parse_lyrics_response(&timed_fixture),
        Some(InnertubeLyrics::Timed(vec![
            InnertubeTimedLyric {
                start_ms: 4100,
                text: "First line".to_string(),
            },
            InnertubeTimedLyric {
                start_ms: 15200,
                text: "Second line".to_string(),
            },
        ]))
    );

    assert_eq!(parse_lyrics_response(&json!({})), None);
}

#[test]
fn parses_library_playlists_from_grid_and_filters_synthetic_entries() {
    use crate::innertube::parse::parse_library_playlists;

    let fixture = json!({
        "contents": {
            "singleColumnBrowseResultsRenderer": {
                "tabs": [{
                    "tabRenderer": {
                        "content": {
                            "sectionListRenderer": {
                                "contents": [{
                                    "gridRenderer": {
                                        "items": [
                                            {
                                                "musicTwoRowItemRenderer": {
                                                    "title": { "runs": [{ "text": "Episodes for Later" }] },
                                                    "subtitle": { "runs": [{ "text": "Auto playlist" }] },
                                                    "navigationEndpoint": {
                                                        "browseEndpoint": { "browseId": "VLSE" }
                                                    }
                                                }
                                            },
                                            {
                                                "musicTwoRowItemRenderer": {
                                                    "title": { "runs": [{ "text": "Late Night Lo-Fi" }] },
                                                    "subtitle": { "runs": [{ "text": "Playlist" }, { "text": " • " }, { "text": "32 songs" }] },
                                                    "navigationEndpoint": {
                                                        "browseEndpoint": { "browseId": "VLPL_custom_01" }
                                                    },
                                                    "thumbnailRenderer": {
                                                        "musicThumbnailRenderer": {
                                                            "thumbnail": {
                                                                "thumbnails": [
                                                                    { "url": "https://lh3.googleusercontent.com/pl=w120-h120", "width": 120 }
                                                                ]
                                                            }
                                                        }
                                                    }
                                                }
                                            }
                                        ]
                                    }
                                }]
                            }
                        }
                    }
                }]
            }
        }
    });

    let playlists = parse_library_playlists(&fixture);
    assert_eq!(playlists.len(), 1);
    assert_eq!(playlists[0].id, "VLPL_custom_01");
    assert_eq!(playlists[0].title, "Late Night Lo-Fi");
    assert_eq!(
        playlists[0].thumbnail_url.as_deref(),
        Some("https://lh3.googleusercontent.com/pl=w256-h256-l90-rj")
    );
}

#[test]
fn parses_account_menu_and_multi_channel_accounts_list() {
    use crate::innertube::parse::{parse_account_menu, parse_accounts_list};

    let menu_fixture = json!({
        "actions": [{
            "openPopupAction": {
                "popup": {
                    "multiPageMenuRenderer": {
                        "header": {
                            "activeAccountHeaderRenderer": {
                                "accountName": { "runs": [{ "text": "Reyhand Astra" }] },
                                "email": { "runs": [{ "text": "reyhand@example.com" }] },
                                "channelHandle": { "runs": [{ "text": "@reyhandastra" }] },
                                "accountPhoto": {
                                    "thumbnails": [
                                        { "url": "https://yt3.ggpht.com/avatar=s88-c-k-c0x00ffffff-no-rj", "width": 88 }
                                    ]
                                }
                            }
                        }
                    }
                }
            }
        }]
    });

    let profile = parse_account_menu(&menu_fixture).expect("profile expected");
    assert_eq!(profile.name, "Reyhand Astra");
    assert_eq!(profile.email, "reyhand@example.com");
    assert_eq!(profile.handle, "@reyhandastra");
    assert_eq!(
        profile.avatar_url.as_deref(),
        Some("https://yt3.ggpht.com/avatar=s96-c-k-c0x00ffffff-no-rj")
    );

    let list_fixture = json!({
        "actions": [{
            "getMultiPageMenuAction": {
                "menu": {
                    "multiPageMenuRenderer": {
                        "sections": [{
                            "accountSectionListRenderer": {
                                "contents": [{
                                    "accountItemSectionRenderer": {
                                        "contents": [
                                            {
                                                "accountItem": {
                                                    "accountName": { "simpleText": "Personal Account" },
                                                    "accountByline": { "simpleText": "@personal" },
                                                    "isSelected": true,
                                                    "serviceEndpoint": {
                                                        "selectActiveIdentityEndpoint": {
                                                            "supportedTokens": [
                                                                { "accountStateToken": { "obfuscatedGaiaId": "111" } }
                                                            ]
                                                        }
                                                    }
                                                }
                                            },
                                            {
                                                "accountItem": {
                                                    "accountName": { "simpleText": "Music Brand Channel" },
                                                    "channelHandle": { "runs": [{ "text": "@musicbrand" }] },
                                                    "isSelected": false,
                                                    "serviceEndpoint": {
                                                        "selectActiveIdentityEndpoint": {
                                                            "supportedTokens": [
                                                                { "pageIdToken": { "pageId": "109876543210987654321" } }
                                                            ]
                                                        }
                                                    }
                                                }
                                            }
                                        ]
                                    }
                                }]
                            }
                        }]
                    }
                }
            }
        }]
    });

    let channels = parse_accounts_list(&list_fixture);
    assert_eq!(channels.len(), 2);
    assert_eq!(channels[0].name, "Personal Account");
    assert_eq!(channels[0].page_id, "");
    assert!(channels[0].selected);
    assert_eq!(channels[1].name, "Music Brand Channel");
    assert_eq!(channels[1].handle, "@musicbrand");
    assert_eq!(channels[1].page_id, "109876543210987654321");
}

#[test]
fn parses_search_top_result_card_and_orders_catalog_before_personal_library() {
    let fixture = json!({
        "contents": {
            "tabbedSearchResultsRenderer": {
                "tabs": [{
                    "tabRenderer": {
                        "content": {
                            "sectionListRenderer": {
                                "contents": [
                                    {
                                        "musicCardShelfRenderer": {
                                            "title": { "runs": [{ "text": "august" }] },
                                            "subtitle": {
                                                "runs": [
                                                    { "text": "Song" },
                                                    { "text": " • " },
                                                    { "text": "Taylor Swift" },
                                                    { "text": " • " },
                                                    { "text": "folklore" },
                                                    { "text": " • " },
                                                    { "text": "4:22" }
                                                ]
                                            },
                                            "onTap": {
                                                "watchEndpoint": { "videoId": "vid_august_top" }
                                            }
                                        }
                                    },
                                    {
                                        "musicShelfRenderer": {
                                            "title": { "runs": [{ "text": "From your library" }] },
                                            "contents": [{
                                                "musicResponsiveListItemRenderer": {
                                                    "playlistItemData": { "videoId": "vid_lib_cardigan" },
                                                    "flexColumns": [
                                                        {
                                                            "musicResponsiveListItemFlexColumnRenderer": {
                                                                "text": { "runs": [{ "text": "cardigan" }] }
                                                            }
                                                        },
                                                        {
                                                            "musicResponsiveListItemFlexColumnRenderer": {
                                                                "text": { "runs": [{ "text": "Taylor Swift" }] }
                                                            }
                                                        }
                                                    ]
                                                }
                                            }]
                                        }
                                    },
                                    {
                                        "musicShelfRenderer": {
                                            "title": { "runs": [{ "text": "Songs" }] },
                                            "contents": [{
                                                "musicResponsiveListItemRenderer": {
                                                    "playlistItemData": { "videoId": "vid_cat_august_live" },
                                                    "flexColumns": [
                                                        {
                                                            "musicResponsiveListItemFlexColumnRenderer": {
                                                                "text": { "runs": [{ "text": "august (the long pond studio sessions)" }] }
                                                            }
                                                        },
                                                        {
                                                            "musicResponsiveListItemFlexColumnRenderer": {
                                                                "text": { "runs": [{ "text": "Taylor Swift" }] }
                                                            }
                                                        }
                                                    ]
                                                }
                                            }]
                                        }
                                    }
                                ]
                            }
                        }
                    }
                }]
            }
        }
    });

    let page = parse_search_response(&fixture);
    assert_eq!(page.tracks.len(), 3);
    assert_eq!(page.tracks[0].video_id, "vid_august_top");
    assert_eq!(page.tracks[0].title, "august");
    assert_eq!(page.tracks[0].duration_secs, Some(262));
    assert_eq!(page.tracks[1].video_id, "vid_cat_august_live");
    assert_eq!(page.tracks[2].video_id, "vid_lib_cardigan");
}

#[test]
fn parses_all_search_top_result_overlay_and_carousel_shelves() {
    let fixture = json!({
        "contents": {
            "tabbedSearchResultsRenderer": {
                "tabs": [{
                    "tabRenderer": {
                        "content": {
                            "sectionListRenderer": {
                                "contents": [
                                    {
                                        "itemSectionRenderer": {
                                            "contents": [{
                                                "musicCardShelfRenderer": {
                                                    "title": { "runs": [{ "text": "august" }] },
                                                    "subtitle": {
                                                        "runs": [
                                                            { "text": "Song" },
                                                            { "text": " • " },
                                                            { "text": "Taylor Swift" },
                                                            { "text": " • " },
                                                            { "text": "4:22" }
                                                        ]
                                                    },
                                                    "thumbnailOverlay": {
                                                        "musicItemThumbnailOverlayRenderer": {
                                                            "content": {
                                                                "musicPlayButtonRenderer": {
                                                                    "playNavigationEndpoint": {
                                                                        "watchEndpoint": { "videoId": "vid_august_overlay" }
                                                                    }
                                                                }
                                                            }
                                                        }
                                                    },
                                                    "contents": [{
                                                        "musicResponsiveListItemRenderer": {
                                                            "playlistItemData": { "videoId": "vid_related_cardigan" },
                                                            "flexColumns": [
                                                                {
                                                                    "musicResponsiveListItemFlexColumnRenderer": {
                                                                        "text": { "runs": [{ "text": "cardigan" }] }
                                                                    }
                                                                },
                                                                {
                                                                    "musicResponsiveListItemFlexColumnRenderer": {
                                                                        "text": { "runs": [{ "text": "Taylor Swift" }] }
                                                                    }
                                                                }
                                                            ]
                                                        }
                                                    }]
                                                }
                                            }]
                                        }
                                    },
                                    {
                                        "musicCarouselShelfRenderer": {
                                            "contents": [{
                                                "musicTwoRowItemRenderer": {
                                                    "title": { "runs": [{ "text": "folklore" }] },
                                                    "subtitle": { "runs": [{ "text": "Album • Taylor Swift" }] },
                                                    "navigationEndpoint": {
                                                        "browseEndpoint": { "browseId": "MPREb_folklore" }
                                                    }
                                                }
                                            }]
                                        }
                                    }
                                ]
                            }
                        }
                    }
                }]
            }
        }
    });

    let page = parse_search_response(&fixture);
    assert_eq!(page.tracks.len(), 2);
    assert_eq!(page.tracks[0].video_id, "vid_august_overlay");
    assert_eq!(page.tracks[0].title, "august");
    assert_eq!(page.tracks[1].video_id, "vid_related_cardigan");
    assert_eq!(page.cards.len(), 1);
    assert_eq!(page.cards[0].id, "MPREb_folklore");
    assert_eq!(page.cards[0].title, "folklore");
}

#[test]
fn parses_search_suggestions_queries_and_direct_entities() {
    let fixture = json!({
        "contents": [
            {
                "searchSuggestionsSectionRenderer": {
                    "contents": [
                        {
                            "historySuggestionRenderer": {
                                "suggestion": { "runs": [{ "text": "blue" }, { "text": " yung kai" }] },
                                "navigationEndpoint": {
                                    "searchEndpoint": { "query": "blue yung kai" }
                                }
                            }
                        },
                        {
                            "searchSuggestionRenderer": {
                                "suggestion": { "runs": [{ "text": "blue acoustic" }] },
                                "navigationEndpoint": {
                                    "searchEndpoint": { "query": "blue acoustic" }
                                }
                            }
                        }
                    ]
                }
            },
            {
                "searchSuggestionsSectionRenderer": {
                    "contents": [
                        {
                            "musicResponsiveListItemRenderer": {
                                "playlistItemData": { "videoId": "vid_blue_1" },
                                "flexColumns": [
                                    {
                                        "musicResponsiveListItemFlexColumnRenderer": {
                                            "text": { "runs": [{ "text": "blue" }] }
                                        }
                                    },
                                    {
                                        "musicResponsiveListItemFlexColumnRenderer": {
                                            "text": {
                                                "runs": [
                                                    { "text": "Song" },
                                                    { "text": " • " },
                                                    { "text": "yung kai" },
                                                    { "text": " • " },
                                                    { "text": "959M plays" }
                                                ]
                                            }
                                        }
                                    }
                                ]
                            }
                        },
                        {
                            "musicResponsiveListItemRenderer": {
                                "navigationEndpoint": {
                                    "browseEndpoint": { "browseId": "UC_blue_artist" }
                                },
                                "flexColumns": [
                                    {
                                        "musicResponsiveListItemFlexColumnRenderer": {
                                            "text": { "runs": [{ "text": "Blue" }] }
                                        }
                                    },
                                    {
                                        "musicResponsiveListItemFlexColumnRenderer": {
                                            "text": { "runs": [{ "text": "Artist • 9.75M monthly audience" }] }
                                        }
                                    }
                                ]
                            }
                        }
                    ]
                }
            }
        ]
    });

    let sug = parse_search_suggestions(&fixture);
    assert_eq!(sug.queries.len(), 2);
    assert_eq!(sug.queries[0].query, "blue yung kai");
    assert!(sug.queries[0].is_history);
    assert_eq!(sug.queries[1].query, "blue acoustic");
    assert!(!sug.queries[1].is_history);
    assert_eq!(sug.items.len(), 2);
    match &sug.items[0] {
        SearchSuggestionItem::Track(t) => {
            assert_eq!(t.video_id, "vid_blue_1");
            assert_eq!(t.title, "blue");
            assert_eq!(t.artists, vec!["yung kai"]);
        }
        _ => panic!("expected track suggestion"),
    }
    match &sug.items[1] {
        SearchSuggestionItem::Card(c) => {
            assert_eq!(c.id, "UC_blue_artist");
            assert_eq!(c.title, "Blue");
        }
        _ => panic!("expected card suggestion"),
    }

    let complete = json!(["clarity", ["clarity zedd", "clarity lyrics", "clarity slowed"]]);
    let fallback = parse_youtube_complete_suggestions(&complete);
    assert_eq!(fallback.len(), 3);
    assert_eq!(fallback[0].query, "clarity zedd");
}

#[test]
fn listen_again_keeps_mix_and_song_two_row_items_in_same_card_shelf() {
    let fixture = json!({
        "contents": {
            "singleColumnBrowseResultsRenderer": {
                "tabs": [{
                    "tabRenderer": {
                        "content": {
                            "sectionListRenderer": {
                                "contents": [{
                                    "musicCarouselShelfRenderer": {
                                        "header": {
                                            "musicCarouselShelfBasicHeaderRenderer": {
                                                "title": { "runs": [{ "text": "Listen again" }] }
                                            }
                                        },
                                        "contents": [
                                            {
                                                "musicTwoRowItemRenderer": {
                                                    "title": { "runs": [{ "text": "Replay Mix" }] },
                                                    "subtitle": { "runs": [{ "text": "Mix • YouTube Music" }] },
                                                    "navigationEndpoint": {
                                                        "browseEndpoint": { "browseId": "VLRDCLAK5uy" }
                                                    }
                                                }
                                            },
                                            {
                                                "musicTwoRowItemRenderer": {
                                                    "title": { "runs": [{ "text": "Clarity (feat. Foxes)" }] },
                                                    "subtitle": { "runs": [{ "text": "Song • Zedd" }] },
                                                    "navigationEndpoint": {
                                                        "watchEndpoint": { "videoId": "vid_clarity_1" }
                                                    }
                                                }
                                            }
                                        ]
                                    }
                                }]
                            }
                        }
                    }
                }]
            }
        }
    });

    let feed = parse_home_or_explore(&fixture);
    assert_eq!(feed.card_shelves.len(), 1);
    assert_eq!(feed.card_shelves[0].title, "Listen again");
    assert_eq!(feed.card_shelves[0].cards.len(), 2);
    assert!(!feed.card_shelves[0].cards[0].is_video);
    assert!(feed.card_shelves[0].cards[1].is_video);
    assert_eq!(feed.card_shelves[0].cards[1].id, "vid_clarity_1");
}

#[test]
fn parses_collection_detail_header_metadata_and_tracks() {
    let fixture = json!({
        "contents": {
            "twoColumnBrowseResultsRenderer": {
                "tabs": [{
                    "tabRenderer": {
                        "content": {
                            "sectionListRenderer": {
                                "contents": [{
                                    "musicResponsiveHeaderRenderer": {
                                        "title": { "runs": [{ "text": "Replay Mix" }] },
                                        "subtitle": { "runs": [{ "text": "YouTube Music" }] },
                                        "secondSubtitle": { "runs": [{ "text": "100 songs • 6 hr, 14 min" }] },
                                        "description": {
                                            "musicDescriptionShelfRenderer": {
                                                "description": { "runs": [{ "text": "Songs you listen to most." }] }
                                            }
                                        },
                                        "thumbnail": {
                                            "musicThumbnailRenderer": {
                                                "thumbnail": {
                                                    "thumbnails": [{ "url": "https://lh3.googleusercontent.com/abc=w120-h120", "width": 120, "height": 120 }]
                                                }
                                            }
                                        }
                                    }
                                }]
                            }
                        }
                    }
                }],
                "secondaryContents": {
                    "sectionListRenderer": {
                        "contents": [{
                            "musicPlaylistShelfRenderer": {
                                "contents": [
                                    {
                                        "musicResponsiveListItemRenderer": {
                                            "playlistItemData": {
                                                "videoId": "vid_rep_1",
                                                "playlistSetVideoId": "SET_VID_001"
                                            },
                                            "flexColumns": [
                                                { "musicResponsiveListItemFlexColumnRenderer": { "text": { "runs": [{ "text": "Nobody Gets Me" }] } } },
                                                { "musicResponsiveListItemFlexColumnRenderer": { "text": { "runs": [{ "text": "SZA" }] } } },
                                                { "musicResponsiveListItemFlexColumnRenderer": { "text": { "runs": [{ "text": "SOS" }] } } }
                                            ],
                                            "fixedColumns": [
                                                { "musicResponsiveListItemFixedColumnRenderer": { "text": { "runs": [{ "text": "3:01" }] } } }
                                            ]
                                        }
                                    },
                                    {
                                        "musicResponsiveListItemRenderer": {
                                            "playlistItemData": { "videoId": "vid_rep_2" },
                                            "flexColumns": [
                                                { "musicResponsiveListItemFlexColumnRenderer": { "text": { "runs": [{ "text": "Pelangi" }] } } },
                                                { "musicResponsiveListItemFlexColumnRenderer": { "text": { "runs": [{ "text": "HIVI!" }] } } }
                                            ],
                                            "fixedColumns": [
                                                { "musicResponsiveListItemFixedColumnRenderer": { "text": { "runs": [{ "text": "3:39" }] } } }
                                            ]
                                        }
                                    }
                                ]
                            }
                        }]
                    }
                }
            }
        }
    });

    let detail = parse_collection_detail(&fixture, "VLRDCLAK5uy_replay");
    assert_eq!(detail.kind_label, "MIX");
    assert_eq!(detail.title, "Replay Mix");
    assert_eq!(detail.subtitle, "YouTube Music");
    assert_eq!(detail.second_subtitle, "100 songs • 6 hr, 14 min");
    assert_eq!(detail.description, "Songs you listen to most.");
    assert!(detail.thumbnail_url.as_deref().unwrap().contains("w256"));
    assert_eq!(detail.tracks.len(), 2);
    assert_eq!(detail.tracks[0].title, "Nobody Gets Me");
    assert_eq!(detail.tracks[0].album.as_deref(), Some("SOS"));
    assert_eq!(detail.tracks[1].album, None);
    assert!(detail.is_editable);
    assert_eq!(
        detail.set_video_ids.get("vid_rep_1").map(String::as_str),
        Some("SET_VID_001")
    );
}

#[test]
fn parses_artist_detail_header_latest_release_top_songs_discography_and_related() {
    let fixture = json!({
        "header": {
            "musicImmersiveHeaderRenderer": {
                "title": { "runs": [{ "text": "YOASOBI" }] },
                "description": { "runs": [{ "text": "Japanese music duo turning novels into music." }] },
                "monthlyListenerCount": { "runs": [{ "text": "18.4M monthly audience" }] },
                "subscriptionButton": {
                    "subscribeButtonRenderer": {
                        "channelId": "UCvpredjG93ifbCP1Y77JyFA",
                        "subscribed": true,
                        "longSubscriberCountText": { "runs": [{ "text": "7.1M subscribers" }] }
                    }
                },
                "playButton": {
                    "buttonRenderer": {
                        "navigationEndpoint": {
                            "watchEndpoint": { "playlistId": "OLAK5uy_shuffle_yoasobi" }
                        }
                    }
                },
                "startRadioButton": {
                    "buttonRenderer": {
                        "navigationEndpoint": {
                            "watchEndpoint": { "playlistId": "RDEM_yoasobi_radio" }
                        }
                    }
                },
                "thumbnail": {
                    "musicThumbnailRenderer": {
                        "thumbnail": {
                            "thumbnails": [{ "url": "https://lh3.googleusercontent.com/yoasobi=w544-h544", "width": 544, "height": 544 }]
                        }
                    }
                }
            }
        },
        "contents": {
            "singleColumnBrowseResultsRenderer": {
                "tabs": [{
                    "tabRenderer": {
                        "content": {
                            "sectionListRenderer": {
                                "contents": [
                                    {
                                        "musicShelfRenderer": {
                                            "title": { "runs": [{ "text": "Songs" }] },
                                            "bottomEndpoint": {
                                                "browseEndpoint": { "browseId": "VLOLAK5uy_all_songs" }
                                            },
                                            "contents": [
                                                {
                                                    "musicResponsiveListItemRenderer": {
                                                        "playlistItemData": { "videoId": "vid_idol" },
                                                        "flexColumns": [
                                                            { "musicResponsiveListItemFlexColumnRenderer": { "text": { "runs": [{ "text": "Idol" }] } } },
                                                            { "musicResponsiveListItemFlexColumnRenderer": { "text": { "runs": [{ "text": "YOASOBI" }] } } },
                                                            { "musicResponsiveListItemFlexColumnRenderer": { "text": { "runs": [{ "text": "THE BOOK 3" }] } } }
                                                        ],
                                                        "fixedColumns": [
                                                            { "musicResponsiveListItemFixedColumnRenderer": { "text": { "runs": [{ "text": "3:33" }] } } }
                                                        ]
                                                    }
                                                }
                                            ]
                                        }
                                    },
                                    {
                                        "musicCarouselShelfRenderer": {
                                            "header": {
                                                "musicCarouselShelfBasicHeaderRenderer": {
                                                    "title": { "runs": [{ "text": "Albums" }] },
                                                    "moreContentButton": {
                                                        "buttonRenderer": {
                                                            "navigationEndpoint": {
                                                                "browseEndpoint": { "browseId": "MPAD_albums" }
                                                            }
                                                        }
                                                    }
                                                }
                                            },
                                            "contents": [
                                                {
                                                    "musicTwoRowItemRenderer": {
                                                        "title": { "runs": [{ "text": "THE BOOK 3" }] },
                                                        "subtitle": { "runs": [{ "text": "Album • 2023" }] },
                                                        "navigationEndpoint": { "browseEndpoint": { "browseId": "MPREb_book3" } }
                                                    }
                                                },
                                                {
                                                    "musicTwoRowItemRenderer": {
                                                        "title": { "runs": [{ "text": "THE BOOK 4" }] },
                                                        "subtitle": { "runs": [{ "text": "Album • 2025" }] },
                                                        "navigationEndpoint": { "browseEndpoint": { "browseId": "MPREb_book4" } }
                                                    }
                                                }
                                            ]
                                        }
                                    },
                                    {
                                        "musicCarouselShelfRenderer": {
                                            "header": {
                                                "musicCarouselShelfBasicHeaderRenderer": {
                                                    "title": { "runs": [{ "text": "Singles & EPs" }] }
                                                }
                                            },
                                            "contents": [
                                                {
                                                    "musicTwoRowItemRenderer": {
                                                        "title": { "runs": [{ "text": "Undead" }] },
                                                        "subtitle": { "runs": [{ "text": "Single • 2024" }] },
                                                        "navigationEndpoint": { "browseEndpoint": { "browseId": "MPREb_undead" } }
                                                    }
                                                }
                                            ]
                                        }
                                    },
                                    {
                                        "musicCarouselShelfRenderer": {
                                            "header": {
                                                "musicCarouselShelfBasicHeaderRenderer": {
                                                    "title": { "runs": [{ "text": "Fans might also like" }] }
                                                }
                                            },
                                            "contents": [
                                                {
                                                    "musicTwoRowItemRenderer": {
                                                        "title": { "runs": [{ "text": "Yorushika" }] },
                                                        "subtitle": { "runs": [{ "text": "3.1M subscribers" }] },
                                                        "navigationEndpoint": { "browseEndpoint": { "browseId": "UC_yorushika" } }
                                                    }
                                                }
                                            ]
                                        }
                                    }
                                ]
                            }
                        }
                    }
                }]
            }
        }
    });

    let artist = super::parse::parse_artist_detail(&fixture, "UCvpredjG93ifbCP1Y77JyFA");
    assert_eq!(artist.name, "YOASOBI");
    assert_eq!(artist.subscriber_count, "7.1M subscribers");
    assert_eq!(artist.monthly_listeners, "18.4M monthly audience");
    assert!(artist.subscribed);
    assert_eq!(artist.radio_playlist_id.as_deref(), Some("RDEM_yoasobi_radio"));
    assert_eq!(artist.shuffle_playlist_id.as_deref(), Some("OLAK5uy_shuffle_yoasobi"));
    assert_eq!(artist.top_songs_browse_id.as_deref(), Some("VLOLAK5uy_all_songs"));
    assert_eq!(artist.top_songs.len(), 1);
    assert_eq!(artist.top_songs[0].title, "Idol");
    assert_eq!(artist.albums.len(), 2);
    assert_eq!(artist.singles.len(), 1);
    assert_eq!(artist.related_artists.len(), 1);
    assert_eq!(artist.related_artists[0].id, "UC_yorushika");
    // Newest release automatically spotlights the 2025 album over 2024 single and 2023 album!
    assert_eq!(
        artist.latest_release.as_ref().map(|c| c.id.as_str()),
        Some("MPREb_book4")
    );
}

#[test]
fn parses_flat_item_section_search_and_inherits_artist_card_metadata() {
    let fixture = json!({
        "contents": {
            "tabbedSearchResultsRenderer": {
                "tabs": [{
                    "tabRenderer": {
                        "content": {
                            "sectionListRenderer": {
                                "contents": [
                                    {
                                        "musicCardShelfRenderer": {
                                            "title": { "runs": [{ "text": "Taylor Swift" }] },
                                            "subtitle": { "runs": [{ "text": "Artist • 511M monthly audience" }] },
                                            "onTap": { "browseEndpoint": { "browseId": "UCqECaJ8Gagnn7YCbPEzWH6g" } },
                                            "contents": [
                                                {
                                                    "musicResponsiveListItemRenderer": {
                                                        "playlistItemData": { "videoId": "vid_sub_1" },
                                                        "flexColumns": [
                                                            { "musicResponsiveListItemFlexColumnRenderer": { "text": { "runs": [{ "text": "Love Story" }] } } },
                                                            { "musicResponsiveListItemFlexColumnRenderer": { "text": { "runs": [{ "text": "Song • 3:56" }] } } }
                                                        ]
                                                    }
                                                }
                                            ]
                                        }
                                    },
                                    {
                                        "itemSectionRenderer": {
                                            "contents": [{
                                                "musicResponsiveListItemRenderer": {
                                                    "navigationEndpoint": { "browseEndpoint": { "browseId": "VLRDCLAK_eras" } },
                                                    "flexColumns": [
                                                        { "musicResponsiveListItemFlexColumnRenderer": { "text": { "runs": [{ "text": "Eras Setlist" }] } } },
                                                        { "musicResponsiveListItemFlexColumnRenderer": { "text": { "runs": [{ "text": "Playlist • YouTube Music" }] } } }
                                                    ]
                                                }
                                            }]
                                        }
                                    },
                                    {
                                        "itemSectionRenderer": {
                                            "contents": [{
                                                "musicResponsiveListItemRenderer": {
                                                    "playlistItemData": { "videoId": "vid_ugc_1" },
                                                    "flexColumns": [
                                                        { "musicResponsiveListItemFlexColumnRenderer": { "text": { "runs": [{ "text": "Lyric Video" }] } } },
                                                        { "musicResponsiveListItemFlexColumnRenderer": { "text": { "runs": [{ "text": "Video" }, { "text": " • " }, { "text": "FanChannel" }] } } }
                                                    ]
                                                }
                                            }]
                                        }
                                    },
                                    {
                                        "itemSectionRenderer": {
                                            "contents": [{
                                                "musicResponsiveListItemRenderer": {
                                                    "playlistItemData": { "videoId": "vid_song_1" },
                                                    "flexColumns": [
                                                        { "musicResponsiveListItemFlexColumnRenderer": { "text": { "runs": [{ "text": "Cruel Summer" }] } } },
                                                        { "musicResponsiveListItemFlexColumnRenderer": { "text": { "runs": [{ "text": "Song" }, { "text": " • " }, { "text": "Taylor Swift" }] } } },
                                                        { "musicResponsiveListItemFlexColumnRenderer": { "text": { "runs": [{ "text": "711M plays" }] } } },
                                                        { "musicResponsiveListItemFlexColumnRenderer": { "text": { "runs": [{
                                                            "text": "Lover",
                                                            "navigationEndpoint": {
                                                                "browseEndpoint": {
                                                                    "browseEndpointContextSupportedConfigs": {
                                                                        "browseEndpointContextMusicConfig": { "pageType": "MUSIC_PAGE_TYPE_ALBUM" }
                                                                    }
                                                                }
                                                            }
                                                        }] } } }
                                                    ]
                                                }
                                            }]
                                        }
                                    },
                                    {
                                        "itemSectionRenderer": {
                                            "contents": [{
                                                "musicResponsiveListItemRenderer": {
                                                    "playlistItemData": { "videoId": "vid_ep_1" },
                                                    "flexColumns": [
                                                        { "musicResponsiveListItemFlexColumnRenderer": { "text": { "runs": [{ "text": "Gossip Podcast" }] } } },
                                                        { "musicResponsiveListItemFlexColumnRenderer": { "text": { "runs": [{ "text": "Episode" }, { "text": " • " }, { "text": "News" }] } } }
                                                    ]
                                                }
                                            }]
                                        }
                                    }
                                ]
                            }
                        }
                    }
                }]
            }
        }
    });

    let page = parse_search_response(&fixture);
    assert!(page.top_result_is_card);
    assert_eq!(page.cards.len(), 2);
    assert_eq!(page.cards[0].id, "UCqECaJ8Gagnn7YCbPEzWH6g");
    assert_eq!(page.cards[1].id, "VLRDCLAK_eras");
    // Podcast episode filtered out; official songs prioritized ahead of UGC videos!
    assert_eq!(page.tracks.len(), 3);
    assert_eq!(page.tracks[0].video_id, "vid_song_1");
    assert_eq!(page.tracks[0].album.as_deref(), Some("Lover"));
    // Sub-track under Taylor Swift card inherits "Taylor Swift" instead of falling back to "YouTube Music"
    assert_eq!(page.tracks[1].video_id, "vid_sub_1");
    assert_eq!(page.tracks[1].artists, vec!["Taylor Swift"]);
    assert_eq!(page.tracks[2].video_id, "vid_ugc_1");
}
