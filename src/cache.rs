//! In-process TTL + LRU cache for resolved media.

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use crate::media::MediaInfo;

const EXPIRY_MARGIN_SECONDS: i64 = 30;

struct Entry {
    expires_at: Instant,
    last_used: u64,
    info: MediaInfo,
}

struct Inner {
    entries: HashMap<String, Entry>,
    tick: u64,
    hits: u64,
    misses: u64,
}

pub struct TtlCache {
    ttl_seconds: u64,
    max_entries: usize,
    inner: Mutex<Inner>,
}

impl TtlCache {
    pub fn new(ttl_seconds: u64, max_entries: usize) -> Self {
        Self {
            ttl_seconds,
            max_entries: max_entries.max(1),
            inner: Mutex::new(Inner {
                entries: HashMap::new(),
                tick: 0,
                hits: 0,
                misses: 0,
            }),
        }
    }

    fn entry_ttl_secs(&self, info: &MediaInfo) -> i64 {
        let mut ttl = self.ttl_seconds as i64;
        if let Some(expires_at) = info.expires_at {
            let now = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_secs() as i64)
                .unwrap_or(0);
            let remaining = expires_at - now - EXPIRY_MARGIN_SECONDS;
            ttl = ttl.min(remaining);
        }
        ttl
    }

    pub fn get(&self, key: &str) -> Option<MediaInfo> {
        if self.ttl_seconds == 0 {
            return None;
        }
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let now = Instant::now();
        let expired = match inner.entries.get(key) {
            Some(entry) if entry.expires_at <= now => {
                inner.entries.remove(key);
                inner.misses += 1;
                return None;
            }
            Some(_) => false,
            None => {
                inner.misses += 1;
                return None;
            }
        };
        let _ = expired;
        inner.tick += 1;
        let tick = inner.tick;
        inner.hits += 1;
        let entry = inner.entries.get_mut(key)?;
        entry.last_used = tick;
        let mut info = entry.info.clone();
        info.cached = true;
        Some(info)
    }

    pub fn set(&self, key: &str, info: &MediaInfo) {
        let ttl = self.entry_ttl_secs(info);
        if ttl <= 0 || self.ttl_seconds == 0 {
            return;
        }
        let mut stored = info.clone();
        stored.cached = false;
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if !inner.entries.contains_key(key) && inner.entries.len() >= self.max_entries {
            if let Some(oldest_key) = inner
                .entries
                .iter()
                .min_by_key(|(_, entry)| entry.last_used)
                .map(|(k, _)| k.clone())
            {
                inner.entries.remove(&oldest_key);
            }
        }
        inner.tick += 1;
        let tick = inner.tick;
        inner.entries.insert(
            key.to_string(),
            Entry {
                expires_at: Instant::now() + Duration::from_secs(ttl as u64),
                last_used: tick,
                info: stored,
            },
        );
    }

    pub fn clear(&self) {
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        inner.entries.clear();
    }

    pub fn size(&self) -> usize {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .entries
            .len()
    }

    pub fn stats(&self) -> serde_json::Value {
        let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let total = inner.hits + inner.misses;
        let hit_rate = if total > 0 {
            (inner.hits as f64 / total as f64 * 1000.0).round() / 1000.0
        } else {
            0.0
        };
        serde_json::json!({
            "entries": inner.entries.len(),
            "hits": inner.hits,
            "misses": inner.misses,
            "hit_rate": hit_rate,
        })
    }
}
