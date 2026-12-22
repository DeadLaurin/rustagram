//! Normalised media model shared by the extractor, cache and API.

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use url::Url;

pub const VIDEO: &str = "video";
pub const IMAGE: &str = "image";

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct MediaItem {
    pub kind: String,
    pub format: String,
    pub url: String,
    #[serde(default)]
    pub width: Option<u32>,
    #[serde(default)]
    pub height: Option<u32>,
    #[serde(default)]
    pub has_audio: bool,
}

impl MediaItem {
    pub fn area(&self) -> u64 {
        match (self.width, self.height) {
            (Some(w), Some(h)) => u64::from(w) * u64::from(h),
            _ => 0,
        }
    }

    pub fn to_json(&self) -> Value {
        json!({
            "kind": self.kind,
            "format": self.format,
            "url": self.url,
            "width": self.width,
            "height": self.height,
            "has_audio": self.has_audio,
        })
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MediaInfo {
    pub shortcode: String,
    #[serde(default)]
    pub media_id: String,
    #[serde(default = "default_kind")]
    pub kind: String,
    #[serde(default = "default_uploader")]
    pub uploader: String,
    #[serde(default)]
    pub caption: String,
    #[serde(default)]
    pub duration: Option<f64>,
    #[serde(default)]
    pub thumbnail: Option<String>,
    #[serde(default)]
    pub view_count: Option<i64>,
    #[serde(default)]
    pub items: Vec<MediaItem>,
    #[serde(default)]
    pub extractor: String,
    #[serde(default)]
    pub expires_at: Option<i64>,
    #[serde(default)]
    pub cached: bool,
}

fn default_kind() -> String {
    "unknown".into()
}

fn default_uploader() -> String {
    "unknown".into()
}

impl MediaInfo {
    pub fn videos(&self) -> Vec<&MediaItem> {
        self.items.iter().filter(|i| i.kind == VIDEO).collect()
    }

    pub fn has_video(&self) -> bool {
        self.items.iter().any(|i| i.kind == VIDEO)
    }

    pub fn best_video(&self) -> Option<&MediaItem> {
        best_of(&self.videos()).or_else(|| {
            let all: Vec<&MediaItem> = self.items.iter().collect();
            best_of(&all)
        })
    }

    pub fn to_json(&self) -> Value {
        let best = self.best_video();
        json!({
            "shortcode": self.shortcode,
            "media_id": self.media_id,
            "kind": self.kind,
            "author": self.uploader,
            "caption": self.caption,
            "title": self.caption,
            "duration": self.duration,
            "thumbnail": self.thumbnail,
            "view_count": self.view_count,
            "extractor": self.extractor,
            "expires_at": self.expires_at,
            "cached": self.cached,
            "url": best.map(|i| i.url.clone()),
            "items": self.items.iter().map(MediaItem::to_json).collect::<Vec<_>>(),
        })
    }
}

fn best_of<'a>(items: &[&'a MediaItem]) -> Option<&'a MediaItem> {
    items
        .iter()
        .copied()
        .max_by_key(|item| (item.has_audio as u8, item.area()))
}

/// Read the expiry out of a signed Instagram CDN URL (`?oe=<hex unix seconds>`).
pub fn parse_cdn_expiry(url: &str) -> Option<i64> {
    if url.is_empty() {
        return None;
    }
    let parsed = Url::parse(url).ok()?;
    for key in ["oe", "_nc_oe"] {
        for (k, v) in parsed.query_pairs() {
            if k != key {
                continue;
            }
            if let Ok(candidate) = i64::from_str_radix(&v, 16) {
                if (1_000_000_000..4_000_000_000).contains(&candidate) {
                    return Some(candidate);
                }
            }
        }
    }
    None
}

pub fn earliest_expiry(items: &[MediaItem]) -> Option<i64> {
    items
        .iter()
        .filter_map(|item| parse_cdn_expiry(&item.url))
        .min()
}

