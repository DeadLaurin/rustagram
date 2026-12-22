//! HTTP surface: uniform errors, API-key auth, rate limiting, caching,
//! browserless + headless extraction, and a host-locked streaming proxy.

use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::Arc;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use axum::extract::rejection::JsonRejection;
use axum::extract::{ConnectInfo, Json, Query, State};
use axum::http::{header, HeaderMap, HeaderValue, StatusCode};
use axum::response::{Html, IntoResponse, Response};
use axum::routing::{get, post};
use axum::Router;
use futures_util::StreamExt;
use serde_json::{json, Map, Value};
use tokio::sync::Semaphore;

use crate::cache::TtlCache;
use crate::config::Settings;
use crate::errors::ApiError;
use crate::extractor::Extractor;
use crate::http::Fetcher;
use crate::media::MediaInfo;
use crate::proxy::open_media_stream;
use crate::ratelimit::RateLimiter;
use crate::safety::media_filename;
use crate::shortcodes::parse_target;
use crate::ui::render_console;
use crate::VERSION;

pub struct AppState {
    pub settings: Settings,
    pub fetcher: Arc<Fetcher>,
    pub extractor: Arc<Extractor>,
    pub cache: Arc<TtlCache>,
    pub limiter: Arc<RateLimiter>,
    pub semaphore: Arc<Semaphore>,
    pub started_at: Instant,
}

impl AppState {
    pub fn new(settings: Settings) -> Result<Self, String> {
        let fetcher = Arc::new(Fetcher::new(&settings)?);
        let extractor = Arc::new(Extractor::new(settings.clone(), fetcher.clone()));
        let cache = Arc::new(TtlCache::new(
            settings.cache_ttl_seconds,
            settings.cache_max_entries,
        ));
        let limiter = Arc::new(RateLimiter::new(settings.rate_limit_per_min, 4096));
        let semaphore = Arc::new(Semaphore::new(settings.max_concurrency.max(1)));
        Ok(Self {
            settings,
            fetcher,
            extractor,
            cache,
            limiter,
            semaphore,
            started_at: Instant::now(),
        })
    }

    pub fn uptime_seconds(&self) -> u64 {
        self.started_at.elapsed().as_secs()
    }
}

pub fn create_router(state: Arc<AppState>) -> Router {
    Router::new()
        .route("/", get(index))
        .route("/ui", get(test_console))
        .route("/health", get(health))
        .route("/api/download", post(download_post).get(download_get))
        .route("/api/info", get(info_get))
        .route("/api/redirect", get(redirect))
        .route("/api/stream", get(stream))
        .route("/api/file", get(file_download))
        .route("/api/shortcut", get(file_download))
        .fallback(not_found_route)
        .with_state(state)
}

// --------------------------------------------------------------------------
// auth / rate limiting
// --------------------------------------------------------------------------

fn presented_key(headers: &HeaderMap, query_key: Option<&str>) -> String {
    if let Some(value) = headers.get("x-api-key").and_then(|v| v.to_str().ok()) {
        let trimmed = value.trim();
        if !trimmed.is_empty() {
            return trimmed.to_string();
        }
    }
    if let Some(value) = headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
    {
        if value
            .get(..7)
            .map(|prefix| prefix.eq_ignore_ascii_case("bearer "))
            .unwrap_or(false)
        {
            let trimmed = value[7..].trim();
            if !trimmed.is_empty() {
                return trimmed.to_string();
            }
        }
    }
    query_key.unwrap_or("").trim().to_string()
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (x, y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

fn authorize(
    state: &AppState,
    headers: &HeaderMap,
    query_key: Option<&str>,
) -> Result<String, ApiError> {
    let principal = if !state.settings.api_keys.is_empty() {
        let presented = presented_key(headers, query_key);
        if presented.is_empty() {
            return Err(ApiError::unauthorized());
        }
        let mut matched = false;
        for candidate in &state.settings.api_keys {
            if constant_time_eq(presented.as_bytes(), candidate.as_bytes()) {
                matched = true;
            }
        }
        if !matched {
            return Err(ApiError::unauthorized());
        }
        presented
    } else {
        "anonymous".to_string()
    };

    let (allowed, retry_after) = state.limiter.check(&principal);
    if !allowed {
        return Err(ApiError::rate_limited(
            format!(
                "Rate limit of {}/min for this key exceeded.",
                state.settings.rate_limit_per_min
            ),
            Some(retry_after),
        ));
    }
    Ok(principal)
}

// --------------------------------------------------------------------------
// resolution + payload helpers
// --------------------------------------------------------------------------

async fn resolve(state: &AppState, url: &str) -> Result<MediaInfo, ApiError> {
    let target = parse_target(url)?;
    if let Some(mut cached) = state.cache.get(&target.shortcode) {
        cached.shortcode = target.shortcode;
        return Ok(cached);
    }

    let _permit = state
        .semaphore
        .acquire()
        .await
        .map_err(|_| ApiError::internal("Server is shutting down."))?;
    let mut info = state.extractor.extract(&target).await?;
    info.shortcode = target.shortcode.clone();
    if info.media_id.is_empty() {
        info.media_id = target.media_id;
    }
    info.cached = false;
    state.cache.set(&info.shortcode, &info);
    Ok(info)
}

fn select_item<'a>(info: &'a MediaInfo, include_images: bool) -> Result<&'a crate::media::MediaItem, ApiError> {
    if info.items.is_empty() {
        return Err(ApiError::no_video(format!(
            "No downloadable media found for {}.",
            info.shortcode
        )));
    }
    if !info.has_video() && !include_images {
        return Err(ApiError::no_video(format!(
            "{} is a photo post with no video. Pass include_images=true to fetch the image instead.",
            info.shortcode
        )));
    }
    info.best_video()
        .ok_or_else(|| ApiError::no_video(format!("No downloadable media found for {}.", info.shortcode)))
}

