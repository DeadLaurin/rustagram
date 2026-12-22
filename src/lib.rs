//! Rustagram — self-hosted Instagram download API.
//!
//! The browserless extraction path mirrors iDLapi (public embed page + typed
//! GraphQL fallbacks). When those fail, a headless Chromium fallback loads the
//! real post and captures the media URL, so real links still resolve.

pub mod api;
pub mod auth;
pub mod cache;
pub mod config;
pub mod errors;
pub mod extractor;
pub mod headless;
pub mod http;
pub mod media;
pub mod proxy;
pub mod ratelimit;
pub mod safety;
pub mod shortcodes;
pub mod ui;
pub mod useragents;

pub const VERSION: &str = env!("CARGO_PKG_VERSION");
