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
  :root { color-scheme: dark; --bg:#0b0d0c; --panel:#121613; --border:#243029; --text:#eef5f0; --muted:#93a39a; --accent:#16a34a; --accent-hover:#128a3e; --danger:#f87171; }
  * { box-sizing: border-box; }
  html, body { margin:0; min-height:100%; background:var(--bg); color:var(--text); font-family: ui-sans-serif, system-ui, -apple-system, "Segoe UI", sans-serif; }
  body { display:grid; place-items:center; padding:24px; background: radial-gradient(55% 40% at 50% 0%, rgba(22,163,74,.16), transparent 70%); }
  main { width:100%; max-width:380px; background:var(--panel); border:1px solid var(--border); border-radius:18px; padding:28px 24px; box-shadow:0 24px 60px -30px rgba(0,0,0,.8); }
  .brand { display:flex; align-items:center; gap:10px; margin-bottom:20px; }
  .mark { width:36px; height:36px; border-radius:10px; background:var(--accent); display:grid; place-items:center; font-weight:700; color:#fff; font-size:20px; }
  h1 { font-size:20px; margin:0; letter-spacing:-.02em; }
  p { margin:0 0 16px; color:var(--muted); font-size:14px; line-height:1.5; }
  label { display:block; font-size:12px; font-weight:600; color:var(--muted); margin-bottom:6px; letter-spacing:.02em; }
  input[type=password] { width:100%; min-height:46px; padding:10px 12px; border-radius:10px; border:1px solid var(--border); background:#0d110e; color:var(--text); font:inherit; font-size:16px; }
  input[type=password]:focus-visible { outline:2px solid var(--accent); outline-offset:2px; border-color:transparent; }
  button { width:100%; min-height:46px; margin-top:14px; border:0; border-radius:10px; background:var(--accent); color:#fff; font:inherit; font-weight:600; cursor:pointer; }
  button:hover { background:var(--accent-hover); }
  button:focus-visible { outline:2px solid #fff; outline-offset:2px; }
  .error { color:var(--danger); background:rgba(248,113,113,.08); border:1px solid rgba(248,113,113,.25); border-radius:10px; padding:10px 12px; font-size:13px; }
  .foot { margin-top:18px; margin-bottom:0; font-size:12px; color:var(--muted); text-align:center; }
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
