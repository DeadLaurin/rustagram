use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::json;

use rustagram::auth::safe_next;
use rustagram::cache::TtlCache;
use rustagram::config::load_settings;
use rustagram::extractor::{parse_embed_html, EmbedState};
use rustagram::http::{cookie_map, parse_netscape_cookies};
use rustagram::media::{
    media_from_graphql, parse_cdn_expiry, parse_media_api_item, MediaInfo, MediaItem,
};
use rustagram::ratelimit::RateLimiter;
use rustagram::safety::{is_allowed_media_url, media_filename, sanitize};
use rustagram::shortcodes::{media_id_to_shortcode, parse_target, shortcode_to_media_id};
use rustagram::useragents::VERIFIED_USER_AGENTS;

const EMBED_REEL: &str = include_str!("fixtures/embed_reel.html");
const EMBED_GATED: &str = include_str!("fixtures/embed_gated.html");
const EMBED_MISSING: &str = include_str!("fixtures/embed_missing.html");
const EMBED_LOGINWALL: &str = include_str!("fixtures/embed_loginwall.html");

// ---------------------------------------------------------------- shortcodes ---

#[test]
fn shortcode_conversion_round_trips() {
    assert_eq!(shortcode_to_media_id("DRU4smMj0cu").unwrap(), "3770888143290451758");
    assert_eq!(media_id_to_shortcode("3770888143290451758"), "DRU4smMj0cu");
    assert!(shortcode_to_media_id("bad!").is_err());
    assert_eq!(media_id_to_shortcode("not-a-number"), "");
}

#[test]
fn parse_target_accepts_urls_share_links_and_bare_codes() {
    let cases = [
        "https://www.instagram.com/reel/DRU4smMj0cu/",
        "https://www.instagram.com/reel/DRU4smMj0cu/?igsh=abc123",
        "https://instagram.com/someuser/reel/DRU4smMj0cu/",
        "https://www.instagram.com/p/DRU4smMj0cu/",
        "https://instagr.am/tv/DRU4smMj0cu/",
        "instagram.com/reels/DRU4smMj0cu/",
    ];
    for case in cases {
        let target = parse_target(case).unwrap_or_else(|e| panic!("{case}: {e}"));
        assert_eq!(target.shortcode, "DRU4smMj0cu");
        assert_eq!(target.origin, "permalink");
    }

    let bare = parse_target("  DRU4smMj0cu  ").unwrap();
    assert_eq!(bare.shortcode, "DRU4smMj0cu");
    assert_eq!(bare.origin, "bare_shortcode");

    let wrapped = parse_target(
        "https://l.instagram.com/?u=https%3A%2F%2Fwww.instagram.com%2Freel%2FDRU4smMj0cu%2F%3Figsh%3Dabc&e=xyz",
    )
    .unwrap();
    assert_eq!(wrapped.shortcode, "DRU4smMj0cu");
}

#[test]
fn parse_target_rejects_non_instagram_and_unsupported_pages() {
    for value in [
        "",
        "https://example.com/reel/DRU4smMj0cu/",
        "https://www.instagram.com/reels/audio/123456/",
        "https://www.instagram.com/stories/someone/123/",
        "https://www.instagram.com/justaprofile/",
        "not a url at all",
    ] {
        assert!(parse_target(value).is_err(), "should reject {value:?}");
    }
}

// --------------------------------------------------------------- embed parsing ---

#[test]
fn parses_real_reel_fixture() {
    let outcome = parse_embed_html(EMBED_REEL, "embed");
    assert_eq!(outcome.state, EmbedState::Ok);
    assert!(!outcome.gated);
    let info = outcome.info.expect("info");
    assert_eq!(info.shortcode, "DRU4smMj0cu");
    assert_eq!(info.media_id, "3770888143290451758");
    assert_eq!(info.uploader, "yuumi_cat9");
    assert_eq!(info.kind, "reel");
    assert!((info.duration.unwrap() - 27.469).abs() < 0.001);
    assert!(info.thumbnail.as_deref().unwrap().starts_with("https://"));
    assert!(info.caption.contains('\u{a0}'));
    assert!(info.has_video());
    let video = info.best_video().unwrap();
    assert_eq!(video.format, "mp4");
    assert!(video.has_audio);
    assert_eq!(video.width, Some(640));
    assert_eq!(video.height, Some(1136));
    assert!(video.url.contains(".mp4"));
    let expiry = parse_cdn_expiry(&video.url);
    assert!(expiry.is_some());
    assert_eq!(info.expires_at, expiry);
}

