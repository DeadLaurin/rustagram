//! Security boundaries: which URLs the proxy may fetch, and safe filenames.

use url::Url;

pub const MEDIA_HOST_SUFFIXES: &[&str] = &["cdninstagram.com", "fbcdn.net"];

fn host_matches(host: &str, suffixes: &[&str]) -> bool {
    let host = host.to_ascii_lowercase();
    let host = host.trim_start_matches('.');
    if host.is_empty() {
        return false;
    }
    suffixes
        .iter()
        .any(|suffix| host == *suffix || host.ends_with(&format!(".{suffix}")))
}

/// True only for an HTTPS URL on an Instagram media CDN. Deliberately strict:
/// no userinfo, no backslashes, no non-default port. Checked on every redirect.
pub fn is_allowed_media_url(url: &str) -> bool {
    if url.is_empty() {
        return false;
    }
    let trimmed = url.trim();
    if trimmed.contains('\\') {
        return false;
    }
    let Ok(parts) = Url::parse(trimmed) else {
        return false;
    };
    if parts.scheme() != "https" {
        return false;
    }
    if !parts.username().is_empty() || parts.password().is_some() {
        return false;
    }
    if let Some(port) = parts.port() {
        if port != 443 {
            return false;
        }
    }
    let Some(host) = parts.host_str() else {
        return false;
    };
    if !host_matches(host, MEDIA_HOST_SUFFIXES) {
        return false;
    }
    // A literal '@' in the netloc is never present in a real CDN URL.
    let after_scheme = trimmed.split("://").nth(1).unwrap_or("");
    let authority = after_scheme.split('/').next().unwrap_or("");
    if authority.contains('@') {
        return false;
    }
    true
}

pub fn safe_host(url: &str) -> Option<String> {
    Url::parse(url).ok().and_then(|u| u.host_str().map(ToString::to_string))
}

/// Build a header-safe attachment filename.
pub fn media_filename(uploader: &str, shortcode: &str, fmt: &str) -> String {
    let extension = if fmt == "mp4" { "mp4" } else { "jpg" };
    let handle = sanitize(uploader, 60);
    let handle = if handle.is_empty() {
        "instagram".to_string()
    } else {
        handle
    };
    let base = sanitize(shortcode, 60);
    let base = if base.is_empty() {
        "media".to_string()
    } else {
        base
    };
    format!("{handle}-{base}.{extension}")
}

pub fn sanitize(value: &str, limit: usize) -> String {
    let cleaned: String = value
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
        .take(limit)
        .collect();
    cleaned.trim_matches(|c| c == '.' || c == '_' || c == '-').to_string()
}