pub fn build_payload(
    state: &AppState,
    info: &MediaInfo,
    base_url: &str,
    include_images: bool,
) -> Result<Value, ApiError> {
    let item = select_item(info, include_images)?;
    let mut body = info.to_json();
    let title: String = info
        .caption
        .chars()
        .take(state.settings.title_max_chars)
        .collect();
    body["title"] = json!(title);
    body["url"] = json!(item.url);
    body["format"] = json!(item.format);
    body["width"] = json!(item.width);
    body["height"] = json!(item.height);
    body["has_audio"] = json!(item.has_audio);

    let base = base_url.trim_end_matches('/');
    let query = format!("url={}", info.shortcode);
    body["stream_url"] = json!(format!("{base}/api/stream?{query}"));
    body["download_url"] = json!(format!("{base}/api/file?{query}"));
    body["redirect_url"] = json!(format!("{base}/api/redirect?{query}"));
    if let Some(expires_at) = info.expires_at {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs() as i64)
            .unwrap_or(0);
        body["expires_in"] = json!((expires_at - now).max(0));
    }

    let mut out = Map::new();
    out.insert("status".into(), json!("ok"));
    if let Some(obj) = body.as_object() {
        for (key, value) in obj {
            out.insert(key.clone(), value.clone());
        }
    }
    Ok(Value::Object(out))
}

fn base_url(headers: &HeaderMap) -> String {
    let host = headers
        .get(header::HOST)
        .and_then(|v| v.to_str().ok())
        .filter(|s| !s.is_empty())
        .unwrap_or("127.0.0.1:3000");
    let scheme = headers
        .get("x-forwarded-proto")
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.split(',').next())
        .map(str::trim)
        .filter(|s| *s == "http" || *s == "https")
        .unwrap_or("http");
    format!("{scheme}://{host}")
}

fn boolish(value: Option<&String>) -> bool {
    match value {
        Some(v) => matches!(
            v.trim().to_ascii_lowercase().as_str(),
            "1" | "true" | "yes" | "on"
        ),
        None => false,
    }
}

fn add_response_headers(response: &mut Response, info: &MediaInfo) {
    let headers = response.headers_mut();
    let extractor = if info.extractor.is_empty() {
        "cache"
    } else {
        info.extractor.as_str()
    };
    if let Ok(value) = HeaderValue::from_str(extractor) {
        headers.insert("x-rustagram-extractor", value);
    }
    headers.insert(
        "x-rustagram-cache",
        HeaderValue::from_static(if info.cached { "hit" } else { "miss" }),
    );
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
}

fn json_response(status: StatusCode, body: Value, info: &MediaInfo) -> Response {
    let mut response = (status, Json(body)).into_response();
    add_response_headers(&mut response, info);
    response
}

// --------------------------------------------------------------------------
// UI / health / index
// --------------------------------------------------------------------------

fn default_gateway_v4() -> Option<Ipv4Addr> {
    let content = std::fs::read_to_string("/proc/net/route").ok()?;
    for line in content.lines().skip(1) {
        let fields: Vec<&str> = line.split_whitespace().collect();
        if fields.len() >= 3 && fields[1] == "00000000" {
            let raw = u32::from_str_radix(fields[2], 16).ok()?;
            return Some(Ipv4Addr::from(raw.swap_bytes()));
        }
    }
    None
}

