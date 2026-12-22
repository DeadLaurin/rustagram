//! Configuration, entirely from the environment (plus an optional `.env`).

use std::collections::HashMap;
use std::fs;
use std::path::Path;

use crate::useragents::VERIFIED_USER_AGENTS;

pub const DEFAULT_HOST: &str = "127.0.0.1";
pub const DEFAULT_PORT: u16 = 3000;
pub const DEFAULT_CACHE_TTL: u64 = 1800;
pub const DEFAULT_RATE_LIMIT: u32 = 30;
pub const DEFAULT_MAX_CONCURRENCY: usize = 8;
pub const DEFAULT_REQUEST_TIMEOUT: f64 = 15.0;
pub const DEFAULT_MAX_RETRIES: u32 = 2;
pub const DEFAULT_TITLE_MAX_CHARS: usize = 200;
pub const DEFAULT_UA_ATTEMPTS: usize = 3;
pub const DEFAULT_HEADLESS_TIMEOUT: f64 = 25.0;
pub const DEFAULT_HEADLESS_MAX_CONCURRENCY: usize = 2;

#[derive(Debug, Clone)]
pub struct Settings {
    pub host: String,
    pub port: u16,
    pub api_keys: Vec<String>,
    pub password: Option<String>,
    pub session_ttl_seconds: u64,
    pub allow_anonymous: bool,
    pub cache_ttl_seconds: u64,
    pub cache_max_entries: usize,
    pub rate_limit_per_min: u32,
    pub max_concurrency: usize,
    pub request_timeout: f64,
    pub max_retries: u32,
    pub proxies: Vec<String>,
    pub cookie_file: Option<String>,
    pub user_agents: Vec<String>,
    pub title_max_chars: usize,
    pub log_level: String,
    pub enable_ui: bool,
    pub embed_ui_key: bool,
    pub ua_attempts: usize,
    pub headless_enabled: bool,
    pub chrome_path: Option<String>,
    pub headless_timeout: f64,
    pub headless_max_concurrency: usize,
    pub headless_no_sandbox: bool,
    pub headless_extra_args: Vec<String>,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            host: DEFAULT_HOST.into(),
            port: DEFAULT_PORT,
            api_keys: Vec::new(),
            password: None,
            session_ttl_seconds: 2_592_000,
            allow_anonymous: false,
            cache_ttl_seconds: DEFAULT_CACHE_TTL,
            cache_max_entries: 2048,
            rate_limit_per_min: DEFAULT_RATE_LIMIT,
            max_concurrency: DEFAULT_MAX_CONCURRENCY,
            request_timeout: DEFAULT_REQUEST_TIMEOUT,
            max_retries: DEFAULT_MAX_RETRIES,
            proxies: Vec::new(),
            cookie_file: None,
            user_agents: Vec::new(),
            title_max_chars: DEFAULT_TITLE_MAX_CHARS,
            log_level: "info".into(),
            enable_ui: true,
            embed_ui_key: true,
            ua_attempts: DEFAULT_UA_ATTEMPTS,
            headless_enabled: true,
            chrome_path: None,
            headless_timeout: DEFAULT_HEADLESS_TIMEOUT,
            headless_max_concurrency: DEFAULT_HEADLESS_MAX_CONCURRENCY,
            headless_no_sandbox: false,
            headless_extra_args: Vec::new(),
        }
    }
}

impl Settings {
    pub fn effective_user_agents(&self) -> Vec<String> {
        if !self.user_agents.is_empty() {
            return self.user_agents.clone();
        }
        VERIFIED_USER_AGENTS.iter().map(|s| s.to_string()).collect()
    }

    pub fn validate(&self, require_keys: bool) -> Result<(), String> {
        if require_keys
            && self.api_keys.is_empty()
            && self.password.is_none()
            && !self.allow_anonymous
        {
            return Err(
                "No authentication configured. Set API_KEYS to one or more comma-separated \
                 keys (see `rustagram keygen`), set RUSTAGRAM_PASSWORD for password login, \
                 or set RUSTAGRAM_ALLOW_ANONYMOUS=1 to run without authentication."
                    .into(),
            );
        }
        if self.port == 0 {
            return Err("PORT must be 1-65535".into());
        }
        if self.max_concurrency < 1 {
            return Err("RUSTAGRAM_MAX_CONCURRENCY must be >= 1".into());
        }
        if self.headless_max_concurrency < 1 {
            return Err("RUSTAGRAM_HEADLESS_MAX_CONCURRENCY must be >= 1".into());
        }
        if self.request_timeout <= 0.0 {
            return Err("RUSTAGRAM_REQUEST_TIMEOUT must be > 0".into());
        }
        if self.session_ttl_seconds < 60 {
            return Err("RUSTAGRAM_SESSION_TTL_SECONDS must be >= 60".into());
        }
        if self.headless_timeout <= 0.0 {
            return Err("RUSTAGRAM_HEADLESS_TIMEOUT must be > 0".into());
        }
        Ok(())
    }
}

