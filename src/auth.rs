//! Password-protection sessions and login page.
//!
//! When `RUSTAGRAM_PASSWORD` is set, the web UI requires a login and API
//! routes accept either a logged-in session cookie, the password itself
//! (`?key=` / `x-api-key`, handy for iOS Shortcuts), or a configured API key.

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use axum::http::{header, HeaderMap};
use rand::distributions::Alphanumeric;
use rand::Rng;

pub const SESSION_COOKIE: &str = "rustagram_session";

pub struct SessionStore {
    ttl: Duration,
    sessions: Mutex<HashMap<String, Instant>>,
}

impl SessionStore {
    pub fn new(ttl_seconds: u64) -> Self {
        Self {
            ttl: Duration::from_secs(ttl_seconds.max(60)),
            sessions: Mutex::new(HashMap::new()),
        }
    }

    pub fn create(&self) -> String {
        let token: String = rand::thread_rng()
            .sample_iter(&Alphanumeric)
            .take(48)
            .map(char::from)
            .collect();
        let mut sessions = self.sessions.lock().unwrap_or_else(|e| e.into_inner());
        let now = Instant::now();
        sessions.retain(|_, expires| *expires > now);
        sessions.insert(token.clone(), now + self.ttl);
        token
    }

    pub fn valid(&self, token: &str) -> bool {
        if token.is_empty() {
            return false;
        }
        let mut sessions = self.sessions.lock().unwrap_or_else(|e| e.into_inner());
        let now = Instant::now();
        if let Some(expires) = sessions.get(token).copied() {
            if expires > now {
                sessions.insert(token.to_string(), now + self.ttl);
                return true;
            }
            sessions.remove(token);
        }
        false
    }

    pub fn revoke(&self, token: &str) {
        self.sessions
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(token);
    }
}

pub fn session_token(headers: &HeaderMap) -> Option<String> {
    for value in headers.get_all(header::COOKIE).iter() {
        let Ok(value) = value.to_str() else {
            continue;
        };
        for part in value.split(';') {
            let part = part.trim();
            if let Some((name, cookie_value)) = part.split_once('=') {
                if name.trim() == SESSION_COOKIE {
                    let token = cookie_value.trim();
                    if !token.is_empty() {
                        return Some(token.to_string());
                    }
                }
            }
        }
    }
    None
}

pub fn session_cookie(token: &str, max_age_seconds: u64, secure: bool) -> String {
    let secure_flag = if secure { "; Secure" } else { "" };
    format!(
        "{SESSION_COOKIE}={token}; Path=/; HttpOnly; SameSite=Lax; Max-Age={max_age_seconds}{secure_flag}"
    )
}

pub fn clear_cookie() -> String {
    format!("{SESSION_COOKIE}=; Path=/; HttpOnly; SameSite=Lax; Max-Age=0")
}

pub fn request_is_https(headers: &HeaderMap) -> bool {
    if let Some(proto) = headers.get("x-forwarded-proto").and_then(|v| v.to_str().ok()) {
        if proto
            .split(',')
            .next()
            .map(|s| s.trim().eq_ignore_ascii_case("https"))
            .unwrap_or(false)
        {
            return true;
        }
    }
    if let Some(visitor) = headers.get("cf-visitor").and_then(|v| v.to_str().ok()) {
        if visitor.to_ascii_lowercase().contains("\"scheme\":\"https\"") {
            return true;
        }
    }
    false
}

/// Only allow same-origin absolute paths as post-login redirect targets.
pub fn safe_next(next: Option<&str>) -> String {
    let fallback = "/ui".to_string();
    let Some(next) = next else {
        return fallback;
    };
    let trimmed = next.trim();
    if trimmed.starts_with('/')
        && !trimmed.starts_with("//")
        && !trimmed.contains('\\')
        && !trimmed.contains("://")
        && !trimmed.chars().any(|c| c.is_control())
    {
        trimmed.to_string()
    } else {
        fallback
    }
}

fn html_escape(value: &str) -> String {
    value
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&#39;")
}

