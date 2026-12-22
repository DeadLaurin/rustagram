//! Headless Chromium fallback for gated or browserless-unfriendly posts.
//!
//! Launches a short-lived Chromium instance with a throwaway profile, drives it
//! over the Chrome DevTools Protocol (CDP) through a raw WebSocket, captures
//! video URLs from network traffic, DOM elements, performance entries and
//! embedded page JSON, then tears everything down again.

use std::path::Path;
use std::process::Stdio;
use std::sync::Arc;
use std::time::{Duration, Instant};

use futures_util::{SinkExt, StreamExt};
use serde::Deserialize;
use serde_json::{json, Value};
use tokio::process::{Child, Command};
use tokio::sync::Semaphore;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::{connect_async, MaybeTlsStream, WebSocketStream};
use url::Url;

use crate::config::Settings;
use crate::errors::ApiError;
use crate::media::{earliest_expiry, MediaInfo, MediaItem};
use crate::shortcodes::Target;

const HEADLESS_UA: &str = "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36";
const WS_REQUEST_TIMEOUT: Duration = Duration::from_secs(15);
const WS_SEND_TIMEOUT: Duration = Duration::from_secs(5);
const MAX_CANDIDATES: usize = 32;

#[cfg(not(target_os = "macos"))]
const PATH_BROWSER_NAMES: &[&str] = &[
    "chromium",
    "chromium-browser",
    "google-chrome",
    "google-chrome-stable",
    "chrome",
    "brave-browser",
];

#[cfg(not(target_os = "macos"))]
const COMMON_BROWSER_PATHS: &[&str] = &[
    "/usr/bin/chromium",
    "/usr/bin/chromium-browser",
    "/usr/bin/google-chrome",
    "/usr/bin/google-chrome-stable",
    "/snap/bin/chromium",
];

const VIDEO_JSON_KEYS: &[&str] = &[
    "video_url",
    "playable_url",
    "playable_url_quality_hd",
    "playable_url_quality_sd",
    "browser_native_hd_url",
    "browser_native_sd_url",
    "playable_url_hd",
    "hd_src",
    "sd_src",
];

const THUMBNAIL_JSON_KEYS: &[&str] = &["display_url", "thumbnail_src"];

const PAGE_SNAPSHOT_JS: &str = r#"(() => {
  const videos = Array.from(document.querySelectorAll('video'));
  const videoInfo = videos.map((v) => {
    try {
      v.muted = true;
      const p = v.play();
      if (p && typeof p.catch === 'function') { p.catch(() => {}); }
    } catch (e) {}
    let duration = 0;
    try { if (Number.isFinite(v.duration)) { duration = v.duration; } } catch (e) {}
    return {
      currentSrc: v.currentSrc || '',
      src: v.src || '',
      poster: v.poster || '',
      videoWidth: v.videoWidth || 0,
      videoHeight: v.videoHeight || 0,
      duration: duration
    };
  });
  let sources = [];
  try {
    sources = Array.from(document.querySelectorAll('video source, source'))
      .map((s) => s.src || '')
      .filter((s) => typeof s === 'string' && s.length > 0);
  } catch (e) {}
  let resources = [];
  try {
    resources = performance.getEntriesByType('resource')
      .map((e) => e.name)
      .filter((n) => typeof n === 'string' && (
        n.includes('.mp4') || n.includes('video') || n.includes('cdninstagram') || n.includes('fbcdn')
      ));
  } catch (e) {}
  return JSON.stringify({ videos: videoInfo, sources: sources, resources: resources });
})()"#;

pub struct HeadlessBrowser {
    settings: Settings,
    browser_path: Option<String>,
    semaphore: Arc<Semaphore>,
}

impl HeadlessBrowser {
    pub fn new(settings: Settings) -> Self {
        let browser_path = detect_browser(&settings);
        let permits = settings.headless_max_concurrency.max(1);
        Self {
            settings,
            browser_path,
            semaphore: Arc::new(Semaphore::new(permits)),
        }
    }

    pub fn available(&self) -> bool {
        self.browser_path.is_some()
    }

    pub fn path(&self) -> Option<&str> {
        self.browser_path.as_deref()
    }

    pub async fn extract(
        &self,
        target: &Target,
        cookies: &[(String, String)],
    ) -> Result<Option<MediaInfo>, ApiError> {
        let Some(browser_path) = self.browser_path.as_deref() else {
            return Ok(None);
        };
        let Ok(_permit) = self.semaphore.acquire().await else {
            return Ok(None);
        };

        let total_timeout = headless_timeout(&self.settings);
        let profile = match tempfile::Builder::new()
            .prefix("rustagram-headless-")
            .tempdir()
        {
            Ok(profile) => profile,
            Err(err) => {
                tracing::debug!("headless: failed to create profile directory: {err}");
                return Ok(None);
            }
        };
        let mut process = match spawn_browser(browser_path, &self.settings, profile) {
            Ok(process) => process,
            Err(err) => {
                tracing::debug!("headless: {err}");
                return Ok(None);
            }
        };

        let browser_result = tokio::time::timeout(
            total_timeout,
            self.collect_browser_candidates(&mut process, target, cookies, total_timeout),
        )
        .await;

        process.shutdown().await;
        drop(_permit);

        let state = match browser_result {
            Ok(Ok(state)) => state,
            Ok(Err(err)) => {
                tracing::debug!("headless: browser session failed: {err}");
                return Ok(None);
            }
            Err(_) => {
                tracing::debug!(
                    "headless: extraction timed out after {:?} for {}",
                    total_timeout,
                    target.shortcode
                );
                return Ok(None);
            }
        };

        // Prefer the progressive media object parsed from the embed page's
        // `contextJSON` when present: it carries audio, dimensions, caption and
        // a signed URL, unlike the video-only DASH stream the web player uses.
        if let Some(mut info) = state.embed_info.clone() {
            if info.has_video() {
                if info.shortcode.is_empty() {
                    info.shortcode = target.shortcode.clone();
                }
                if info.media_id.is_empty() {
                    info.media_id = target.media_id.clone();
                }
                info.extractor = "headless".into();
                return Ok(Some(info));
            }
        }

        if state.candidates.is_empty() {
            tracing::debug!(
                "headless: no video candidate found for {}",
                target.shortcode
            );
            return Ok(None);
        }

        let selected = tokio::time::timeout(
            Duration::from_secs(15),
            select_usable_candidate(&state),
        )
        .await
        .unwrap_or(None);

        let Some(url) = selected else {
            tracing::debug!(
                "headless: no usable video candidate for {}",
                target.shortcode
            );
            return Ok(None);
        };

        Ok(Some(build_media_info(target, &state, url)))
    }

