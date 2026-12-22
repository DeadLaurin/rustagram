//! HTTP layer: User-Agent rotation, proxy rotation, retries with backoff,
//! timeouts, cookie loading and streaming.

use std::collections::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use rand::Rng;
use reqwest::cookie::{CookieStore, Jar};
use reqwest::header::{HeaderMap, HeaderName, HeaderValue, CONTENT_TYPE};
use reqwest::redirect::Policy;
use reqwest::{Client, Method, Response, StatusCode};
use url::Url;

use crate::config::Settings;
use crate::errors::ApiError;
use crate::useragents::media_headers;

const LOGIN_MARKERS: &[&str] = &[
    "/accounts/login",
    "/challenge/",
    "/accounts/suspended",
    "/consent/",
];
const BASE_BACKOFF: f64 = 0.5;
const MAX_BACKOFF: f64 = 8.0;

#[derive(Debug, Clone)]
pub struct NetscapeCookie {
    pub domain: String,
    pub path: String,
    pub secure: bool,
    pub expires: Option<i64>,
    pub name: String,
    pub value: String,
    pub http_only: bool,
}

pub fn parse_netscape_cookies(content: &str) -> Vec<NetscapeCookie> {
    let mut cookies = Vec::new();
    for raw_line in content.lines() {
        let mut line = raw_line.trim_end_matches(['\r', '\n']);
        if line.trim().is_empty() {
            continue;
        }
        let mut http_only = false;
        if let Some(rest) = line.strip_prefix("#HttpOnly_") {
            http_only = true;
            line = rest;
        } else if line.starts_with('#') {
            continue;
        }
        let parts: Vec<&str> = line.split('\t').collect();
        if parts.len() < 7 {
            continue;
        }
        let expires = if parts[4].parse::<i64>().ok().unwrap_or(0) > 0 {
            parts[4].parse::<i64>().ok()
        } else {
            None
        };
        cookies.push(NetscapeCookie {
            domain: parts[0].to_string(),
            path: parts[2].to_string(),
            secure: parts[3].eq_ignore_ascii_case("TRUE"),
            expires,
            name: parts[5].to_string(),
            value: parts[6].to_string(),
            http_only,
        });
    }
    cookies
}

pub fn load_netscape_cookies(path: &str) -> Vec<NetscapeCookie> {
    let Ok(content) = std::fs::read_to_string(path) else {
        return Vec::new();
    };
    parse_netscape_cookies(&content)
}

pub fn cookie_map(cookies: &[NetscapeCookie]) -> HashMap<String, String> {
    cookies
        .iter()
        .map(|c| (c.name.clone(), c.value.clone()))
        .collect()
}

pub fn headers_from_pairs(pairs: impl IntoIterator<Item = (String, String)>) -> HeaderMap {
    let mut headers = HeaderMap::new();
    for (name, value) in pairs {
        if let (Ok(name), Ok(value)) = (
            HeaderName::from_bytes(name.as_bytes()),
            HeaderValue::from_str(&value),
        ) {
            headers.insert(name, value);
        }
    }
    headers
}

#[derive(Debug, Clone, Copy)]
pub enum ProxyMode {
    Auto,
    Direct,
}

struct ClientEntry {
    client: Client,
}

pub struct Fetcher {
    settings: Settings,
    clients: Vec<ClientEntry>,
    jar: Arc<Jar>,
    ua_cursor: AtomicUsize,
    proxy_cursor: AtomicUsize,
    initial_cookies: Vec<NetscapeCookie>,
}

impl Fetcher {
    pub fn new(settings: &Settings) -> Result<Self, String> {
        let jar = Arc::new(Jar::default());
        let initial_cookies = settings
            .cookie_file
            .as_deref()
            .map(load_netscape_cookies)
            .unwrap_or_default();
        if settings.cookie_file.is_some() && initial_cookies.is_empty() {
            tracing::warn!(
                "COOKIE_FILE={} produced no cookies",
                settings.cookie_file.as_deref().unwrap_or("")
            );
        }
        let instagram = Url::parse("https://www.instagram.com/").expect("valid url");
        for cookie in &initial_cookies {
            let mut spec = format!("{}={}; Path={}", cookie.name, cookie.value, cookie.path);
            if !cookie.domain.is_empty() {
                spec.push_str(&format!("; Domain={}", cookie.domain));
            }
            if cookie.secure {
                spec.push_str("; Secure");
            }
            jar.add_cookie_str(&spec, &instagram);
        }

        let mut clients = Vec::new();
        clients.push(ClientEntry {
            client: build_client(settings, &jar, None)?,
        });
        for proxy in &settings.proxies {
            match build_client(settings, &jar, Some(proxy)) {
                Ok(client) => clients.push(ClientEntry { client }),
                Err(err) => {
                    tracing::warn!("Ignoring unusable proxy {}: {}", proxy, err);
                }
            }
        }

        Ok(Self {
            settings: settings.clone(),
            clients,
            jar,
            ua_cursor: AtomicUsize::new(0),
            proxy_cursor: AtomicUsize::new(0),
            initial_cookies,
        })
    }