fn parse_dotenv(path: &Path) -> HashMap<String, String> {
    let mut out = HashMap::new();
    let Ok(content) = fs::read_to_string(path) else {
        return out;
    };
    for line in content.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        let key = key.trim();
        if key.is_empty() {
            continue;
        }
        let value = value.trim().trim_matches('"').trim_matches('\'');
        out.insert(key.to_string(), value.to_string());
    }
    out
}

struct EnvReader {
    file: HashMap<String, String>,
}

impl EnvReader {
    fn new(env_file: Option<&Path>) -> Self {
        let file = env_file.map(parse_dotenv).unwrap_or_default();
        Self { file }
    }

    fn first(&self, names: &[&str]) -> Option<String> {
        for name in names {
            if let Ok(value) = std::env::var(name) {
                if !value.trim().is_empty() {
                    return Some(value.trim().to_string());
                }
            }
            if let Some(value) = self.file.get(*name) {
                if !value.trim().is_empty() {
                    return Some(value.trim().to_string());
                }
            }
        }
        None
    }

    fn string(&self, names: &[&str], default: &str) -> String {
        self.first(names).unwrap_or_else(|| default.to_string())
    }

    fn int<T: std::str::FromStr>(&self, names: &[&str], default: T) -> Result<T, String> {
        match self.first(names) {
            None => Ok(default),
            Some(value) => value
                .parse::<T>()
                .map_err(|_| format!("{} must be a number, got {value:?}", names[0])),
        }
    }

    fn float(&self, names: &[&str], default: f64) -> Result<f64, String> {
        match self.first(names) {
            None => Ok(default),
            Some(value) => value
                .parse::<f64>()
                .map_err(|_| format!("{} must be a number, got {value:?}", names[0])),
        }
    }

    fn boolean(&self, names: &[&str], default: bool) -> bool {
        match self.first(names) {
            None => default,
            Some(value) => matches!(
                value.to_ascii_lowercase().as_str(),
                "1" | "true" | "yes" | "on"
            ),
        }
    }

    fn list(&self, names: &[&str]) -> Vec<String> {
        match self.first(names) {
            None => Vec::new(),
            Some(value) => value
                .split(',')
                .map(|part| part.trim().to_string())
                .filter(|part| !part.is_empty())
                .collect(),
        }
    }
}

