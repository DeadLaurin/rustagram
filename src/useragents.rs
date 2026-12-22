//! User-Agent rotation.
//!
//! Instagram's public embed endpoint gates media on User-Agent: desktop Chrome
//! receives the login wall (no `contextJSON`), while mobile Safari, the
//! Instagram app, crawlers and plain clients get the SSR media payload. The
//! default rotation therefore deliberately excludes desktop Chrome profiles.

pub const VERIFIED_USER_AGENTS: &[&str] = &[
    // Mobile Safari — the most "ordinary visitor" profile of the set.
    "Mozilla/5.0 (iPhone; CPU iPhone OS 17_5 like Mac OS X) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/17.5 Mobile/15E148 Safari/604.1",
    // Instagram's own Android app.
    "Instagram 219.0.0.12.117 Android (33/13; 420dpi; 1080x2340; samsung; SM-S918B; dm3q; qcom; en_US; 347567143)",
    // Crawler UAs are served the media payload directly by design.
    "Mozilla/5.0 (compatible; Googlebot/2.1; +http://www.google.com/bot.html)",
    "Mozilla/5.0 (compatible; bingbot/2.0; +http://www.bing.com/bingbot.htm)",
    // Plain clients: last resort, but they work.
    "curl/8.7.1",
];

pub fn embed_headers(user_agent: &str, referer: &str) -> Vec<(String, String)> {
    vec![
        ("User-Agent".into(), user_agent.into()),
        (
            "Accept".into(),
            "text/html,application/xhtml+xml,application/xml;q=0.9,*/*;q=0.8".into(),
        ),
        ("Accept-Language".into(), "en-US,en;q=0.9".into()),
        ("Referer".into(), referer.into()),
        ("Upgrade-Insecure-Requests".into(), "1".into()),
    ]
}

pub fn api_headers(user_agent: &str, referer: &str) -> Vec<(String, String)> {
    vec![
        ("User-Agent".into(), user_agent.into()),
        ("Accept".into(), "*/*".into()),
        ("Accept-Language".into(), "en-US,en;q=0.9".into()),
        ("Origin".into(), "https://www.instagram.com".into()),
        ("Referer".into(), referer.into()),
        ("X-IG-App-ID".into(), "936619743392459".into()),
        ("X-ASBD-ID".into(), "198387".into()),
    ]
}

pub fn media_headers(user_agent: &str) -> Vec<(String, String)> {
    vec![
        ("User-Agent".into(), user_agent.into()),
        ("Accept".into(), "*/*".into()),
        ("Accept-Language".into(), "en-US,en;q=0.9".into()),
        // Keep Range/Content-Length intact (no automatic gzip decoding).
        ("Accept-Encoding".into(), "identity".into()),
        ("Referer".into(), "https://www.instagram.com/".into()),
    ]
}