fn is_loopback_ui_request(headers: &HeaderMap, peer: SocketAddr) -> bool {
    let host_header = headers
        .get(header::HOST)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    let hostname = if let Some(rest) = host_header.strip_prefix('[') {
        rest.split(']').next().unwrap_or("")
    } else {
        host_header.split(':').next().unwrap_or("")
    };
    if !matches!(hostname, "localhost" | "127.0.0.1" | "::1") {
        return false;
    }
    let ip = peer.ip();
    if ip.is_loopback() {
        return true;
    }
    match ip {
        IpAddr::V4(v4) => default_gateway_v4() == Some(v4),
        IpAddr::V6(_) => false,
    }
}

async fn index(State(state): State<Arc<AppState>>) -> Json<Value> {
    Json(json!({
        "name": "Rustagram",
        "version": VERSION,
        "docs": if state.settings.enable_ui { Some("/ui") } else { None },
        "endpoints": {
            "POST /api/download": "JSON with the direct MP4 URL",
            "GET  /api/download": "same, with ?url=",
            "GET  /api/info": "alias of /api/download",
            "GET  /api/redirect": "302 straight to the MP4",
            "GET  /api/stream": "proxied MP4, seekable, for <video> tags",
            "GET  /api/file": "proxied MP4 as an attachment download",
            "GET  /api/shortcut": "alias of /api/file for iOS Shortcuts",
            "GET  /health": "health, no auth"
        },
        "auth": "x-api-key header, Authorization: Bearer, or ?key= for header-less clients",
        "test_console": if state.settings.enable_ui { Some("/ui") } else { None }
    }))
}

async fn test_console(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
) -> Result<Response, ApiError> {
    if !state.settings.enable_ui {
        return Err(ApiError::invalid_url(
            "The test console is disabled (RUSTAGRAM_ENABLE_UI=0).",
        ));
    }
    let mut embedded = String::new();
    if state.settings.embed_ui_key
        && !state.settings.api_keys.is_empty()
        && is_loopback_ui_request(&headers, peer)
    {
        embedded = state.settings.api_keys[0].clone();
    }
    let html = render_console(&embedded);
    let mut response = Html(html).into_response();
    let h = response.headers_mut();
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    h.insert(header::REFERRER_POLICY, HeaderValue::from_static("no-referrer"));
    h.insert(
        "x-content-type-options",
        HeaderValue::from_static("nosniff"),
    );
    Ok(response)
}

async fn health(State(state): State<Arc<AppState>>) -> Json<Value> {
    Json(json!({
        "status": "ok",
        "version": VERSION,
        "uptime_seconds": state.uptime_seconds(),
        "cache": state.cache.stats(),
        "concurrency": state.settings.max_concurrency,
        "user_agents": state.settings.effective_user_agents().len(),
        "proxies": state.settings.proxies.len(),
        "cookie_session": state.settings.cookie_file.is_some(),
        "headless": {
            "enabled": state.settings.headless_enabled,
            "available": state.extractor.headless_available(),
        }
    }))
}

// --------------------------------------------------------------------------
// API handlers
// --------------------------------------------------------------------------

async fn download_post(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    body: Result<Json<Value>, JsonRejection>,
) -> Result<Response, ApiError> {
    authorize(&state, &headers, None)?;
    let Ok(Json(payload)) = body else {
        return Err(ApiError::invalid_url(
            "Request body is not valid JSON with a 'url' field.",
        ));
    };
    let Some(url) = payload.get("url").and_then(Value::as_str) else {
        return Err(ApiError::invalid_url(
            "Request body is not valid JSON with a 'url' field.",
        ));
    };
    let include_images = payload
        .get("include_images")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let info = resolve(&state, url).await?;
    let body = build_payload(&state, &info, &base_url(&headers), include_images)?;
    Ok(json_response(StatusCode::OK, body, &info))
}

async fn download_get(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
) -> Result<Response, ApiError> {
    let key = query.get("key").map(String::as_str);
    authorize(&state, &headers, key)?;
    let url = query.get("url").map(String::as_str).unwrap_or("");
    if url.is_empty() {
        return Err(ApiError::invalid_url("Pass ?url=<instagram reel url>."));
    }
    let include_images = boolish(query.get("include_images"));
    let info = resolve(&state, url).await?;
    let body = build_payload(&state, &info, &base_url(&headers), include_images)?;
    Ok(json_response(StatusCode::OK, body, &info))
}