    async fn collect_browser_candidates(
        &self,
        process: &mut BrowserProcess,
        target: &Target,
        cookies: &[(String, String)],
        total_timeout: Duration,
    ) -> Result<CaptureState, String> {
        let ws_url = wait_for_devtools_port(process).await?;
        let (websocket, _) = tokio::time::timeout(
            Duration::from_secs(10),
            connect_async(ws_url.as_str()),
        )
        .await
        .map_err(|_| "timed out connecting to browser websocket".to_string())?
        .map_err(|err| format!("websocket connect failed: {err}"))?;

        let (sink, stream) = websocket.split();
        let mut client = CdpClient {
            sink,
            stream,
            next_id: 1,
        };
        let result = self
            .run_cdp_session(&mut client, target, cookies, total_timeout)
            .await;
        client.close().await;
        result
    }

    async fn run_cdp_session(
        &self,
        client: &mut CdpClient,
        target: &Target,
        cookies: &[(String, String)],
        total_timeout: Duration,
    ) -> Result<CaptureState, String> {
        let mut state = CaptureState::default();

        let created = client
            .request(
                "Target.createTarget",
                json!({ "url": "about:blank" }),
                None,
                &mut state,
            )
            .await
            .map_err(|err| err.to_string())?;
        let target_id = created
            .get("targetId")
            .and_then(Value::as_str)
            .ok_or_else(|| "Target.createTarget returned no targetId".to_string())?
            .to_string();

        let attached = client
            .request(
                "Target.attachToTarget",
                json!({ "targetId": target_id, "flatten": true }),
                None,
                &mut state,
            )
            .await
            .map_err(|err| err.to_string())?;
        let session_id = attached
            .get("sessionId")
            .and_then(Value::as_str)
            .ok_or_else(|| "Target.attachToTarget returned no sessionId".to_string())?
            .to_string();
        let sid = Some(session_id.as_str());

        for method in ["Page.enable", "Network.enable", "Runtime.enable"] {
            client
                .request(method, json!({}), sid, &mut state)
                .await
                .map_err(|err| err.to_string())?;
        }

        client
            .request(
                "Network.setUserAgentOverride",
                json!({
                    "userAgent": HEADLESS_UA,
                    "acceptLanguage": "en-US,en;q=0.9",
                    "platform": "Linux x86_64"
                }),
                sid,
                &mut state,
            )
            .await
            .map_err(|err| err.to_string())?;

        let _ = client
            .request(
                "Emulation.setDeviceMetricsOverride",
                json!({
                    "width": 1280,
                    "height": 900,
                    "deviceScaleFactor": 1,
                    "mobile": false
                }),
                sid,
                &mut state,
            )
            .await;

        for (name, value) in cookies {
            if name.is_empty() {
                continue;
            }
            let params = json!({
                "name": name,
                "value": value,
                "domain": ".instagram.com",
                "path": "/",
                "secure": true,
                "httpOnly": false
            });
            if let Err(err) = client
                .request("Network.setCookie", params, sid, &mut state)
                .await
            {
                match err {
                    CdpError::Transport(message) => return Err(message),
                    CdpError::Protocol(message) => {
                        tracing::trace!("headless: setCookie rejected for {name}: {message}");
                    }
                }
            }
        }

        // Phase 1: the public embed page. Its SSR `contextJSON` still carries
        // the progressive (audio + video) MP4 URL, which is what we want.
        let embed = embed_url(target);
        client
            .request(
                "Page.navigate",
                json!({ "url": embed }),
                sid,
                &mut state,
            )
            .await
            .map_err(|err| err.to_string())?;

        let embed_budget = (total_timeout.mul_f64(0.45))
            .min(Duration::from_secs(8))
            .max(Duration::from_secs(2))
            .min(total_timeout.saturating_sub(Duration::from_millis(150)));
        if let Err(err) = poll_for_candidate(
            client,
            &session_id,
            &mut state,
            embed_budget,
            false,
        )
        .await
        {
            tracing::debug!("headless: embed polling ended with error: {err}");
        }
        if state
            .embed_info
            .as_ref()
            .map(|info| info.has_video())
            .unwrap_or(false)
        {
            return Ok(state);
        }

        // Phase 2: the real permalink, where a web player can still expose a
        // video URL via network traffic / DOM even if the embed was gated.
        let remaining = total_timeout
            .saturating_sub(embed_budget)
            .max(Duration::from_millis(500));
        let permalink = permalink_url(target);
        client
            .request(
                "Page.navigate",
                json!({ "url": permalink }),
                sid,
                &mut state,
            )
            .await
            .map_err(|err| err.to_string())?;
        if let Err(err) = poll_for_candidate(
            client,
            &session_id,
            &mut state,
            remaining,
            true,
        )
        .await
        {
            tracing::debug!("headless: permalink polling ended with error: {err}");
        }

        Ok(state)
    }
}

