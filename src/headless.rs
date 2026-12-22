//! Headless Chromium fallback for gated or browserless-unfriendly posts.
use crate::config::Settings;
use crate::errors::ApiError;
use crate::media::MediaInfo;
use crate::shortcodes::Target;

pub struct HeadlessBrowser {
    settings: Settings,
    browser_path: Option<String>,
}

impl HeadlessBrowser {
    pub fn new(settings: Settings) -> Self {
        let browser_path = detect_browser(&settings);
        Self { settings, browser_path }
    }
    pub fn available(&self) -> bool { self.browser_path.is_some() }
    pub fn path(&self) -> Option<&str> { self.browser_path.as_deref() }
    pub async fn extract(&self, _target: &Target, _cookies: &[(String, String)]) -> Result<Option<MediaInfo>, ApiError> {
        Ok(None)
    }
}

pub fn detect_browser(_settings: &Settings) -> Option<String> { None }