#[test]
fn gated_reel_does_not_fall_back_to_cover_image() {
    let outcome = parse_embed_html(EMBED_GATED, "embed");
    assert_eq!(outcome.state, EmbedState::Ok);
    assert!(outcome.gated);
    let info = outcome.info.unwrap();
    assert!(info.items.is_empty());
    assert_eq!(info.kind, "reel");
    assert!(info.thumbnail.is_some());
}

#[test]
fn missing_and_loginwall_states() {
    assert_eq!(parse_embed_html(EMBED_MISSING, "embed").state, EmbedState::Missing);
    assert_eq!(parse_embed_html(EMBED_LOGINWALL, "embed").state, EmbedState::NoContext);
    assert_eq!(parse_embed_html("", "embed").state, EmbedState::NoContext);
    assert_eq!(parse_embed_html("<html>nope</html>", "embed").state, EmbedState::NoContext);
    assert_eq!(parse_embed_html("{\"contextJSON\":", "embed").state, EmbedState::NoContext);
}

#[test]
fn parses_mixed_carousel_and_dimensionless_video() {
    let media = json!({
        "__typename": "GraphSidecar",
        "shortcode": "CAROUSEL001",
        "owner": {"username": "someone"},
        "edge_media_to_caption": {"edges": [{"node": {"text": "two things"}}]},
        "edge_sidecar_to_children": {
            "edges": [
                {"node": {"__typename": "GraphImage", "display_url": "https://cdn/img.jpg",
                          "dimensions": {"width": 1080, "height": 1080}}},
                {"node": {"__typename": "GraphVideo", "is_video": true, "video_url": "https://cdn/vid.mp4",
                          "dimensions": {"width": 720, "height": 1280}}}
            ]
        }
    });
    let (info, gated) = media_from_graphql(&media, "test");
    assert!(!gated);
    assert_eq!(info.kind, "carousel");
    let kinds: Vec<&str> = info.items.iter().map(|i| i.kind.as_str()).collect();
    assert_eq!(kinds, vec!["image", "video"]);
    assert_eq!(info.best_video().unwrap().url, "https://cdn/vid.mp4");
    assert!(info.best_video().unwrap().has_audio);

    let no_dims = json!({
        "shortcode": "NODIMS00000",
        "owner": {"username": "x"},
        "is_video": true,
        "video_url": "https://cdn/vid.mp4"
    });
    let (info, _) = media_from_graphql(&no_dims, "test");
    let best = info.best_video().unwrap();
    assert_eq!(best.area(), 0);
    assert_eq!(best.url, "https://cdn/vid.mp4");
}

#[test]
fn prefers_audio_and_larger_area() {
    let media = json!({
        "shortcode": "PICKBEST000",
        "owner": {"username": "x"},
        "is_video": true,
        "video_url": "https://cdn/small.mp4",
        "dimensions": {"width": 100, "height": 100}
    });
    let (mut info, _) = media_from_graphql(&media, "test");
    info.items.push(MediaItem {
        kind: "video".into(),
        format: "mp4".into(),
        url: "https://cdn/big.mp4".into(),
        width: Some(1080),
        height: Some(1920),
        has_audio: true,
    });
    assert_eq!(info.best_video().unwrap().url, "https://cdn/big.mp4");
}