pub fn detect_browser(settings: &Settings) -> Option<String> {
    if let Some(configured) = settings
        .chrome_path
        .as_deref()
        .map(str::trim)
        .filter(|path| !path.is_empty())
    {
        if is_executable_file(Path::new(configured)) {
            return Some(configured.to_string());
        }
    }

    // On macOS we never auto-launch a Chromium-family browser found on the
    // machine. Set CHROME_PATH explicitly if you really want the fallback
    // there; Linux servers get automatic detection.
    #[cfg(target_os = "macos")]
    {
        return None;
    }

    #[cfg(not(target_os = "macos"))]
    {
        if let Some(path_var) = std::env::var_os("PATH") {
            for name in PATH_BROWSER_NAMES {
                for dir in std::env::split_paths(&path_var) {
                    let candidate = dir.join(name);
                    if is_executable_file(&candidate) {
                        return Some(candidate.to_string_lossy().into_owned());
                    }
                }
            }
        }

        for candidate in COMMON_BROWSER_PATHS {
            if is_executable_file(Path::new(candidate)) {
                return Some((*candidate).to_string());
            }
        }

        None
    }
}

fn is_executable_file(path: &Path) -> bool {
    let Ok(metadata) = std::fs::metadata(path) else {
        return false;
    };
    if !metadata.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        metadata.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        true
    }
}

fn headless_timeout(settings: &Settings) -> Duration {
    let seconds = settings.headless_timeout;
    let seconds = if seconds.is_finite() && seconds > 0.0 {
        seconds.clamp(0.25, 600.0)
    } else {
        crate::config::DEFAULT_HEADLESS_TIMEOUT
    };
    Duration::from_secs_f64(seconds)
}

struct BrowserProcess {
    child: Child,
    profile: tempfile::TempDir,
}

impl BrowserProcess {
    async fn shutdown(&mut self) {
        let _ = self.child.start_kill();
        let _ = tokio::time::timeout(Duration::from_secs(2), self.child.wait()).await;
    }
}

impl Drop for BrowserProcess {
    fn drop(&mut self) {
        let _ = self.child.start_kill();
    }
}

fn spawn_browser(
    browser_path: &str,
    settings: &Settings,
    profile: tempfile::TempDir,
) -> Result<BrowserProcess, String> {
    let mut command = Command::new(browser_path);
    command
        .arg("--headless=new")
        .arg("--remote-debugging-port=0")
        .arg(format!(
            "--user-data-dir={}",
            profile.path().to_string_lossy()
        ))
        .arg("--no-first-run")
        .arg("--no-default-browser-check")
        .arg("--disable-gpu")
        .arg("--disable-dev-shm-usage")
        .arg("--disable-background-networking")
        .arg("--disable-sync")
        .arg("--disable-extensions")
        .arg("--mute-audio")
        .arg("--window-size=1280,900")
        .arg("--lang=en-US")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .env("HOME", profile.path())
        .kill_on_drop(true);

    if settings.headless_no_sandbox {
        command.arg("--no-sandbox");
    }
    for arg in &settings.headless_extra_args {
        if !arg.is_empty() {
            command.arg(arg);
        }
    }

    let child = command
        .spawn()
        .map_err(|err| format!("failed to launch browser {browser_path}: {err}"))?;
    Ok(BrowserProcess { child, profile })
}

async fn wait_for_devtools_port(process: &mut BrowserProcess) -> Result<String, String> {
    let port_file = process.profile.path().join("DevToolsActivePort");
    let deadline = Instant::now() + Duration::from_secs(10);

    loop {
        if let Ok(content) = std::fs::read_to_string(&port_file) {
            let mut lines = content.lines();
            if let (Some(port_line), Some(path_line)) = (lines.next(), lines.next()) {
                if let Ok(port) = port_line.trim().parse::<u16>() {
                    let path = path_line.trim();
                    if port > 0 && !path.is_empty() {
                        let ws_path = if path.starts_with('/') {
                            path.to_string()
                        } else {
                            format!("/{path}")
                        };
                        return Ok(format!("ws://127.0.0.1:{port}{ws_path}"));
                    }
                }
            }
        }

        if let Ok(Some(status)) = process.child.try_wait() {
            return Err(format!(
                "browser exited before DevTools became ready: {status}"
            ));
        }
        if Instant::now() >= deadline {
            return Err("timed out waiting for DevToolsActivePort".to_string());
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

#[derive(Debug, Default)]
struct CaptureState {
    candidates: Vec<Candidate>,
    embed_info: Option<MediaInfo>,
    uploader: Option<String>,
    thumbnail: Option<String>,
    width: Option<u32>,
    height: Option<u32>,
    duration: Option<f64>,
}

#[derive(Debug)]
struct Candidate {
    url: String,
    observed_video: bool,
}

#[derive(Debug)]
enum CdpError {
    Transport(String),
    Protocol(String),
}

impl std::fmt::Display for CdpError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            CdpError::Transport(message) | CdpError::Protocol(message) => {
                formatter.write_str(message)
            }
        }
    }
}

type WsSink = futures_util::stream::SplitSink<
    WebSocketStream<MaybeTlsStream<tokio::net::TcpStream>>,
    Message,
>;
type WsSource = futures_util::stream::SplitStream<
    WebSocketStream<MaybeTlsStream<tokio::net::TcpStream>>,
>;

struct CdpClient {
    sink: WsSink,
    stream: WsSource,
    next_id: u64,
}