async fn info_get(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
) -> Result<Response, ApiError> {
    let key = query.get("key").map(String::as_str);
    authorize(&state, &headers, key)?;
    let url = query.get("url").map(String::as_str).unwrap_or("");
    if url.is_empty() {
        return Err(ApiError::invalid_url("Pass ?url=<instagram reel url>."));
    }
    let include_images = boolish(query.get("include_images"));
    let info = resolve(&state, url).await?;
    let body = build_payload(&state, &info, &base_url(&headers), include_images)?;
    Ok(json_response(StatusCode::OK, body, &info))
}

async fn redirect(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
) -> Result<Response, ApiError> {
    let key = query.get("key").map(String::as_str);
    authorize(&state, &headers, key)?;
    let url = query.get("url").map(String::as_str).unwrap_or("");
    if url.is_empty() {
        return Err(ApiError::invalid_url("Pass ?url=<instagram reel url>."));
    }
    let include_images = boolish(query.get("include_images"));
    let info = resolve(&state, url).await?;
    let item = select_item(&info, include_images)?;
    let location = HeaderValue::from_str(&item.url)
        .map_err(|_| ApiError::upstream("Media URL is not a valid redirect target."))?;
    let mut response = Response::new(axum::body::Body::empty());
    *response.status_mut() = StatusCode::FOUND;
    response.headers_mut().insert(header::LOCATION, location);
    Ok(response)
}

async fn stream(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
) -> Result<Response, ApiError> {
    proxy_media(state, headers, query, false).await
}

async fn file_download(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
) -> Result<Response, ApiError> {
    proxy_media(state, headers, query, true).await
}

async fn proxy_media(
    state: Arc<AppState>,
    headers: HeaderMap,
    query: HashMap<String, String>,
    as_attachment: bool,
) -> Result<Response, ApiError> {
    let key = query.get("key").map(String::as_str);
    authorize(&state, &headers, key)?;
    let url = query.get("url").map(String::as_str).unwrap_or("");
    if url.is_empty() {
        return Err(ApiError::invalid_url("Pass ?url=<instagram reel url>."));
    }
    let include_images = boolish(query.get("include_images"));
    let info = resolve(&state, url).await?;
    let item = select_item(&info, include_images)?.clone();
    let range = headers
        .get(header::RANGE)
        .and_then(|v| v.to_str().ok())
        .map(ToString::to_string);
    let media_stream = open_media_stream(
        &state.fetcher,
        &item.url,
        &state.fetcher.user_agent(0),
        range.as_deref(),
    )
    .await?;

    let mut out_headers = HeaderMap::new();
    for (name, value) in &media_stream.headers {
        if let (Ok(name), Ok(value)) = (
            header::HeaderName::from_bytes(name.as_bytes()),
            HeaderValue::from_str(value),
        ) {
            out_headers.insert(name, value);
        }
    }
    if !out_headers.contains_key(header::CONTENT_TYPE) {
        let content_type = if item.format == "mp4" {
            "video/mp4"
        } else {
            "image/jpeg"
        };
        out_headers.insert(header::CONTENT_TYPE, HeaderValue::from_static(content_type));
    }
    out_headers.insert(header::ACCEPT_RANGES, HeaderValue::from_static("bytes"));
    if as_attachment {
        let filename = media_filename(&info.uploader, &info.shortcode, &item.format);
        if let Ok(value) = HeaderValue::from_str(&format!("attachment; filename=\"{filename}\"")) {
            out_headers.insert(header::CONTENT_DISPOSITION, value);
        }
    }
    let extractor = if info.extractor.is_empty() {
        "cache"
    } else {
        info.extractor.as_str()
    };
    if let Ok(value) = HeaderValue::from_str(extractor) {
        out_headers.insert("x-rustagram-extractor", value);
    }
    out_headers.insert(
        "x-rustagram-cache",
        HeaderValue::from_static(if info.cached { "hit" } else { "miss" }),
    );
    out_headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));

    let status = StatusCode::from_u16(media_stream.status).unwrap_or(StatusCode::OK);
    let body_stream = media_stream.response.bytes_stream().map(|result| {
        result.map_err(|err| std::io::Error::new(std::io::ErrorKind::Other, err))
    });
    let mut response = Response::new(axum::body::Body::from_stream(body_stream));
    *response.status_mut() = status;
    *response.headers_mut() = out_headers;
    Ok(response)
}

async fn not_found_route() -> ApiError {
    ApiError::not_found("Route not found.")
}

// Keep the parse_target import reachable for downstream users of the module.
#[allow(dead_code)]
fn _parse_target_is_used(value: &str) -> Result<crate::shortcodes::Target, ApiError> {
    parse_target(value)
}