    pub fn settings(&self) -> &Settings {
        &self.settings
    }

    pub fn user_agents(&self) -> Vec<String> {
        self.settings.effective_user_agents()
    }

    pub fn user_agent(&self, offset: usize) -> String {
        let agents = self.user_agents();
        if agents.is_empty() {
            return "curl/8.7.1".into();
        }
        let index = (self.ua_cursor.load(Ordering::Relaxed) + offset) % agents.len();
        agents[index].clone()
    }

    pub fn rotate_user_agent(&self) -> String {
        self.ua_cursor.fetch_add(1, Ordering::Relaxed);
        self.user_agent(0)
    }

    fn client_for(&self, mode: ProxyMode) -> &Client {
        match mode {
            ProxyMode::Direct => &self.clients[0].client,
            ProxyMode::Auto => {
                let proxy_count = self.clients.len().saturating_sub(1);
                if proxy_count == 0 {
                    &self.clients[0].client
                } else {
                    let cursor = self.proxy_cursor.fetch_add(1, Ordering::Relaxed);
                    &self.clients[1 + (cursor % proxy_count)].client
                }
            }
        }
    }

    fn backoff(attempt: u32) -> f64 {
        let delay = (BASE_BACKOFF * 2_f64.powi(attempt as i32)).min(MAX_BACKOFF);
        delay * (0.5 + rand::thread_rng().gen::<f64>() / 2.0)
    }

    fn retry_after(response: &Response) -> Option<f64> {
        let raw = response.headers().get("retry-after")?.to_str().ok()?;
        raw.parse::<f64>().ok().map(|s| s.min(MAX_BACKOFF * 2.0))
    }

    fn is_login_wall(response: &Response) -> bool {
        let Some(location) = response.headers().get("location") else {
            return false;
        };
        let Ok(location) = location.to_str() else {
            return false;
        };
        let lower = location.to_ascii_lowercase();
        LOGIN_MARKERS.iter().any(|marker| lower.contains(marker))
    }

    async fn handle_response(
        &self,
        url: &str,
        response: Response,
        attempt: u32,
        total: u32,
        last_error: &mut Option<ApiError>,
    ) -> Result<Option<Response>, ApiError> {
        let status = response.status();
        if status.is_success() {
            return Ok(Some(response));
        }
        let is_last = attempt + 1 >= total;

        if status.is_redirection() {
            if Self::is_login_wall(&response) {
                *last_error = Some(ApiError::blocked(
                    "Instagram sent this request to its login/challenge page.",
                ));
                if is_last {
                    return Err(last_error.clone().unwrap());
                }
                sleep_backoff(attempt).await;
                return Ok(None);
            }
            let location = response
                .headers()
                .get("location")
                .and_then(|v| v.to_str().ok())
                .unwrap_or("(none)");
            return Err(ApiError::upstream(format!(
                "Unexpected redirect from {url} to {location}"
            )));
        }

        match status {
            StatusCode::TOO_MANY_REQUESTS => {
                let err = ApiError::rate_limited("Instagram is rate limiting this IP.", None);
                *last_error = Some(err.clone());
                if is_last {
                    return Err(err);
                }
                let delay = Self::retry_after(&response)
                    .unwrap_or_else(|| Self::backoff(attempt + 1));
                tokio::time::sleep(Duration::from_secs_f64(delay)).await;
                Ok(None)
            }
            StatusCode::NOT_FOUND => Err(ApiError::not_found(
                "Instagram returned 404 for this post.",
            )),
            StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN => Err(ApiError::blocked(format!(
                "Instagram refused the request with HTTP {}.",
                status.as_u16()
            ))),
            s if s.is_server_error() => {
                let err = ApiError::upstream(format!("Instagram returned HTTP {}.", s.as_u16()));
                *last_error = Some(err.clone());
                if is_last {
                    return Err(err);
                }
                sleep_backoff(attempt).await;
                Ok(None)
            }
            _ => Err(ApiError::upstream(format!(
                "Instagram returned HTTP {} for {url}",
                status.as_u16()
            ))),
        }
    }