impl CdpClient {
    async fn request(
        &mut self,
        method: &str,
        params: Value,
        session_id: Option<&str>,
        state: &mut CaptureState,
    ) -> Result<Value, CdpError> {
        let id = self.next_id;
        self.next_id = self.next_id.wrapping_add(1);
        let mut message = json!({
            "id": id,
            "method": method,
            "params": params,
        });
        if let Some(session) = session_id {
            message["sessionId"] = Value::String(session.to_string());
        }
        let payload = serde_json::to_string(&message)
            .map_err(|err| CdpError::Transport(format!("failed to encode CDP message: {err}")))?;

        match tokio::time::timeout(
            WS_SEND_TIMEOUT,
            self.sink.send(Message::Text(payload.into())),
        )
        .await
        {
            Ok(Ok(())) => {}
            Ok(Err(err)) => {
                return Err(CdpError::Transport(format!(
                    "websocket send failed: {err}"
                )));
            }
            Err(_) => {
                return Err(CdpError::Transport(
                    "timed out sending CDP message".to_string(),
                ));
            }
        }

        let deadline = Instant::now() + WS_REQUEST_TIMEOUT;
        loop {
            let value = self.recv_message(deadline).await?;
            if value.get("id").and_then(Value::as_u64) == Some(id) {
                if let Some(error) = value.get("error") {
                    let message = error
                        .get("message")
                        .and_then(Value::as_str)
                        .unwrap_or("unknown CDP error");
                    return Err(CdpError::Protocol(format!("{method} failed: {message}")));
                }
                return Ok(value.get("result").cloned().unwrap_or(Value::Null));
            }
            if value.get("method").is_some() {
                process_event(&value, state);
            }
        }
    }

    async fn recv_message(&mut self, deadline: Instant) -> Result<Value, CdpError> {
        loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Err(CdpError::Transport(
                    "timed out waiting for CDP message".to_string(),
                ));
            }
            let next = match tokio::time::timeout(remaining, self.stream.next()).await {
                Ok(next) => next,
                Err(_) => {
                    return Err(CdpError::Transport(
                        "timed out waiting for CDP message".to_string(),
                    ));
                }
            };
            let message = match next {
                Some(Ok(message)) => message,
                Some(Err(err)) => {
                    return Err(CdpError::Transport(format!(
                        "websocket receive failed: {err}"
                    )));
                }
                None => {
                    return Err(CdpError::Transport(
                        "browser websocket closed".to_string(),
                    ));
                }
            };

            match message {
                Message::Text(text) => {
                    if let Ok(value) = serde_json::from_str::<Value>(text.as_str()) {
                        return Ok(value);
                    }
                }
                Message::Binary(binary) => {
                    if let Ok(value) = serde_json::from_slice::<Value>(binary.as_ref()) {
                        return Ok(value);
                    }
                }
                Message::Ping(payload) => {
                    let _ = tokio::time::timeout(
                        Duration::from_secs(1),
                        self.sink.send(Message::Pong(payload)),
                    )
                    .await;
                }
                Message::Pong(_) | Message::Frame(_) => {}
                Message::Close(_) => {
                    return Err(CdpError::Transport(
                        "browser websocket closed".to_string(),
                    ));
                }
            }
        }
    }

    async fn close(&mut self) {
        let _ = tokio::time::timeout(
            Duration::from_secs(1),
            self.sink.send(Message::Close(None)),
        )
        .await;
        let _ = tokio::time::timeout(Duration::from_secs(1), self.sink.close()).await;
    }
}

fn process_event(message: &Value, state: &mut CaptureState) {
    let Some(method) = message.get("method").and_then(Value::as_str) else {
        return;
    };
    let Some(params) = message.get("params") else {
        return;
    };

    match method {
        "Network.requestWillBeSent" => {
            let Some(url) = params.pointer("/request/url").and_then(Value::as_str) else {
                return;
            };
            if !is_instagram_cdn_host(url) {
                return;
            }
            let resource_type = params.get("type").and_then(Value::as_str).unwrap_or("");
            if looks_like_video_url(url, None)
                || (resource_type == "Media" && !is_image_url(url))
            {
                add_candidate(state, url, false, true);
            }
        }
        "Network.responseReceived" => {
            let Some(url) = params.pointer("/response/url").and_then(Value::as_str) else {
                return;
            };
            if !is_instagram_cdn_host(url) {
                return;
            }
            let status = params
                .pointer("/response/status")
                .and_then(Value::as_i64)
                .unwrap_or(200);
            if status != 0 && status >= 400 {
                return;
            }
            let mime = params.pointer("/response/mimeType").and_then(Value::as_str);
            let mime_lower = mime
                .map(|value| value.to_ascii_lowercase())
                .unwrap_or_default();
            if mime_lower.starts_with("image/") {
                return;
            }
            let resource_type = params.get("type").and_then(Value::as_str).unwrap_or("");
            let looks = looks_like_video_url(url, mime);
            let media_type = resource_type == "Media";
            if looks || (media_type && !is_image_url(url)) {
                add_candidate(state, url, true, true);
            }
        }
        _ => {}
    }
}

async fn evaluate_page_snapshot(
    client: &mut CdpClient,
    session_id: &str,
    state: &mut CaptureState,
) -> Result<(), CdpError> {
    let response = client
        .request(
            "Runtime.evaluate",
            json!({
                "expression": PAGE_SNAPSHOT_JS,
                "returnByValue": true,
                "awaitPromise": false,
                "userGesture": true
            }),
            Some(session_id),
            state,
        )
        .await?;
    if response.get("exceptionDetails").is_some() {
        return Ok(());
    }
    let Some(raw) = response.pointer("/result/value").and_then(Value::as_str) else {
        return Ok(());
    };
    let Ok(snapshot) = serde_json::from_str::<PageSnapshot>(raw) else {
        return Ok(());
    };
    merge_page_snapshot(state, snapshot);
    Ok(())
}