#[test]
fn parses_private_media_api_item() {
    let item = json!({
        "pk": "3770888143290451758",
        "code": "DRU4smMj0cu",
        "user": {"username": "yuumi_cat9"},
        "caption": {"text": "hello"},
        "video_duration": 12.5,
        "video_versions": [
            {"url": "https://cdn/low.mp4", "width": 480, "height": 852},
            {"url": "https://cdn/high.mp4", "width": 720, "height": 1280}
        ],
        "image_versions2": {"candidates": [{"url": "https://cdn/thumb.jpg",
                                            "width": 200, "height": 355}]}
    });
    let (info, gated) = parse_media_api_item(&item, "media_api");
    assert!(!gated);
    assert_eq!(info.kind, "video");
    assert_eq!(info.shortcode, "DRU4smMj0cu");
    assert_eq!(info.uploader, "yuumi_cat9");
    assert_eq!(info.thumbnail.as_deref(), Some("https://cdn/thumb.jpg"));
    assert_eq!(info.best_video().unwrap().url, "https://cdn/high.mp4");
}

#[test]
fn cdn_expiry_parsing() {
    assert_eq!(
        parse_cdn_expiry("https://x.cdninstagram.com/v/a.mp4?oh=1&oe=6AAF77DF"),
        Some(0x6AAF77DF)
    );
    assert_eq!(
        parse_cdn_expiry("https://x.cdninstagram.com/v/a.mp4?oe=deadbeef&oh=1"),
        Some(0xDEADBEEF)
    );
    assert_eq!(parse_cdn_expiry("https://x.cdninstagram.com/v/a.mp4?oh=1"), None);
    assert_eq!(parse_cdn_expiry("https://x.cdninstagram.com/v/a.mp4?oe=notahex"), None);
    assert_eq!(parse_cdn_expiry("https://x.cdninstagram.com/v/a.mp4?oe=1"), None);
    assert_eq!(parse_cdn_expiry(""), None);
}

// ------------------------------------------------------------------ security ---

#[test]
fn ssrf_allowlist_blocks_non_cdn_targets() {
    assert!(is_allowed_media_url("https://scontent.cdninstagram.com/v/a.mp4"));
    assert!(is_allowed_media_url("https://scontent.xx.fbcdn.net/v/a.mp4"));
    assert!(is_allowed_media_url("https://scontent.cdninstagram.com:443/v/a.mp4"));

    for bad in [
        "http://scontent.cdninstagram.com/v/a.mp4",
        "https://169.254.169.254/latest/meta-data/",
        "https://localhost/v/a.mp4",
        "https://cdninstagram.com.evil.com/v/a.mp4",
        "https://evilcdninstagram.com/v/a.mp4",
        "https://user:pass@scontent.cdninstagram.com/v/a.mp4",
        "https://scontent.cdninstagram.com\\@169.254.169.254/v",
        "https://scontent.cdninstagram.com:8443/v/a.mp4",
        "file:///etc/passwd",
        "",
    ] {
        assert!(!is_allowed_media_url(bad), "should reject {bad:?}");
    }
}

#[test]
fn filenames_are_header_safe() {
    assert_eq!(media_filename("yuumi_cat9", "DRU4smMj0cu", "mp4"), "yuumi_cat9-DRU4smMj0cu.mp4");
    let hostile = media_filename("bad\"\r\nuser/../", "code\"", "mp4");
    assert!(!hostile.contains('"'));
    assert!(!hostile.contains('\r'));
    assert!(!hostile.contains('\n'));
    assert!(!hostile.contains('/'));
    assert!(hostile.ends_with(".mp4"));
    assert_eq!(sanitize("a/b\\c d", 60), "abcd");
    assert_eq!(media_filename("", "", "jpg"), "instagram-media.jpg");
}

#[test]
fn default_user_agents_exclude_desktop_chrome() {
    for agent in VERIFIED_USER_AGENTS {
        if agent.contains("Windows NT") || agent.contains("Macintosh") {
            assert!(
                agent.contains("Mobile") || agent.to_ascii_lowercase().contains("bot"),
                "{agent}"
            );
        }
    }
}

#[test]
fn netscape_cookie_parser() {
    let content = "# Netscape HTTP Cookie File\n\n\
        .instagram.com\tTRUE\t/\tTRUE\t1999999999\tcsrftoken\tTOKEN123\n\
        #HttpOnly_.instagram.com\tTRUE\t/\tTRUE\t1999999999\tsessionid\tSESSION456\n";
    let cookies = parse_netscape_cookies(content);
    let map = cookie_map(&cookies);
    assert_eq!(map.get("csrftoken").map(String::as_str), Some("TOKEN123"));
    assert_eq!(map.get("sessionid").map(String::as_str), Some("SESSION456"));
    assert!(cookies[1].http_only);
}