pub fn render_login(next: &str, error: Option<&str>) -> String {
    let next = html_escape(next);
    let error_block = match error {
        Some(message) => format!(
            r#"<p class="error" role="alert">{}</p>"#,
            html_escape(message)
        ),
        None => String::new(),
    };
    LOGIN_HTML
        .replace("__NEXT__", &next)
        .replace("__ERROR__", &error_block)
}

const LOGIN_HTML: &str = r##"<!doctype html>
<html lang="en">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1, viewport-fit=cover">
<meta name="color-scheme" content="dark">
<meta name="theme-color" content="#0b0d0c">
<title>Sign in · Rustagram</title>
<style>
  :root { color-scheme: dark; --bg-deep:#07080d; --bg:#0b0d14; --panel:#11141c; --raised:#1a1e28; --border:rgba(238,240,245,.08); --border-strong:rgba(238,240,245,.16); --text:#eef0f5; --secondary:#a3a9b8; --muted:#7a8296; --accent:#16a34a; --danger:#e5484d; --ease:cubic-bezier(0.22,1,0.36,1); }
  * { box-sizing: border-box; }
  html, body { margin:0; min-height:100%; background:var(--bg); color:var(--text); font-family: ui-sans-serif, -apple-system, BlinkMacSystemFont, "SF Pro Text", "Segoe UI", Roboto, Helvetica, Arial, sans-serif; }
  body { display:grid; place-items:center; padding:24px; font-size:15px; line-height:1.5; -webkit-font-smoothing:antialiased; }
  main { width:100%; max-width:400px; background:var(--panel); border:1px solid var(--border); border-radius:16px; padding:32px 24px; }
  .brand { display:flex; align-items:center; gap:12px; margin-bottom:24px; }
  .mark { width:32px; height:32px; border-radius:8px; background:var(--accent); display:grid; place-items:center; font-weight:500; color:#fff; font-size:17px; }
  h1 { font-size:20px; line-height:28px; margin:0; font-weight:500; }
  p { margin:0 0 20px; color:var(--secondary); font-size:14px; line-height:22px; }
  label { display:block; font-size:13px; font-weight:500; line-height:20px; color:var(--secondary); margin-bottom:8px; }
  input[type=password] { width:100%; min-height:44px; padding:8px 12px; border-radius:8px; border:1px solid var(--border-strong); background:var(--bg-deep); color:var(--text); font:inherit; font-size:16px; }
  input[type=password]:focus-visible { outline:2px solid var(--accent); outline-offset:1px; border-color:var(--accent); }
  button { width:100%; min-height:44px; margin-top:16px; border:0; border-radius:8px; background:var(--text); color:var(--bg-deep); font:inherit; font-weight:500; cursor:pointer; transition:background-color 160ms var(--ease), transform 120ms var(--ease); }
  button:hover { background:#dfe3ea; }
  button:active { transform:scale(0.98); }
  button:focus-visible { outline:2px solid var(--accent); outline-offset:2px; }
  .error { color:var(--danger); border-left:2px solid var(--danger); padding:8px 12px; margin-bottom:16px; font-size:13px; line-height:20px; }
  .foot { margin-top:24px; margin-bottom:0; font-size:12px; line-height:16px; color:var(--muted); text-align:center; }
  .foot code { font-family: ui-monospace, SFMono-Regular, Menlo, Monaco, Consolas, monospace; font-size:12px; }
</style>
</head>
<body>
<main>
  <div class="brand">
    <div class="mark" aria-hidden="true">R</div>
    <h1>Rustagram</h1>
  </div>
  <p>This server is password protected. Enter the password to open the download console.</p>
  __ERROR__
  <form method="post" action="/login">
    <input type="hidden" name="next" value="__NEXT__">
    <label for="password">Password</label>
    <input id="password" name="password" type="password" autocomplete="current-password" required autofocus>
    <button type="submit">Unlock</button>
  </form>
  <p class="foot">Protected by <code>RUSTAGRAM_PASSWORD</code></p>
</main>
</body>
</html>
"##;