pub fn load_settings(env_file: Option<&Path>, require_keys: bool) -> Result<Settings, String> {
    let env = EnvReader::new(env_file);

    let settings = Settings {
        host: env.string(&["HOST", "IDLAPI_HOST", "RUSTAGRAM_HOST"], DEFAULT_HOST),
        port: env.int(&["PORT", "IDLAPI_PORT", "RUSTAGRAM_PORT"], DEFAULT_PORT)?,
        api_keys: env.list(&["API_KEYS", "IDLAPI_API_KEYS", "RUSTAGRAM_API_KEYS"]),
        password: env.first(&["RUSTAGRAM_PASSWORD", "APP_PASSWORD", "IDLAPI_PASSWORD"]),
        session_ttl_seconds: env.int(
            &["RUSTAGRAM_SESSION_TTL_SECONDS", "SESSION_TTL_SECONDS"],
            2_592_000_u64,
        )?,
        allow_anonymous: env.boolean(
            &[
                "RUSTAGRAM_ALLOW_ANONYMOUS",
                "IDLAPI_ALLOW_ANONYMOUS",
                "ALLOW_ANONYMOUS",
            ],
            false,
        ),
        cache_ttl_seconds: env.int(&["CACHE_TTL_SECONDS", "RUSTAGRAM_CACHE_TTL_SECONDS"], DEFAULT_CACHE_TTL)?,
        cache_max_entries: env.int(
            &[
                "RUSTAGRAM_CACHE_MAX_ENTRIES",
                "IDLAPI_CACHE_MAX_ENTRIES",
                "CACHE_MAX_ENTRIES",
            ],
            2048,
        )?,
        rate_limit_per_min: env.int(&["RATE_LIMIT_PER_MIN", "RUSTAGRAM_RATE_LIMIT_PER_MIN"], DEFAULT_RATE_LIMIT)?,
        max_concurrency: env.int(
            &[
                "RUSTAGRAM_MAX_CONCURRENCY",
                "IDLAPI_MAX_CONCURRENCY",
                "MAX_CONCURRENCY",
            ],
            DEFAULT_MAX_CONCURRENCY,
        )?,
        request_timeout: env.float(
            &[
                "RUSTAGRAM_REQUEST_TIMEOUT",
                "IDLAPI_REQUEST_TIMEOUT",
                "REQUEST_TIMEOUT",
            ],
            DEFAULT_REQUEST_TIMEOUT,
        )?,
        max_retries: env.int(
            &[
                "RUSTAGRAM_MAX_RETRIES",
                "IDLAPI_MAX_RETRIES",
                "MAX_RETRIES",
            ],
            DEFAULT_MAX_RETRIES,
        )?,
        proxies: env.list(&["PROXIES", "RUSTAGRAM_PROXIES", "IDLAPI_PROXIES"]),
        cookie_file: env.first(&["COOKIE_FILE", "RUSTAGRAM_COOKIE_FILE", "IDLAPI_COOKIE_FILE"]),
        user_agents: env.list(&["RUSTAGRAM_USER_AGENTS", "IDLAPI_USER_AGENTS", "USER_AGENTS"]),
        title_max_chars: env.int(
            &[
                "RUSTAGRAM_TITLE_MAX_CHARS",
                "IDLAPI_TITLE_MAX_CHARS",
                "TITLE_MAX_CHARS",
            ],
            DEFAULT_TITLE_MAX_CHARS,
        )?,
        log_level: env
            .string(
                &["RUSTAGRAM_LOG_LEVEL", "IDLAPI_LOG_LEVEL", "LOG_LEVEL"],
                "info",
            )
            .to_ascii_lowercase(),
        enable_ui: env.boolean(&["RUSTAGRAM_ENABLE_UI", "IDLAPI_ENABLE_UI", "ENABLE_UI"], true),
        embed_ui_key: env.boolean(
            &[
                "RUSTAGRAM_UI_EMBED_KEY",
                "IDLAPI_UI_EMBED_KEY",
                "UI_EMBED_KEY",
            ],
            true,
        ),
        ua_attempts: env.int(
            &["RUSTAGRAM_UA_ATTEMPTS", "UA_ATTEMPTS"],
            DEFAULT_UA_ATTEMPTS,
        )?,
        headless_enabled: env.boolean(
            &[
                "RUSTAGRAM_HEADLESS",
                "HEADLESS_ENABLED",
                "HEADLESS_FALLBACK",
            ],
            true,
        ),
        chrome_path: env.first(&[
            "CHROME_PATH",
            "CHROMIUM_PATH",
            "RUSTAGRAM_CHROME_PATH",
        ]),
        headless_timeout: env.float(
            &["RUSTAGRAM_HEADLESS_TIMEOUT", "HEADLESS_TIMEOUT"],
            DEFAULT_HEADLESS_TIMEOUT,
        )?,
        headless_max_concurrency: env.int(
            &[
                "RUSTAGRAM_HEADLESS_MAX_CONCURRENCY",
                "HEADLESS_MAX_CONCURRENCY",
            ],
            DEFAULT_HEADLESS_MAX_CONCURRENCY,
        )?,
        headless_no_sandbox: env.boolean(
            &["RUSTAGRAM_HEADLESS_NO_SANDBOX", "HEADLESS_NO_SANDBOX"],
            false,
        ),
        headless_extra_args: env.list(&[
            "RUSTAGRAM_HEADLESS_ARGS",
            "HEADLESS_EXTRA_ARGS",
        ]),
    };
    settings.validate(require_keys)?;
    Ok(settings)
}

pub fn redacted(settings: &Settings) -> serde_json::Value {
    serde_json::json!({
        "host": settings.host,
        "port": settings.port,
        "api_keys": if settings.api_keys.is_empty() { "none (anonymous)".to_string() } else { format!("{} key(s)", settings.api_keys.len()) },
        "password_protected": settings.password.is_some(),
        "cache_ttl_seconds": settings.cache_ttl_seconds,
        "rate_limit_per_min": settings.rate_limit_per_min,
        "max_concurrency": settings.max_concurrency,
        "request_timeout": settings.request_timeout,
        "proxies": settings.proxies.len(),
        "cookie_file": settings.cookie_file.is_some(),
        "user_agents": settings.effective_user_agents().len(),
        "ui": settings.enable_ui,
        "ui_embedded_key": settings.embed_ui_key,
        "headless": settings.headless_enabled,
        "chrome_path": settings.chrome_path,
    })
}
