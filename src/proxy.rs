//! Streaming Instagram CDN bytes through this server.
//!
//! The proxy is an SSRF boundary: it only fetches HTTPS URLs on Instagram's
//! media CDNs, and must only be handed URLs produced by our extractor. Every
//! redirect hop is re-validated against the allowlist (at most one hop).

use crate::errors::ApiError;
use crate::http::Fetcher;
use crate::safety::{is_allowed_media_url, safe_host};
use url::Url;

const FORWARDED_HEADERS: [&str; 6] = [
    "content-type",
    "content-length",
    "content-range",
    "accept-ranges",
    "etag",
    "last-modified",
];

const MAX_REDIRECTS: usize = 1;

pub struct MediaStream {
    pub response: reqwest::Response,
    pub status: u16,
    pub headers: Vec<(String, String)>,
}

pub async fn open_media_stream(
    fetcher: &Fetcher,
    url: &str,
    user_agent: &str,
    range_header: Option<&str>,
) -> Result<MediaStream, ApiError> {
    let mut target = url.to_string();

    for hop in 0..=MAX_REDIRECTS {
        if !is_allowed_media_url(&target) {
            return Err(ApiError::upstream(format!(
                "Refusing to proxy a non-Instagram-CDN URL (host={}).",
                safe_host(&target).unwrap_or_default()
            )));
        }

        let response = fetcher
            .stream(&target, user_agent, range_header)
            .await
            .map_err(|exc| {
                let kind = if exc.is_timeout() {
                    "timeout"
                } else {
                    "transport error"
                };
                ApiError::upstream(format!("Could not reach the media CDN: {kind}"))
            })?;
        let status = response.status().as_u16();

        if matches!(status, 301 | 302 | 303 | 307 | 308) && hop < MAX_REDIRECTS {
            let location = response
                .headers()
                .get("location")
                .and_then(|v| v.to_str().ok())
                .map(ToString::to_string);
            let Some(location) = location else {
                return Err(ApiError::upstream(
                    "Media CDN redirected without a Location header.",
                ));
            };
            let base = Url::parse(&target)
                .map_err(|_| ApiError::upstream("Invalid media URL while following redirect."))?;
            target = base
                .join(&location)
                .map_err(|_| ApiError::upstream("Invalid redirect location from media CDN."))?
                .to_string();
            continue;
        }

        if (200..300).contains(&status) {
            let headers = FORWARDED_HEADERS
                .iter()
                .filter_map(|name| {
                    response
                        .headers()
                        .get(*name)
                        .and_then(|v| v.to_str().ok())
                        .map(|v| ((*name).to_string(), v.to_string()))
                })
                .collect();
            return Ok(MediaStream {
                response,
                status,
                headers,
            });
        }

        if matches!(status, 401 | 403 | 404 | 410) {
            return Err(ApiError::media_expired(format!(
                "Media CDN rejected the link with HTTP {status} (host={}).",
                safe_host(&target).unwrap_or_default()
            )));
        }
        if status == 429 {
            return Err(ApiError::upstream(
                "Media CDN is rate limiting this server.",
            ));
        }
        return Err(ApiError::upstream(format!(
            "Media CDN returned HTTP {status}."
        )));
    }

    Err(ApiError::upstream(
        "Too many redirects from the media CDN.",
    ))
}