// --------------------------------------------------------------------- cache ---

fn sample_info(shortcode: &str, expires_at: Option<i64>) -> MediaInfo {
    MediaInfo {
        shortcode: shortcode.into(),
        media_id: String::new(),
        kind: "reel".into(),
        uploader: "unknown".into(),
        caption: String::new(),
        duration: None,
        thumbnail: None,
        view_count: None,
        items: vec![MediaItem {
            kind: "video".into(),
            format: "mp4".into(),
            url: "https://scontent.cdninstagram.com/x.mp4".into(),
            width: Some(640),
            height: Some(1136),
            has_audio: true,
        }],
        extractor: "embed".into(),
        expires_at,
        cached: false,
    }
}

#[test]
fn cache_round_trip_returns_copy_and_expires() {
    let cache = TtlCache::new(60, 4);
    cache.set("ABC", &sample_info("ABC", None));
    let mut hit = cache.get("ABC").unwrap();
    assert!(hit.cached);
    hit.uploader = "tampered".into();
    hit.items.clear();
    let again = cache.get("ABC").unwrap();
    assert_eq!(again.uploader, "unknown");
    assert_eq!(again.items.len(), 1);
    assert!(cache.get("nope").is_none());

    let disabled = TtlCache::new(0, 4);
    disabled.set("ABC", &sample_info("ABC", None));
    assert!(disabled.get("ABC").is_none());
}

#[test]
fn cache_never_outlives_cdn_signature() {
    let cache = TtlCache::new(3600, 4);
    let soon = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64
        + 100;
    cache.set("ABC", &sample_info("ABC", Some(soon)));
    assert_eq!(cache.size(), 1);
    let expired = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64
        - 5;
    cache.set("OLD", &sample_info("OLD", Some(expired)));
    assert_eq!(cache.size(), 1);
}

#[test]
fn cache_evicts_least_recently_used() {
    let cache = TtlCache::new(60, 2);
    cache.set("A", &sample_info("A", None));
    cache.set("B", &sample_info("B", None));
    let _ = cache.get("A");
    cache.set("C", &sample_info("C", None));
    assert!(cache.get("B").is_none());
    assert!(cache.get("A").is_some());
    assert!(cache.get("C").is_some());
}

// --------------------------------------------------------------- rate limiter ---

#[test]
fn rate_limiter_is_per_key_and_can_be_disabled() {
    let limiter = RateLimiter::new(2, 100);
    assert_eq!(limiter.check("k").0, true);
    assert_eq!(limiter.check("k").0, true);
    let (allowed, retry_after) = limiter.check("k");
    assert!(!allowed);
    assert!(retry_after > 0.0 && retry_after <= 60.0);
    assert!(limiter.check("other").0);

    let disabled = RateLimiter::new(0, 100);
    for _ in 0..5 {
        assert!(disabled.check("k").0);
    }
}

// -------------------------------------------------------------------- config ---