    pub async fn get(
        &self,
        url: &str,
        headers: &HeaderMap,
        proxy: ProxyMode,
        attempts: Option<u32>,
    ) -> Result<Response, ApiError> {
        let total = attempts.unwrap_or(self.settings.max_retries + 1).max(1);
        let client = self.client_for(proxy);
        let mut last_error: Option<ApiError> = None;

        for attempt in 0..total {
            let result = client
                .get(url)
                .headers(headers.clone())
                .send()
                .await;
            match result {
                Ok(response) => {
                    if let Some(ok) = self
                        .handle_response(url, response, attempt, total, &mut last_error)
                        .await?
                    {
                        return Ok(ok);
                    }
                }
                Err(exc) => {
                    let err = transport_error(&exc);
                    last_error = Some(err.clone());
                    if attempt + 1 >= total {
                        return Err(err);
                    }
                    sleep_backoff(attempt).await;
                }
            }
        }
        Err(last_error.unwrap_or_else(|| ApiError::upstream("Upstream request failed.")))
    }

    pub async fn post_form(
        &self,
        url: &str,
        headers: &HeaderMap,
        form: &[(&str, String)],
        proxy: ProxyMode,
        attempts: Option<u32>,
    ) -> Result<Response, ApiError> {
        let total = attempts.unwrap_or(self.settings.max_retries + 1).max(1);
        let client = self.client_for(proxy);
        let encoded = url::form_urlencoded::Serializer::new(String::new())
            .extend_pairs(form.iter().map(|(k, v)| (*k, v.as_str())))
            .finish();
        let mut request_headers = headers.clone();
        request_headers.insert(
            CONTENT_TYPE,
            HeaderValue::from_static("application/x-www-form-urlencoded"),
        );
        let mut last_error: Option<ApiError> = None;

        for attempt in 0..total {
            let result = client
                .request(Method::POST, url)
                .headers(request_headers.clone())
                .body(encoded.clone())
                .send()
                .await;
            match result {
                Ok(response) => {
                    if let Some(ok) = self
                        .handle_response(url, response, attempt, total, &mut last_error)
                        .await?
                    {
                        return Ok(ok);
                    }
                }
                Err(exc) => {
                    let err = transport_error(&exc);
                    last_error = Some(err.clone());
                    if attempt + 1 >= total {
                        return Err(err);
                    }
                    sleep_backoff(attempt).await;
                }
            }
        }
        Err(last_error.unwrap_or_else(|| ApiError::upstream("Upstream request failed.")))
    }

    pub async fn stream(
        &self,
        url: &str,
        user_agent: &str,
        range_header: Option<&str>,
    ) -> Result<Response, reqwest::Error> {
        let mut headers = headers_from_pairs(media_headers(user_agent));
        if let Some(range) = range_header {
            if let Ok(value) = HeaderValue::from_str(range) {
                headers.insert(reqwest::header::RANGE, value);
            }
        }
        self.clients[0]
            .client
            .get(url)
            .headers(headers)
            .send()
            .await
    }

    /// Cookies the shared jar currently holds for `url`.
    pub fn session_cookies(&self, url: &str) -> HashMap<String, String> {
        let mut cookies = HashMap::new();
        let Ok(parsed) = Url::parse(url) else {
            return cookies;
        };
        let Some(header) = CookieStore::cookies(self.jar.as_ref(), &parsed) else {
            return cookies;
        };
        let Ok(text) = header.to_str() else {
            return cookies;
        };
        for part in text.split(';') {
            if let Some((name, value)) = part.trim().split_once('=') {
                cookies.insert(name.trim().to_string(), value.trim().to_string());
            }
        }
        cookies
    }

    pub fn netscape_cookies(&self) -> Vec<NetscapeCookie> {
        self.initial_cookies.clone()
    }
}

fn build_client(settings: &Settings, jar: &Arc<Jar>, proxy: Option<&str>) -> Result<Client, String> {
    let mut builder = Client::builder()
        .timeout(Duration::from_secs_f64(settings.request_timeout))
        .connect_timeout(Duration::from_secs(10))
        .redirect(Policy::none())
        .cookie_provider(jar.clone())
        .gzip(true)
        .deflate(true)
        .no_proxy();
    if let Some(proxy) = proxy {
        let p = reqwest::Proxy::all(proxy).map_err(|e| e.to_string())?;
        builder = builder.proxy(p);
    }
    builder.build().map_err(|e| e.to_string())
}

fn transport_error(exc: &reqwest::Error) -> ApiError {
    let kind = if exc.is_timeout() {
        "timeout"
    } else if exc.is_connect() {
        "connection error"
    } else {
        "transport error"
    };
    ApiError::upstream(format!("Upstream request failed: {kind}"))
}

async fn sleep_backoff(attempt: u32) {
    let delay = Fetcher::backoff(attempt);
    tokio::time::sleep(Duration::from_secs_f64(delay)).await;
}
