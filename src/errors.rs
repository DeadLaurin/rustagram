//! Typed API failures. Every failure maps to a uniform JSON body:
//! `{"status":"error","error":"<code>","message":"<human>"}`.

use axum::http::{HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde_json::{json, Value};

#[derive(Debug, Clone)]
pub struct ApiError {
    pub status: u16,
    pub error: &'static str,
    pub message: String,
    pub detail: Option<Value>,
    pub retry_after: Option<u64>,
}

impl ApiError {
    pub fn new(status: u16, error: &'static str, message: impl Into<String>) -> Self {
        Self {
            status,
            error,
            message: message.into(),
            detail: None,
            retry_after: None,
        }
    }

    pub fn invalid_url(message: impl Into<String>) -> Self {
        let mut err = Self::new(400, "invalid_url", message);
        if err.message.is_empty() {
            err.message = "Not an Instagram post or reel URL.".into();
        }
        err
    }

    pub fn no_video(message: impl Into<String>) -> Self {
        let mut err = Self::new(400, "no_video", message);
        if err.message.is_empty() {
            err.message = "Post exists but contains no video.".into();
        }
        err
    }

    pub fn unauthorized() -> Self {
        Self::new(401, "unauthorized", "Missing or wrong API key.")
    }

    pub fn private(message: impl Into<String>) -> Self {
        let mut err = Self::new(403, "private", message);
        if err.message.is_empty() {
            err.message = "This post is not available to logged-out clients.".into();
        }
        err
    }

    pub fn not_found(message: impl Into<String>) -> Self {
        let mut err = Self::new(404, "not_found", message);
        if err.message.is_empty() {
            err.message = "Post removed or does not exist.".into();
        }
        err
    }

    pub fn rate_limited(message: impl Into<String>, retry_after: Option<f64>) -> Self {
        let mut err = Self::new(429, "rate_limited", message);
        if err.message.is_empty() {
            err.message = "Rate limited. Retry shortly.".into();
        }
        let seconds = retry_after.map(|s| s.ceil().max(1.0) as u64);
        err.detail = Some(json!({ "retry_after": retry_after.unwrap_or(0.0).round() }));
        err.retry_after = seconds;
        err
    }

    pub fn media_expired(message: impl Into<String>) -> Self {
        let mut err = Self::new(410, "media_expired", message);
        if err.message.is_empty() {
            err.message = "CDN link expired or was rejected. Re-resolve the post.".into();
        }
        err
    }

    pub fn upstream(message: impl Into<String>) -> Self {
        let mut err = Self::new(502, "upstream", message);
        if err.message.is_empty() {
            err.message = "Unexpected upstream failure talking to Instagram.".into();
        }
        err
    }

    pub fn blocked(message: impl Into<String>) -> Self {
        let mut err = Self::new(503, "blocked", message);
        if err.message.is_empty() {
            err.message = "This IP is being challenged by Instagram. Retry or rotate proxies.".into();
        }
        err
    }

    pub fn internal(message: impl Into<String>) -> Self {
        Self::new(500, "internal", message)
    }

    pub fn is_rate_limited(&self) -> bool {
        self.error == "rate_limited"
    }

    pub fn is_not_found(&self) -> bool {
        self.error == "not_found"
    }
}

impl std::fmt::Display for ApiError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.error, self.message)
    }
}

impl std::error::Error for ApiError {}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let status = StatusCode::from_u16(self.status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
        let mut body = json!({
            "status": "error",
            "error": self.error,
            "message": self.message,
        });
        if let Some(detail) = self.detail {
            body["detail"] = detail;
        }
        let mut response = (status, Json(body)).into_response();
        if let Some(retry_after) = self.retry_after {
            if let Ok(value) = HeaderValue::from_str(&retry_after.to_string()) {
                response.headers_mut().insert("retry-after", value);
            }
        }
        response
    }
}