/// Build a media info from a GraphQL-shaped `shortcode_media` object.
/// Returns `(info, gated)`. `gated` is true when a video is declared but its
/// playable URL was withheld.
pub fn media_from_graphql(media: &Value, extractor_name: &str) -> (MediaInfo, bool) {
    let owner = media.get("owner");
    let uploader = owner
        .and_then(|o| o.get("username"))
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .unwrap_or("unknown")
        .to_string();

    let caption = media
        .get("edge_media_to_caption")
        .and_then(|c| c.get("edges"))
        .and_then(Value::as_array)
        .and_then(|edges| edges.first())
        .and_then(|edge| edge.get("node"))
        .and_then(|node| node.get("text"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();

    let dimensions = media.get("dimensions");
    let is_video = media
        .get("is_video")
        .and_then(Value::as_bool)
        .unwrap_or(false)
        || media.get("__typename").and_then(Value::as_str) == Some("GraphVideo");
    let product_type = media
        .get("product_type")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_ascii_lowercase();

    let sidecar: Vec<&Value> = media
        .get("edge_sidecar_to_children")
        .and_then(|s| s.get("edges"))
        .and_then(Value::as_array)
        .map(|edges| {
            edges
                .iter()
                .filter_map(|edge| edge.get("node"))
                .filter(|node| !node.is_null())
                .collect()
        })
        .unwrap_or_default();

    let has_sidecar = !sidecar.is_empty();
    let nodes: Vec<&Value> = if has_sidecar {
        sidecar
    } else {
        vec![media]
    };

    let mut items: Vec<MediaItem> = Vec::new();
    let mut gated = false;
    for node in nodes {
        let node_dims = match node.get("dimensions") {
            Some(value @ Value::Object(_)) => Some(value),
            _ => dimensions,
        };
        let width = node_dims
            .and_then(|d| d.get("width"))
            .and_then(Value::as_u64)
            .map(|v| v as u32);
        let height = node_dims
            .and_then(|d| d.get("height"))
            .and_then(Value::as_u64)
            .map(|v| v as u32);

        if let Some(video_url) = node
            .get("video_url")
            .and_then(Value::as_str)
            .filter(|u| !u.is_empty())
        {
            items.push(MediaItem {
                kind: VIDEO.into(),
                format: "mp4".into(),
                url: video_url.to_string(),
                width,
                height,
                has_audio: true,
            });
            continue;
        }

        let node_is_video = node
            .get("is_video")
            .and_then(Value::as_bool)
            .unwrap_or(false)
            || node.get("__typename").and_then(Value::as_str) == Some("GraphVideo");
        if node_is_video {
            gated = true;
            continue;
        }

        if let Some(display_url) = node
            .get("display_url")
            .or_else(|| node.get("display_src"))
            .and_then(Value::as_str)
            .filter(|u| !u.is_empty())
        {
            items.push(MediaItem {
                kind: IMAGE.into(),
                format: "jpg".into(),
                url: display_url.to_string(),
                width,
                height,
                has_audio: false,
            });
        }
    }

    let kind = if has_sidecar {
        "carousel"
    } else if product_type == "clips" {
        "reel"
    } else if is_video {
        "video"
    } else {
        "image"
    };

    let view_count = media
        .get("video_view_count")
        .and_then(Value::as_i64)
        .or_else(|| media.get("video_play_count").and_then(Value::as_i64));

    let thumbnail = media
        .get("display_url")
        .or_else(|| media.get("thumbnail_src"))
        .and_then(Value::as_str)
        .map(ToString::to_string);

    let expires_at = earliest_expiry(&items);

    let info = MediaInfo {
        shortcode: media
            .get("shortcode")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string(),
        media_id: value_as_string(media.get("id")),
        kind: kind.into(),
        uploader,
        caption,
        duration: media.get("video_duration").and_then(Value::as_f64),
        thumbnail,
        view_count,
        items,
        extractor: extractor_name.into(),
        expires_at,
        cached: false,
    };
    (info, gated)
}

/// Build a media info from the private media-API item shape.
pub fn parse_media_api_item(item: &Value, extractor_name: &str) -> (MediaInfo, bool) {
    let uploader = item
        .get("user")
        .and_then(|u| u.get("username"))
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .unwrap_or("unknown")
        .to_string();

    let caption = item
        .get("caption")
        .and_then(|c| c.get("text"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();

    let thumbnail = item
        .get("thumbnail_url")
        .and_then(Value::as_str)
        .map(ToString::to_string);

    let carousel: Vec<&Value> = item
        .get("carousel_media")
        .and_then(Value::as_array)
        .map(|a| a.iter().collect())
        .unwrap_or_default();
    let has_carousel = !carousel.is_empty();
    let children: Vec<&Value> = if has_carousel {
        carousel
    } else {
        vec![item]
    };

    let mut result = MediaInfo {
        shortcode: item
            .get("code")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string(),
        media_id: {
            let id = value_as_string(item.get("pk"));
            if id.is_empty() {
                value_as_string(item.get("id"))
            } else {
                id
            }
        },
        kind: "unknown".into(),
        uploader,
        caption,
        duration: item.get("video_duration").and_then(Value::as_f64),
        thumbnail,
        view_count: None,
        items: Vec::new(),
        extractor: extractor_name.into(),
        expires_at: None,
        cached: false,
    };

    let mut gated = false;
    for child in children {
        let versions: Vec<&Value> = child
            .get("video_versions")
            .and_then(Value::as_array)
            .map(|a| a.iter().collect())
            .unwrap_or_default();
        if !versions.is_empty() {
            let best = versions
                .into_iter()
                .max_by_key(|v| dims_area(v.get("width"), v.get("height")))
                .unwrap();
            let width = best.get("width").and_then(Value::as_u64).map(|v| v as u32);
            let height = best.get("height").and_then(Value::as_u64).map(|v| v as u32);
            result.items.push(MediaItem {
                kind: VIDEO.into(),
                format: "mp4".into(),
                url: best
                    .get("url")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string(),
                width,
                height,
                has_audio: child.get("has_audio").and_then(Value::as_bool).unwrap_or(true),
            });
            continue;
        }
        if child.get("media_type").and_then(Value::as_i64) == Some(2) {
            gated = true;
            continue;
        }
        let candidates: Vec<&Value> = child
            .get("image_versions2")
            .and_then(|i| i.get("candidates"))
            .and_then(Value::as_array)
            .map(|a| a.iter().collect())
            .unwrap_or_default();
        if let Some(best) = candidates
            .iter()
            .copied()
            .max_by_key(|c| dims_area(c.get("width"), c.get("height")))
        {
            result.items.push(MediaItem {
                kind: IMAGE.into(),
                format: "jpg".into(),
                url: best
                    .get("url")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string(),
                width: best.get("width").and_then(Value::as_u64).map(|v| v as u32),
                height: best.get("height").and_then(Value::as_u64).map(|v| v as u32),
                has_audio: false,
            });
        }
    }

    if result.thumbnail.is_none() {
        result.thumbnail = item
            .get("image_versions2")
            .and_then(|i| i.get("candidates"))
            .and_then(Value::as_array)
            .and_then(|c| c.first())
            .and_then(|c| c.get("url"))
            .and_then(Value::as_str)
            .map(ToString::to_string);
    }

    if has_carousel {
        result.kind = "carousel".into();
    } else if let Some(first) = result.items.first() {
        result.kind = first.kind.clone();
    }
    result.expires_at = earliest_expiry(&result.items);
    (result, gated)
}

fn dims_area(width: Option<&Value>, height: Option<&Value>) -> u64 {
    let w = width.and_then(Value::as_u64).unwrap_or(0);
    let h = height.and_then(Value::as_u64).unwrap_or(0);
    w * h
}

fn value_as_string(value: Option<&Value>) -> String {
    match value {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Number(n)) => n.to_string(),
        _ => String::new(),
    }
}
