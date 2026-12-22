//! Extraction strategies.
//!
//! Primary strategy: Instagram's public embed page (`/p/<shortcode>/embed/`),
//! which returns SSR HTML containing a `contextJSON` blob with a signed
//! `video_url`. The User-Agent is load-bearing: desktop Chrome gets the login
//! wall, while mobile/crawler/plain clients receive the media payload.
//!
//! Fallbacks: logged-out Polaris GraphQL, legacy shortcode GraphQL, and the
//! private media API. When all browserless strategies fail (or withhold the
//! video), a headless Chromium fallback loads the real permalink and captures
//! the media URL from the browser's network traffic and DOM.

use std::collections::HashMap;
use std::sync::Arc;

use serde::Deserialize;
use serde_json::{json, Value};

use crate::config::Settings;
use crate::errors::ApiError;
use crate::headless::HeadlessBrowser;
use crate::http::{headers_from_pairs, Fetcher, ProxyMode};
use crate::media::{
    earliest_expiry, media_from_graphql, parse_media_api_item, MediaInfo, MediaItem, VIDEO,
};
use crate::shortcodes::Target;
use crate::useragents::{api_headers, embed_headers};

const EMBED_URL: &str = "https://www.instagram.com/p/{shortcode}/embed/";
const HOME_URL: &str = "https://www.instagram.com/";
const GRAPHQL_URL: &str = "https://www.instagram.com/api/graphql";
const GRAPHQL_RULING_URL: &str = "https://i.instagram.com/api/v1/web/get_ruling_for_content/?content_type=MEDIA&target_id={media_id}";
const POLARIS_QUERY_NAME: &str = "PolarisLoggedOutDesktopWWWPostRootContentQuery";
const POLARIS_DOC_ID: &str = "27130156389949648";
const LEGACY_GRAPHQL_URL: &str = "https://www.instagram.com/graphql/query/";
const LEGACY_GRAPHQL_DOC_ID: &str = "8845758582119845";
const PRIVATE_MEDIA_API: &str = "https://i.instagram.com/api/v1/media/{media_id}/info/";

