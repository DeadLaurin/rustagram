//! Per-API-key sliding-window rate limiter.

use std::collections::{HashMap, VecDeque};
use std::sync::Mutex;
use std::time::{Duration, Instant};

const WINDOW_SECONDS: f64 = 60.0;

pub struct RateLimiter {
    per_minute: u32,
    max_keys: usize,
    hits: Mutex<HashMap<String, VecDeque<Instant>>>,
}

impl RateLimiter {
    pub fn new(per_minute: u32, max_keys: usize) -> Self {
        Self {
            per_minute,
            max_keys: max_keys.max(1),
            hits: Mutex::new(HashMap::new()),
        }
    }

    /// Record a request and return `(allowed, retry_after_seconds)`.
    pub fn check(&self, key: &str) -> (bool, f64) {
        if self.per_minute == 0 {
            return (true, 0.0);
        }
        let now = Instant::now();
        let window = Duration::from_secs_f64(WINDOW_SECONDS);
        let mut hits = self.hits.lock().unwrap_or_else(|e| e.into_inner());

        if hits.len() > self.max_keys {
            hits.retain(|_, q| {
                while let Some(front) = q.front() {
                    if now.duration_since(*front) > window {
                        q.pop_front();
                    } else {
                        break;
                    }
                }
                !q.is_empty()
            });
        }

        let queue = hits.entry(key.to_string()).or_default();
        while let Some(front) = queue.front() {
            if now.duration_since(*front) > window {
                queue.pop_front();
            } else {
                break;
            }
        }
        if queue.len() >= self.per_minute as usize {
            let retry_after = match queue.front() {
                Some(front) => (window - now.duration_since(*front)).as_secs_f64().max(0.0),
                None => WINDOW_SECONDS,
            };
            return (false, (retry_after * 100.0).round() / 100.0);
        }
        queue.push_back(now);
        (true, 0.0)
    }

    pub fn reset(&self) {
        self.hits.lock().unwrap_or_else(|e| e.into_inner()).clear();
    }
}