#[test]
fn config_env_loading_and_validation() {
    let names = [
        "API_KEYS",
        "IDLAPI_API_KEYS",
        "RUSTAGRAM_API_KEYS",
        "IDLAPI_ALLOW_ANONYMOUS",
        "RUSTAGRAM_ALLOW_ANONYMOUS",
        "ALLOW_ANONYMOUS",
        "PORT",
        "IDLAPI_PORT",
        "RUSTAGRAM_PORT",
        "CACHE_TTL_SECONDS",
        "RATE_LIMIT_PER_MIN",
        "PROXIES",
        "COOKIE_FILE",
        "RUSTAGRAM_REQUEST_TIMEOUT",
        "RUSTAGRAM_PASSWORD",
        "APP_PASSWORD",
        "IDLAPI_PASSWORD",
        "RUSTAGRAM_SESSION_TTL_SECONDS",
        "SESSION_TTL_SECONDS",
    ];
    let saved: Vec<(String, Option<String>)> = names
        .iter()
        .map(|name| (name.to_string(), std::env::var(name).ok()))
        .collect();
    for name in names {
        std::env::remove_var(name);
    }

    assert!(load_settings(None, true).is_err());

    std::env::set_var("RUSTAGRAM_ALLOW_ANONYMOUS", "1");
    let anon = load_settings(None, true).unwrap();
    assert!(anon.api_keys.is_empty());
    std::env::remove_var("RUSTAGRAM_ALLOW_ANONYMOUS");

    std::env::set_var("API_KEYS", "a,b , c");
    std::env::set_var("PORT", "8080");
    std::env::set_var("CACHE_TTL_SECONDS", "90");
    std::env::set_var("RATE_LIMIT_PER_MIN", "7");
    std::env::set_var("PROXIES", "http://p1:1, http://p2:2");
    std::env::set_var("COOKIE_FILE", "/tmp/cookies.txt");
    std::env::set_var("RUSTAGRAM_REQUEST_TIMEOUT", "12.5");
    let settings = load_settings(None, true).unwrap();
    assert_eq!(settings.api_keys, vec!["a", "b", "c"]);
    assert_eq!(settings.port, 8080);
    assert_eq!(settings.cache_ttl_seconds, 90);
    assert_eq!(settings.rate_limit_per_min, 7);
    assert_eq!(settings.proxies, vec!["http://p1:1", "http://p2:2"]);
    assert_eq!(settings.cookie_file.as_deref(), Some("/tmp/cookies.txt"));
    assert_eq!(settings.request_timeout, 12.5);

    std::env::set_var("PORT", "not-a-port");
    assert!(load_settings(None, true).is_err());

    // Password-only mode is a valid alternative to API keys.
    for name in ["API_KEYS", "PORT", "RUSTAGRAM_ALLOW_ANONYMOUS"] {
        std::env::remove_var(name);
    }
    std::env::set_var("RUSTAGRAM_PASSWORD", "s3cret");
    let password_settings = load_settings(None, true).unwrap();
    assert_eq!(password_settings.password.as_deref(), Some("s3cret"));
    assert!(password_settings.api_keys.is_empty());
    std::env::remove_var("RUSTAGRAM_PASSWORD");

    // restore
    for (name, value) in saved {
        match value {
            Some(value) => std::env::set_var(name, value),
            None => std::env::remove_var(name),
        }
    }
}

#[test]
fn safe_next_only_allows_same_origin_paths() {
    assert_eq!(safe_next(Some("/ui")), "/ui");
    assert_eq!(safe_next(Some("/ui?x=1")), "/ui?x=1");
    assert_eq!(safe_next(Some("//evil.example")), "/ui");
    assert_eq!(safe_next(Some("https://evil.example")), "/ui");
    assert_eq!(safe_next(Some("\\\\evil")), "/ui");
    assert_eq!(safe_next(None), "/ui");
}

#[test]
fn shipped_env_example_refuses_to_start_without_keys() {
    let example = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/.env.example")).unwrap();
    let tmp = std::env::temp_dir().join(format!("rustagram-env-{}.env", std::process::id()));
    std::fs::write(&tmp, example).unwrap();
    let saved: Vec<(String, Option<String>)> = [
        "API_KEYS",
        "IDLAPI_API_KEYS",
        "RUSTAGRAM_API_KEYS",
        "IDLAPI_ALLOW_ANONYMOUS",
        "RUSTAGRAM_ALLOW_ANONYMOUS",
        "ALLOW_ANONYMOUS",
        "RUSTAGRAM_PASSWORD",
        "APP_PASSWORD",
        "IDLAPI_PASSWORD",
    ]
    .iter()
    .map(|name| (name.to_string(), std::env::var(name).ok()))
    .collect();
    for (name, _) in &saved {
        std::env::remove_var(name);
    }
    let result = load_settings(Some(&tmp), true);
    let _ = std::fs::remove_file(&tmp);
    for (name, value) in saved {
        match value {
            Some(value) => std::env::set_var(name, value),
            None => std::env::remove_var(name),
        }
    }
    assert!(result.is_err());
}