async fn fetch_page_html(
    client: &mut CdpClient,
    session_id: &str,
    state: &mut CaptureState,
) -> Result<(), CdpError> {
    let response = client
        .request(
            "Runtime.evaluate",
            json!({
                "expression": "document.documentElement ? document.documentElement.outerHTML : ''",
                "returnByValue": true,
                "awaitPromise": false
            }),
            Some(session_id),
            state,
        )
        .await?;
    if response.get("exceptionDetails").is_some() {
        return Ok(());
    }
    let Some(html) = response.pointer("/result/value").and_then(Value::as_str) else {
        return Ok(());
    };
    process_html(html, state);
    Ok(())
}

async fn poll_for_candidate(
    client: &mut CdpClient,
    session_id: &str,
    state: &mut CaptureState,
    poll_budget: Duration,
    stop_on_candidates: bool,
) -> Result<(), CdpError> {
    let started = Instant::now();
    let mut last_html: Option<Instant> = None;

    loop {
        let html_due = last_html
            .map(|at| at.elapsed() >= Duration::from_secs(1))
            .unwrap_or(true);
        if html_due {
            match fetch_page_html(client, session_id, state).await {
                Ok(()) => last_html = Some(Instant::now()),
                Err(CdpError::Protocol(message)) => {
                    tracing::trace!("headless: HTML extraction protocol error: {message}");
                    last_html = Some(Instant::now());
                }
                Err(err) => return Err(err),
            }
        }

        match evaluate_page_snapshot(client, session_id, state).await {
            Ok(()) => {}
            Err(CdpError::Protocol(message)) => {
                tracing::trace!("headless: Runtime.evaluate protocol error: {message}");
            }
            Err(err) => return Err(err),
        }

        if state
            .embed_info
            .as_ref()
            .map(|info| info.has_video())
            .unwrap_or(false)
        {
            break;
        }
        if stop_on_candidates && !state.candidates.is_empty() {
            break;
        }
        let elapsed = started.elapsed();
        if elapsed >= poll_budget {
            break;
        }
        let remaining = poll_budget.saturating_sub(elapsed);
        let sleep_for = Duration::from_millis(400).min(remaining);
        if sleep_for.is_zero() {
            break;
        }
        tokio::time::sleep(sleep_for).await;
    }
    Ok(())
}

#[derive(Debug, Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct PageSnapshot {
    videos: Vec<VideoSnapshot>,
    sources: Vec<String>,
    resources: Vec<String>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct VideoSnapshot {
    current_src: String,
    src: String,
    poster: String,
    video_width: f64,
    video_height: f64,
    duration: f64,
}

fn merge_page_snapshot(state: &mut CaptureState, snapshot: PageSnapshot) {
    for video in snapshot.videos {
        add_candidate(state, &video.current_src, true, true);
        add_candidate(state, &video.src, true, true);
        if state.thumbnail.is_none() && is_http_url(&video.poster) {
            state.thumbnail = Some(video.poster);
        }
        let width = positive_dimension(video.video_width);
        let height = positive_dimension(video.video_height);
        if width.is_some() || height.is_some() {
            let area = u64::from(width.unwrap_or(0)) * u64::from(height.unwrap_or(0));
            let current_area = u64::from(state.width.unwrap_or(0))
                * u64::from(state.height.unwrap_or(0));
            if current_area == 0 || area > current_area {
                state.width = width;
                state.height = height;
            }
        }
        if state.duration.is_none() && video.duration.is_finite() && video.duration > 0.0 {
            state.duration = Some(video.duration);
        }
    }
    for source in snapshot.sources {
        add_candidate(state, &source, true, true);
    }
    for resource in snapshot.resources {
        add_candidate(state, &resource, false, false);
    }
}

fn positive_dimension(value: f64) -> Option<u32> {
    if value.is_finite() && value > 0.0 && value <= u32::MAX as f64 {
        Some(value.round() as u32)
    } else {
        None
    }
}

fn process_html(html: &str, state: &mut CaptureState) {
    if html.is_empty() {
        return;
    }
    // The embed page ships the full media object as a (often double-encoded)
    // JSON string. Reuse the browserless parser so we get the progressive MP4
    // with audio, plus caption/duration/dimensions.
    let outcome = crate::extractor::parse_embed_html(html, "headless");
    if let Some(info) = outcome.info {
        if info.has_video()
            && state
                .embed_info
                .as_ref()
                .map(|existing| !existing.has_video())
                .unwrap_or(true)
        {
            state.embed_info = Some(info);
        }
    }
    for url in extract_json_field_strings(html, VIDEO_JSON_KEYS) {
        add_candidate(state, &url, true, true);
    }
    if state.uploader.is_none() {
        if let Some(username) = extract_json_field_strings(html, &["username"])
            .into_iter()
            .find(|name| !name.trim().is_empty())
        {
            state.uploader = Some(username.trim().to_string());
        }
    }
    if state.thumbnail.is_none() {
        if let Some(thumbnail) = extract_json_field_strings(html, THUMBNAIL_JSON_KEYS)
            .into_iter()
            .find(|url| is_http_url(url))
        {
            state.thumbnail = Some(thumbnail);
        }
    }
}

