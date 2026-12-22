//! Instagram URL parsing.

use crate::errors::ApiError;
use percent_encoding::percent_decode_str;
use url::Url;

pub const SHORTCODE_ALPHABET: &str = "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";

const INSTAGRAM_HOST_SUFFIXES: &[&str] = &["instagram.com", "instagr.am"];
const MEDIA_MARKERS: &[&str] = &["p", "reel", "reels", "tv"];
const TRIM_CHARS: &str = " \t\r\n\"'`<>()[]{}.,;:!?";

#[derive(Debug, Clone)]
pub struct Target {
    pub raw: String,
    pub shortcode: String,
    pub media_id: String,
    pub kind: String,
    pub origin: String,
}

pub fn shortcode_to_media_id(shortcode: &str) -> Result<String, ApiError> {
    let mut media_id: u128 = 0;
    for ch in shortcode.chars() {
        let index = SHORTCODE_ALPHABET
            .find(ch)
            .ok_or_else(|| ApiError::invalid_url(format!("Malformed shortcode: {shortcode:?}")))?;
        media_id = media_id * 64 + index as u128;
    }
    Ok(media_id.to_string())
}

pub fn media_id_to_shortcode(media_id: &str) -> String {
    let raw = media_id.split('_').next().unwrap_or("");
    let Ok(mut value) = raw.parse::<u128>() else {
        return String::new();
    };
    if value == 0 {
        return String::new();
    }
    let alphabet: Vec<char> = SHORTCODE_ALPHABET.chars().collect();
    let mut out = String::new();
    while value > 0 {
        let rem = (value % 64) as usize;
        value /= 64;
        out.insert(0, alphabet[rem]);
    }
    out
}

fn clean(value: &str) -> String {
    value
        .trim()
        .trim_matches(|c| TRIM_CHARS.contains(c))
        .trim()
        .to_string()
}

fn is_instagram_host(host: &str) -> bool {
    let host = host.to_ascii_lowercase();
    let host = host.trim_start_matches('.');
    if host.is_empty() {
        return false;
    }
    INSTAGRAM_HOST_SUFFIXES
        .iter()
        .any(|suffix| host == *suffix || host.ends_with(&format!(".{suffix}")))
}

fn is_shortcode(value: &str) -> bool {
    (5..=20).contains(&value.len())
        && value
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
}

fn extract_from_path(path: &str) -> (Option<String>, String) {
    let segments: Vec<&str> = path.split('/').filter(|s| !s.is_empty()).collect();
    if segments.is_empty() {
        return (None, "unknown".into());
    }
    let lowered: Vec<String> = segments.iter().map(|s| s.to_ascii_lowercase()).collect();

    if lowered.iter().any(|s| s == "audio") && lowered.iter().any(|s| s == "reels") {
        return (None, "audio".into());
    }

    for (position, segment) in lowered.iter().enumerate() {
        if MEDIA_MARKERS.contains(&segment.as_str()) && position + 1 < segments.len() {
            let shortcode = segments[position + 1].to_string();
            let kind = if segment == "reel" || segment == "reels" {
                "reel"
            } else {
                segment.as_str()
            };
            return (Some(shortcode), kind.to_string());
        }
    }
    (None, "unknown".into())
}

fn parse_url_target(raw: &str, candidate: &str, depth: usize) -> Result<Target, ApiError> {
    if depth > 2 {
        return Err(ApiError::invalid_url("Too many nested Instagram share links."));
    }
    let parts = Url::parse(candidate)
        .map_err(|e| ApiError::invalid_url(format!("Could not parse URL: {e}")))?;
    let host = parts.host_str().unwrap_or("").to_ascii_lowercase();
    if !is_instagram_host(&host) {
        return Err(ApiError::invalid_url(format!(
            "Only instagram.com post, reel and tv links are supported (got host {host:?})."
        )));
    }

    // `l.instagram.com/?u=<encoded real url>` share wrappers.
    if host == "l.instagram.com" {
        for (key, value) in parts.query_pairs() {
            if key == "u" {
                let decoded = percent_decode_str(&value).decode_utf8_lossy().to_string();
                let nested = if decoded.contains("://") {
                    decoded
                } else {
                    format!("https://{decoded}")
                };
                return parse_url_target(raw, &nested, depth + 1);
            }
        }
    }

    let (shortcode, kind) = extract_from_path(parts.path());
    if kind == "audio" {
        return Err(ApiError::invalid_url(
            "Instagram audio pages do not contain a video.",
        ));
    }
    let Some(shortcode) = shortcode else {
        let lowered = parts.path().to_ascii_lowercase();
        if lowered.contains("/stories/") {
            return Err(ApiError::invalid_url(
                "Stories and highlights require an authenticated account.",
            ));
        }
        return Err(ApiError::invalid_url(
            "Could not find a post shortcode. Expected /p/<code>/, /reel/<code>/ or /tv/<code>/.",
        ));
    };
    if !is_shortcode(&shortcode) {
        return Err(ApiError::invalid_url(format!(
            "Malformed shortcode: {shortcode:?}"
        )));
    }
    let media_id = shortcode_to_media_id(&shortcode)?;
    Ok(Target {
        raw: raw.to_string(),
        shortcode,
        media_id,
        kind,
        origin: "permalink".into(),
    })
}

/// Parse a URL, share link or bare shortcode into a validated target.
pub fn parse_target(value: &str) -> Result<Target, ApiError> {
    let raw = value.trim();
    let cleaned = clean(raw);
    if cleaned.is_empty() {
        return Err(ApiError::invalid_url("No URL supplied."));
    }

    if !cleaned.contains('/') && !cleaned.contains('.') && is_shortcode(&cleaned) {
        let media_id = shortcode_to_media_id(&cleaned)?;
        return Ok(Target {
            raw: raw.to_string(),
            shortcode: cleaned,
            media_id,
            kind: "unknown".into(),
            origin: "bare_shortcode".into(),
        });
    }

    let candidate = if cleaned.contains("://") {
        cleaned
    } else {
        format!("https://{cleaned}")
    };
    parse_url_target(raw, &candidate, 0)
}