const CONTEXT_KEY: &str = "\"contextJSON\":";
const LSD_PATTERNS: [&str; 2] = [
    "[\"LSD\",[],{\"token\":\"",
    "\"LSD\",[],{\"token\":\"",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EmbedState {
    Ok,
    NoContext,
    Missing,
}

#[derive(Debug, Clone)]
pub struct EmbedOutcome {
    pub state: EmbedState,
    pub info: Option<MediaInfo>,
    pub gated: bool,
}

fn no_context() -> EmbedOutcome {
    EmbedOutcome {
        state: EmbedState::NoContext,
        info: None,
        gated: false,
    }
}

fn missing() -> EmbedOutcome {
    EmbedOutcome {
        state: EmbedState::Missing,
        info: None,
        gated: false,
    }
}

/// Parse the `shortcode_media` object out of an embed page.
pub fn parse_embed_html(html: &str, extractor_name: &str) -> EmbedOutcome {
    if html.is_empty() {
        return no_context();
    }
    let Some(index) = html.find(CONTEXT_KEY) else {
        return no_context();
    };
    let rest = &html[index + CONTEXT_KEY.len()..];
    let mut deserializer = serde_json::Deserializer::from_str(rest);
    let raw = match Value::deserialize(&mut deserializer) {
        Ok(value) => value,
        Err(_) => return no_context(),
    };
    if raw.is_null() {
        return missing();
    }

    let context = if let Value::String(inner) = raw {
        match serde_json::from_str::<Value>(&inner) {
            Ok(value) => value,
            Err(_) => return no_context(),
        }
    } else {
        raw
    };

    let media = context
        .get("gql_data")
        .and_then(|gql| gql.get("shortcode_media"));
    let Some(media) = media.filter(|m| !m.is_null()) else {
        return missing();
    };

    let (info, gated) = media_from_graphql(media, extractor_name);
    EmbedOutcome {
        state: EmbedState::Ok,
        info: Some(info),
        gated,
    }
}

pub struct Extractor {
    settings: Settings,
    fetcher: Arc<Fetcher>,
    headless: HeadlessBrowser,
}

impl Extractor {
    pub fn new(settings: Settings, fetcher: Arc<Fetcher>) -> Self {
        let headless = HeadlessBrowser::new(settings.clone());
        Self {
            settings,
            fetcher,
            headless,
        }
    }

    pub fn headless_available(&self) -> bool {
        self.headless.available()
    }

    pub fn headless_path(&self) -> Option<&str> {
        self.headless.path()
    }

    pub async fn extract(&self, target: &Target) -> Result<MediaInfo, ApiError> {
        let mut errors: Vec<ApiError> = Vec::new();
        let mut info: Option<MediaInfo> = None;
        let mut gated_info: Option<MediaInfo> = None;
        let mut definitive_not_found = false;

        match self.extract_from_embed(target).await {
            Ok((Some(candidate), gated)) => {
                if !candidate.items.is_empty() {
                    return Ok(candidate);
                }
                info = Some(candidate);
                gated_info = gated;
            }
            Ok((None, gated)) => {
                gated_info = gated;
            }
            Err(err) if err.is_rate_limited() => return Err(err),
            Err(err) if err.is_not_found() => {
                definitive_not_found = true;
                errors.push(err);
            }
            Err(err) => errors.push(err),
        }

        // The embed's "missing" verdict is definitive for the browserless
        // strategies, but the headless fallback still gets a chance to confirm
        // (and to rescue age/region-gated real links).
        if !definitive_not_found {
            if let Some(mut candidate) = self.extract_from_polaris(target).await? {
                if candidate.has_video() {
                    fill_target(&mut candidate, target);
                    return Ok(candidate);
                }
                remember_candidate(&mut info, &mut gated_info, candidate);
            }
            if let Some(mut candidate) = self.extract_from_legacy_graphql(target).await? {
                if candidate.has_video() {
                    fill_target(&mut candidate, target);
                    return Ok(candidate);
                }
                remember_candidate(&mut info, &mut gated_info, candidate);
            }
            if let Some(mut candidate) = self.extract_from_media_api(target).await? {
                if candidate.has_video() {
                    fill_target(&mut candidate, target);
                    return Ok(candidate);
                }
                remember_candidate(&mut info, &mut gated_info, candidate);
            }
            // Any fallback error was converted into Ok(None) inside the helper
            // below (except rate limits, which short-circuit).
        }

        if let Some(candidate) = &info {
            if !candidate.items.is_empty()
                && (candidate.has_video()
                    || !matches!(candidate.kind.as_str(), "reel" | "video" | "tv"))
            {
                return Ok(candidate.clone());
            }
        }

        if self.settings.headless_enabled && self.headless.available() {
            let cookies: Vec<(String, String)> = self
                .fetcher
                .session_cookies(HOME_URL)
                .into_iter()
                .collect();
            match self.headless.extract(target, &cookies).await {
                Ok(Some(mut candidate)) => {
                    fill_target(&mut candidate, target);
                    if !candidate.items.is_empty() {
                        return Ok(candidate);
                    }
                }
                Ok(None) => {}
                Err(err) => {
                    tracing::debug!("headless failed for {}: {}", target.shortcode, err);
                    errors.push(err);
                }
            }
        }

        if let Some(candidate) = info {
            if !candidate.items.is_empty() {
                return Ok(candidate);
            }
        }

        if definitive_not_found {
            if let Some(err) = errors.iter().find(|e| e.is_not_found()) {
                return Err(err.clone());
            }
        }

        Err(self.explain(errors, target, gated_info))
    }

    async fn extract_from_embed(
        &self,
        target: &Target,
    ) -> Result<(Option<MediaInfo>, Option<MediaInfo>), ApiError> {
        let url = EMBED_URL.replace("{shortcode}", &target.shortcode);
        let agents = self.fetcher.user_agents();
        let attempts = self
            .settings
            .ua_attempts
            .max(1)
            .min(agents.len().max(1));
        let mut last_error: Option<ApiError> = None;
        let mut gated_info: Option<MediaInfo> = None;

        for index in 0..attempts {
            let user_agent = self.fetcher.user_agent(index);
            let headers = headers_from_pairs(embed_headers(&user_agent, HOME_URL));
            let response = match self
                .fetcher
                .get(&url, &headers, ProxyMode::Auto, Some(1))
                .await
            {
                Ok(response) => response,
                Err(err) if err.is_rate_limited() => return Err(err),
                Err(err) if matches!(err.error, "blocked" | "upstream") => {
                    last_error = Some(err);
                    continue;
                }
                Err(err) => return Err(err),
            };
            let text = response.text().await.map_err(|_| {
                ApiError::upstream("Could not read the embed response from Instagram.")
            })?;
            let outcome = parse_embed_html(&text, "embed");

            match outcome.state {
                EmbedState::Missing => {
                    return Err(ApiError::not_found(format!(
                        "Instagram reports no post for shortcode {}.",
                        target.shortcode
                    )));
                }
                EmbedState::NoContext => {
                    last_error = Some(ApiError::blocked(
                        "Instagram served the login-wall embed page (no contextJSON).",
                    ));
                    continue;
                }
                EmbedState::Ok => {
                    let Some(mut info) = outcome.info else {
                        continue;
                    };
                    fill_target(&mut info, target);
                    if !info.items.is_empty() {
                        return Ok((Some(info), gated_info));
                    }
                    if outcome.gated {
                        gated_info = Some(info);
                    }
                }
            }
        }

        self.fetcher.rotate_user_agent();
        if gated_info.is_some() {
            return Ok((None, gated_info));
        }
        if let Some(err) = last_error {
            return Err(err);
        }
        Ok((None, None))
    }

    async fn extract_from_polaris(&self, target: &Target) -> Result<Option<MediaInfo>, ApiError> {
        let user_agent = self.fetcher.user_agent(0);
        let homepage = match self
            .fetcher
            .get(
                HOME_URL,
                &headers_from_pairs(embed_headers(&user_agent, HOME_URL)),
                ProxyMode::Auto,
                Some(1),
            )
            .await
        {
            Ok(response) => response,
            Err(err) if err.is_rate_limited() => return Err(err),
            Err(err) => {
                tracing::debug!("polaris homepage failed: {}", err);
                return Ok(None);
            }
        };
        let html = homepage.text().await.unwrap_or_default();
        let Some(lsd) = extract_lsd_token(&html) else {
            return Ok(None);
        };
        let cookies = self.fetcher.session_cookies(HOME_URL);
        let Some(csrf) = cookies.get("csrftoken").cloned() else {
            return Ok(None);
        };

        let ruling = match self
            .fetcher
            .get(
                &GRAPHQL_RULING_URL.replace("{media_id}", &target.media_id),
                &headers_from_pairs(api_headers(&user_agent, HOME_URL)),
                ProxyMode::Auto,
                Some(1),
            )
            .await
        {
            Ok(response) => response,
            Err(err) if err.is_rate_limited() => return Err(err),
            Err(err) => {
                tracing::debug!("polaris ruling failed: {}", err);
                return Ok(None);
            }
        };
        let ruling_body: Value = match ruling.json().await {
            Ok(body) => body,
            Err(_) => return Ok(None),
        };
        if ruling_body.get("status").and_then(Value::as_str) != Some("ok") {
            tracing::debug!("anonymous access not granted for {}", target.shortcode);
            return Ok(None);
        }

        let mut pairs = api_headers(
            &user_agent,
            &format!("https://www.instagram.com/reel/{}/", target.shortcode),
        );
        pairs.extend([
            ("X-FB-Friendly-Name".into(), POLARIS_QUERY_NAME.into()),
            ("X-CSRFToken".into(), csrf),
            ("X-FB-LSD".into(), lsd.clone()),
            ("X-Requested-With".into(), "XMLHttpRequest".into()),
        ]);
        let headers = headers_from_pairs(pairs);
        let variables = json!({ "media_id": target.media_id }).to_string();
        let form: Vec<(&str, String)> = vec![
            ("lsd", lsd),
            ("fb_api_caller_class", "RelayModern".into()),
            ("fb_api_req_friendly_name", POLARIS_QUERY_NAME.into()),
            ("server_timestamps", "true".into()),
            ("variables", variables),
            ("doc_id", POLARIS_DOC_ID.into()),
        ];
        let response = match self
            .fetcher
            .post_form(GRAPHQL_URL, &headers, &form, ProxyMode::Auto, Some(1))
            .await
        {
            Ok(response) => response,
            Err(err) if err.is_rate_limited() => return Err(err),
            Err(err) => {
                tracing::debug!("polaris graphql failed: {}", err);
                return Ok(None);
            }
        };
        let body: Value = match response.json().await {
            Ok(body) => body,
            Err(_) => return Ok(None),
        };
        let Some(product) = body
            .get("data")
            .and_then(|d| d.get("xig_polaris_media"))
            .and_then(|m| m.get("if_not_gated_logged_out"))
            .filter(|p| !p.is_null())
        else {
            return Ok(None);
        };
        let (mut info, _) = media_from_graphql(product, "polaris_graphql");
        fill_target(&mut info, target);
        Ok(Some(info))
    }

    async fn extract_from_legacy_graphql(
        &self,
        target: &Target,
    ) -> Result<Option<MediaInfo>, ApiError> {
        let user_agent = self.fetcher.user_agent(0);
        let variables = json!({
            "shortcode": target.shortcode,
            "child_comment_count": 0,
            "fetch_comment_count": 0,
            "parent_comment_count": 0,
            "has_threaded_comments": false,
        });
        let query = url::form_urlencoded::Serializer::new(String::new())
            .append_pair("doc_id", LEGACY_GRAPHQL_DOC_ID)
            .append_pair("variables", &variables.to_string())
            .finish();
        let url = format!("{LEGACY_GRAPHQL_URL}?{query}");
        let mut pairs = api_headers(&user_agent, HOME_URL);
        if let Some(csrf) = self.fetcher.session_cookies(HOME_URL).get("csrftoken").cloned() {
            pairs.push(("X-CSRFToken".into(), csrf));
        }
        pairs.push(("X-Requested-With".into(), "XMLHttpRequest".into()));
        let headers = headers_from_pairs(pairs);
        let response = match self
            .fetcher
            .get(&url, &headers, ProxyMode::Auto, Some(1))
            .await
        {
            Ok(response) => response,
            Err(err) if err.is_rate_limited() => return Err(err),
            Err(err) => {
                tracing::debug!("legacy graphql failed: {}", err);
                return Ok(None);
            }
        };
        let body: Value = match response.json().await {
            Ok(body) => body,
            Err(_) => return Ok(None),
        };
        let Some(media) = body
            .get("data")
            .and_then(|d| d.get("xdt_shortcode_media"))
            .filter(|m| !m.is_null())
        else {
            return Ok(None);
        };
        let (mut info, _) = media_from_graphql(media, "legacy_graphql");
        fill_target(&mut info, target);
        Ok(Some(info))
    }

    async fn extract_from_media_api(&self, target: &Target) -> Result<Option<MediaInfo>, ApiError> {
        let user_agent = self.fetcher.user_agent(0);
        let url = PRIVATE_MEDIA_API.replace("{media_id}", &target.media_id);
        let headers = headers_from_pairs(api_headers(&user_agent, HOME_URL));
        let response = match self
            .fetcher
            .get(&url, &headers, ProxyMode::Auto, Some(1))
            .await
        {
            Ok(response) => response,
            Err(err) if err.is_rate_limited() => return Err(err),
            Err(err) => {
                tracing::debug!("media api failed: {}", err);
                return Ok(None);
            }
        };
        let body: Value = match response.json().await {
            Ok(body) => body,
            Err(_) => return Ok(None),
        };
        let Some(item) = body
            .get("items")
            .and_then(Value::as_array)
            .and_then(|items| items.first())
        else {
            return Ok(None);
        };
        let (mut info, _) = parse_media_api_item(item, "media_api");
        fill_target(&mut info, target);
        Ok(Some(info))
    }

    fn explain(
        &self,
        errors: Vec<ApiError>,
        target: &Target,
        gated_info: Option<MediaInfo>,
    ) -> ApiError {
        if let Some(err) = errors.iter().find(|e| e.is_rate_limited()) {
            return err.clone();
        }
        if let Some(gated) = gated_info {
            if matches!(gated.kind.as_str(), "reel" | "video" | "tv") {
                return ApiError::private(format!(
                    "Instagram withheld the video for {} from logged-out clients \
                     (private, age-restricted or region-locked). A COOKIE_FILE from a \
                     logged-in browser or the headless fallback may help.",
                    target.shortcode
                ));
            }
        }
        for kind in ["blocked", "upstream"] {
            if let Some(err) = errors.iter().rev().find(|e| e.error == kind) {
                return err.clone();
            }
        }
        ApiError::private(format!(
            "No downloadable video found for {}. The post may be private, \
             age-restricted or deleted, or it may be a photo-only post.",
            target.shortcode
        ))
    }
}

fn fill_target(info: &mut MediaInfo, target: &Target) {
    if info.shortcode.is_empty() {
        info.shortcode = target.shortcode.clone();
    }
    if info.media_id.is_empty() {
        info.media_id = target.media_id.clone();
    }
}

fn remember_candidate(
    info: &mut Option<MediaInfo>,
    gated_info: &mut Option<MediaInfo>,
    candidate: MediaInfo,
) {
    if !candidate.items.is_empty() {
        if info.is_none() {
            *info = Some(candidate);
        }
    } else if gated_info.is_none() {
        *gated_info = Some(candidate);
    }
}

fn extract_lsd_token(html: &str) -> Option<String> {
    for pattern in LSD_PATTERNS {
        if let Some(found) = html.find(pattern) {
            let start = found + pattern.len();
            if let Some(offset) = html[start..].find('"') {
                let end = start + offset;
                if end > start {
                    return Some(html[start..end].to_string());
                }
            }
        }
    }
    None
}

/// Small helper for tests / callers that want a video item shape from a URL.
#[allow(dead_code)]
pub fn video_item(url: &str, width: Option<u32>, height: Option<u32>) -> MediaItem {
    let item = MediaItem {
        kind: VIDEO.into(),
        format: "mp4".into(),
        url: url.to_string(),
        width,
        height,
        has_audio: true,
    };
    let _ = earliest_expiry(std::slice::from_ref(&item));
    item
}

#[allow(dead_code)]
fn _keep_imports_used(_: HashMap<String, String>) {}