fn extract_json_field_strings(html: &str, keys: &[&str]) -> Vec<String> {
    let mut found: Vec<(usize, String)> = Vec::new();
    let bytes = html.as_bytes();

    for key in keys {
        let needle = format!("\"{key}\"");
        let mut search_from = 0usize;
        while let Some(relative) = html[search_from..].find(&needle) {
            let position = search_from + relative;
            search_from = position + needle.len();

            let mut index = search_from;
            while index < bytes.len() && bytes[index].is_ascii_whitespace() {
                index += 1;
            }
            if index >= bytes.len() || bytes[index] != b':' {
                continue;
            }
            index += 1;
            while index < bytes.len() && bytes[index].is_ascii_whitespace() {
                index += 1;
            }
            if index >= bytes.len() || bytes[index] != b'"' {
                continue;
            }

            let start = index;
            let mut cursor = start + 1;
            let mut escaped = false;
            let mut end = None;
            while cursor < bytes.len() {
                let byte = bytes[cursor];
                if escaped {
                    escaped = false;
                    cursor += 1;
                    continue;
                }
                match byte {
                    b'\\' => {
                        escaped = true;
                        cursor += 1;
                    }
                    b'"' => {
                        end = Some(cursor);
                        break;
                    }
                    _ => cursor += 1,
                }
            }

            if let Some(end_index) = end {
                let quoted = &html[start..=end_index];
                if let Ok(decoded) = serde_json::from_str::<String>(quoted) {
                    if !decoded.is_empty() {
                        found.push((start, decoded));
                    }
                }
                search_from = end_index + 1;
            }
        }
    }

    found.sort_by_key(|(position, _)| *position);
    found.into_iter().map(|(_, value)| value).collect()
}

fn clean_candidate_url(raw_url: &str) -> String {
    raw_url.trim().trim_matches('"').trim().to_string()
}

fn is_http_url(raw_url: &str) -> bool {
    Url::parse(raw_url.trim())
        .map(|parsed| {
            matches!(parsed.scheme(), "http" | "https") && parsed.host_str().is_some()
        })
        .unwrap_or(false)
}

fn is_instagram_cdn_host(raw_url: &str) -> bool {
    let Ok(parsed) = Url::parse(raw_url.trim()) else {
        return false;
    };
    let Some(host) = parsed.host_str() else {
        return false;
    };
    let host = host.to_ascii_lowercase();
    host == "cdninstagram.com"
        || host.ends_with(".cdninstagram.com")
        || host == "fbcdn.net"
        || host.ends_with(".fbcdn.net")
}

fn is_image_url(raw_url: &str) -> bool {
    let Ok(parsed) = Url::parse(raw_url.trim()) else {
        return false;
    };
    let path = parsed.path().to_ascii_lowercase();
    const IMAGE_EXTENSIONS: &[&str] = &[
        ".jpg", ".jpeg", ".png", ".webp", ".gif", ".heic", ".avif", ".bmp", ".svg",
    ];
    if IMAGE_EXTENSIONS
        .iter()
        .any(|extension| path.ends_with(extension))
    {
        return true;
    }
    if let Some(query) = parsed.query() {
        let query = query.to_ascii_lowercase();
        if query.contains("mime_type=image")
            || query.contains("dst-jpg")
            || query.contains("dst-webp")
        {
            return true;
        }
    }
    false
}

fn looks_like_video_url(raw_url: &str, mime: Option<&str>) -> bool {
    if let Some(mime) = mime {
        if mime.trim().to_ascii_lowercase().starts_with("video/") {
            return true;
        }
    }
    let Ok(parsed) = Url::parse(raw_url.trim()) else {
        return false;
    };
    if !matches!(parsed.scheme(), "http" | "https") {
        return false;
    }
    if is_image_url(raw_url) {
        return false;
    }
    let lower_url = raw_url.to_ascii_lowercase();
    let path = parsed.path().to_ascii_lowercase();
    let host = parsed.host_str().unwrap_or("").to_ascii_lowercase();
    if lower_url.contains(".mp4") || path.contains("video") || host.starts_with("video.") {
        return true;
    }
    if let Some(query) = parsed.query() {
        let query = query.to_ascii_lowercase();
        if query.contains("mime_type=video")
            || query.contains("video_mp4")
            || query.contains("dst-mp4")
        {
            return true;
        }
    }
    false
}

/// Remove browser-appended byte-range query params. Instagram's CDN uses
/// `bytestart`/`byteend` for a specific Range request; leaving them on would
/// download only a tiny `sidx`/fragment instead of the whole file.
fn strip_range_params(raw_url: &str) -> String {
    let (without_fragment, fragment) = match raw_url.split_once('#') {
        Some((before, after)) => (before, Some(after)),
        None => (raw_url, None),
    };
    let Some((prefix, query)) = without_fragment.split_once('?') else {
        return raw_url.to_string();
    };
    let kept: Vec<&str> = query
        .split('&')
        .filter(|pair| {
            let key = pair.split('=').next().unwrap_or("");
            !key.eq_ignore_ascii_case("bytestart") && !key.eq_ignore_ascii_case("byteend")
        })
        .collect();
    let mut out = if kept.is_empty() {
        prefix.to_string()
    } else {
        format!("{prefix}?{}", kept.join("&"))
    };
    if let Some(fragment) = fragment {
        out.push('#');
        out.push_str(fragment);
    }
    out
}

fn add_candidate(
    state: &mut CaptureState,
    raw_url: &str,
    observed_video: bool,
    trusted_video: bool,
) {
    let cleaned = clean_candidate_url(raw_url);
    if cleaned.is_empty() {
        return;
    }
    let url = strip_range_params(&cleaned);
    if url.is_empty() {
        return;
    }
    let Ok(parsed) = Url::parse(&url) else {
        return;
    };
    if !matches!(parsed.scheme(), "http" | "https") || parsed.host_str().is_none() {
        return;
    }
    if is_image_url(&url) {
        return;
    }
    if !trusted_video && !looks_like_video_url(&url, None) {
        return;
    }
    if let Some(existing) = state
        .candidates
        .iter_mut()
        .find(|candidate| candidate.url == url)
    {
        if observed_video {
            existing.observed_video = true;
        }
        return;
    }
    if state.candidates.len() >= MAX_CANDIDATES {
        return;
    }
    state.candidates.push(Candidate {
        url,
        observed_video,
    });
}

fn permalink_url(target: &Target) -> String {
    let path = match target.kind.as_str() {
        "reel" | "reels" => "reel",
        "tv" => "tv",
        _ => "p",
    };
    format!("https://www.instagram.com/{path}/{}/", target.shortcode)
}

fn embed_url(target: &Target) -> String {
    format!(
        "https://www.instagram.com/p/{}/embed/",
        target.shortcode
    )
}

fn build_media_info(target: &Target, state: &CaptureState, url: String) -> MediaInfo {
    let kind = match target.kind.as_str() {
        "reel" => "reel",
        "video" => "video",
        "tv" => "video",
        _ => "reel",
    };
    let items = vec![MediaItem {
        kind: "video".into(),
        format: "mp4".into(),
        url,
        width: state.width,
        height: state.height,
        has_audio: true,
    }];
    let expires_at = earliest_expiry(&items);
    MediaInfo {
        shortcode: target.shortcode.clone(),
        media_id: target.media_id.clone(),
        kind: kind.to_string(),
        uploader: state
            .uploader
            .clone()
            .filter(|name| !name.is_empty())
            .unwrap_or_else(|| "unknown".to_string()),
        caption: String::new(),
        duration: state.duration,
        thumbnail: state.thumbnail.clone(),
        view_count: None,
        items,
        extractor: "headless".into(),
        expires_at,
        cached: false,
    }
}

enum ProbeOutcome {
    Usable,
    Expired,
    Inconclusive,
}

async fn select_usable_candidate(state: &CaptureState) -> Option<String> {
    let mut ordered: Vec<&Candidate> = state.candidates.iter().collect();
    ordered.sort_by_key(|candidate| {
        let cdn = is_instagram_cdn_host(&candidate.url);
        let looks = looks_like_video_url(&candidate.url, None);
        let tier = if cdn && looks {
            0
        } else if cdn {
            1
        } else if looks {
            2
        } else {
            3
        };
        (tier, if candidate.observed_video { 0 } else { 1 })
    });

    let probe_client = reqwest::Client::builder()
        .timeout(Duration::from_secs(10))
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .ok();

    for candidate in ordered {
        if !crate::safety::is_allowed_media_url(&candidate.url) {
            continue;
        }
        let outcome = match &probe_client {
            Some(client) => probe_video_url(client, &candidate.url).await,
            None => ProbeOutcome::Inconclusive,
        };
        match outcome {
            ProbeOutcome::Usable => return Some(candidate.url.clone()),
            ProbeOutcome::Expired => continue,
            ProbeOutcome::Inconclusive => {
                if candidate.observed_video {
                    return Some(candidate.url.clone());
                }
            }
        }
    }
    None
}

async fn probe_video_url(client: &reqwest::Client, url: &str) -> ProbeOutcome {
    let response = client
        .get(url)
        .header("User-Agent", HEADLESS_UA)
        .header("Referer", "https://www.instagram.com/")
        .header("Accept", "video/*,*/*;q=0.8")
        .header("Range", "bytes=0-0")
        .send()
        .await;
    match response {
        Ok(response) => {
            let status = response.status().as_u16();
            if status == 200 || status == 206 {
                ProbeOutcome::Usable
            } else if status == 404 || status == 410 {
                ProbeOutcome::Expired
            } else {
                ProbeOutcome::Inconclusive
            }
        }
        Err(_) => ProbeOutcome::Inconclusive,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_target(kind: &str) -> Target {
        Target {
            raw: "https://www.instagram.com/reel/ABC123/".into(),
            shortcode: "ABC123".into(),
            media_id: "12345".into(),
            kind: kind.into(),
            origin: "permalink".into(),
        }
    }

    #[test]
    fn detects_video_and_rejects_images() {
        assert!(looks_like_video_url(
            "https://scontent.cdninstagram.com/v/t50/abc.mp4?oe=1&oh=2",
            None
        ));
        assert!(looks_like_video_url(
            "https://scontent-lga3-1.xx.fbcdn.net/o1/v/t16/f2/m86/abc?_nc_cat=1",
            Some("video/mp4")
        ));
        assert!(!looks_like_video_url(
            "https://scontent.cdninstagram.com/v/t51/abc_n.jpg?stp=dst-jpg_s1080x1080",
            None
        ));
        assert!(!looks_like_video_url(
            "https://scontent.cdninstagram.com/v/t51/abc_n.webp?stp=dst-webp",
            None
        ));
        assert!(!looks_like_video_url(
            "https://scontent.cdninstagram.com/v/t51/abc_n.webp",
            Some("image/webp")
        ));
    }

    #[test]
    fn recognises_instagram_cdn_hosts() {
        assert!(is_instagram_cdn_host(
            "https://scontent.cdninstagram.com/v/abc.mp4"
        ));
        assert!(is_instagram_cdn_host(
            "https://scontent-lga3-1.xx.fbcdn.net/o1/v/abc.mp4"
        ));
        assert!(is_instagram_cdn_host(
            "https://video.xx.fbcdn.net/v/abc.mp4"
        ));
        assert!(!is_instagram_cdn_host(
            "https://www.instagram.com/reel/ABC123/"
        ));
        assert!(!is_instagram_cdn_host("https://notfbcdn.net.evil.test/a.mp4"));
    }

    #[test]
    fn extracts_and_json_decodes_video_urls() {
        let html = r#"<html><script>{"playable_url":"https:\/\/scontent.cdninstagram.com\/p\/a.mp4?oe=1","video_url":"https:\/\/scontent.cdninstagram.com\/v\/b.mp4?oe=2\u0026oh=3"}</script></html>"#;
        let values = extract_json_field_strings(html, VIDEO_JSON_KEYS);
        assert_eq!(
            values,
            vec![
                "https://scontent.cdninstagram.com/p/a.mp4?oe=1".to_string(),
                "https://scontent.cdninstagram.com/v/b.mp4?oe=2&oh=3".to_string()
            ]
        );
    }

    #[test]
    fn ignores_malformed_json_fields() {
        let html = r#"{"video_url":"https://example.com/no-end.mp4"#;
        assert!(extract_json_field_strings(html, VIDEO_JSON_KEYS).is_empty());
        let html = r#"{"video_url": 123, "video_url": {"x": 1}}"#;
        assert!(extract_json_field_strings(html, VIDEO_JSON_KEYS).is_empty());
    }

    #[test]
    fn strips_browser_range_params_from_candidates() {
        assert_eq!(
            strip_range_params(
                "https://scontent.cdninstagram.com/v/a.mp4?oe=1&bytestart=818&byteend=921&oh=2"
            ),
            "https://scontent.cdninstagram.com/v/a.mp4?oe=1&oh=2"
        );
        let mut state = CaptureState::default();
        add_candidate(
            &mut state,
            "https://scontent.cdninstagram.com/v/a.mp4?oe=1&bytestart=10&byteend=20",
            true,
            true,
        );
        assert_eq!(
            state.candidates[0].url,
            "https://scontent.cdninstagram.com/v/a.mp4?oe=1"
        );
    }

    #[test]
    fn process_html_extracts_progressive_embed_video() {
        let mut state = CaptureState::default();
        process_html(include_str!("../tests/fixtures/embed_reel.html"), &mut state);
        let info = state.embed_info.expect("embed info");
        assert_eq!(info.uploader, "yuumi_cat9");
        assert!(info.has_video());
        let video = info.best_video().unwrap();
        assert!(video.url.contains(".mp4"));
        assert_eq!(video.width, Some(640));
        assert_eq!(video.height, Some(1136));
    }

    #[test]
    fn candidate_collection_filters_images_and_promotes_observed() {
        let mut state = CaptureState::default();
        add_candidate(
            &mut state,
            "https://scontent.cdninstagram.com/v/a_n.jpg?stp=dst-jpg",
            true,
            true,
        );
        assert!(state.candidates.is_empty());

        add_candidate(
            &mut state,
            "https://scontent.cdninstagram.com/v/a.mp4",
            false,
            true,
        );
        add_candidate(
            &mut state,
            "https://scontent.cdninstagram.com/v/a.mp4",
            true,
            true,
        );
        assert_eq!(state.candidates.len(), 1);
        assert!(state.candidates[0].observed_video);
    }

    #[test]
    fn builds_permalink_by_kind() {
        assert_eq!(
            permalink_url(&test_target("reel")),
            "https://www.instagram.com/reel/ABC123/"
        );
        assert_eq!(
            permalink_url(&test_target("tv")),
            "https://www.instagram.com/tv/ABC123/"
        );
        assert_eq!(
            permalink_url(&test_target("unknown")),
            "https://www.instagram.com/p/ABC123/"
        );
    }

    #[test]
    fn builds_media_info_with_headless_metadata() {
        let mut state = CaptureState::default();
        state.uploader = Some("alice".into());
        state.thumbnail = Some("https://scontent.cdninstagram.com/t.jpg".into());
        state.width = Some(720);
        state.height = Some(1280);
        state.duration = Some(12.5);
        let info = build_media_info(
            &test_target("tv"),
            &state,
            "https://scontent.cdninstagram.com/v/a.mp4?oe=6789ABCD".into(),
        );
        assert_eq!(info.shortcode, "ABC123");
        assert_eq!(info.media_id, "12345");
        assert_eq!(info.kind, "video");
        assert_eq!(info.uploader, "alice");
        assert_eq!(info.extractor, "headless");
        assert_eq!(info.duration, Some(12.5));
        assert_eq!(info.items.len(), 1);
        assert_eq!(info.items[0].kind, "video");
        assert_eq!(info.items[0].width, Some(720));
        assert_eq!(info.items[0].height, Some(1280));
        assert!(info.items[0].has_audio);
        assert!(info.expires_at.is_some());
        assert!(!info.cached);
    }

    #[cfg(unix)]
    #[test]
    fn detect_browser_prefers_executable_chrome_path() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("fake-chrome");
        std::fs::write(&path, b"#!/bin/sh\nexit 0\n").unwrap();
        let mut permissions = std::fs::metadata(&path).unwrap().permissions();
        permissions.set_mode(0o755);
        std::fs::set_permissions(&path, permissions).unwrap();

        let mut settings = Settings::default();
        let path_string = path.to_string_lossy().into_owned();
        settings.chrome_path = Some(path_string.clone());
        assert_eq!(detect_browser(&settings), Some(path_string));
    }

    #[cfg(unix)]
    #[test]
    fn detect_browser_ignores_non_executable_chrome_path() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("not-executable");
        std::fs::write(&path, b"#!/bin/sh\nexit 0\n").unwrap();
        let mut permissions = std::fs::metadata(&path).unwrap().permissions();
        permissions.set_mode(0o644);
        std::fs::set_permissions(&path, permissions).unwrap();

        let mut settings = Settings::default();
        let path_string = path.to_string_lossy().into_owned();
        settings.chrome_path = Some(path_string.clone());
        assert_ne!(detect_browser(&settings), Some(path_string));
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn macos_does_not_auto_detect_browsers() {
        let mut settings = Settings::default();
        settings.chrome_path = None;
        assert_eq!(detect_browser(&settings), None);
    }
}
