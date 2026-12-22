use std::net::SocketAddr;
use std::sync::Arc;

use axum::body::Body;
use axum::extract::ConnectInfo;
use axum::http::{header, Request, StatusCode};
use axum::Router;
use http_body_util::BodyExt;
use serde_json::{json, Value};
use tower::ServiceExt;

use rustagram::api::{create_router, AppState};
use rustagram::config::Settings;
use rustagram::errors::ApiError;
use rustagram::media::{MediaInfo, MediaItem};

const TEST_KEY: &str = "test-secret-key";
const REEL: &str = "https://www.instagram.com/reel/DRU4smMj0cu/";
const SHORTCODE: &str = "DRU4smMj0cu";
const CDN: &str = "https://scontent.cdninstagram.com/o1/v/t2/f2/m86/reel.mp4?oe=6AAF77DF";

fn settings() -> Settings {
    let mut settings = Settings::default();
    settings.api_keys = vec![TEST_KEY.to_string()];
    settings.headless_enabled = false;
    settings
}

fn password_settings() -> Settings {
    let mut settings = Settings::default();
    settings.password = Some("s3cret".to_string());
    settings.headless_enabled = false;
    settings
}

fn video_info() -> MediaInfo {
    MediaInfo {
        shortcode: SHORTCODE.into(),
        media_id: "3770888143290451758".into(),
        kind: "reel".into(),
        uploader: "yuumi_cat9".into(),
        caption: "x".repeat(400),
        duration: Some(27.469),
        thumbnail: Some("https://scontent.cdninstagram.com/thumb.jpg".into()),
        view_count: Some(337915),
        items: vec![MediaItem {
            kind: "video".into(),
            format: "mp4".into(),
            url: CDN.into(),
            width: Some(640),
            height: Some(1136),
            has_audio: true,
        }],
        extractor: "embed".into(),
        expires_at: Some(
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_secs() as i64
                + 3600,
        ),
        cached: false,
    }
}

fn image_info() -> MediaInfo {
    MediaInfo {
        shortcode: SHORTCODE.into(),
        media_id: "3770888143290451758".into(),
        kind: "image".into(),
        uploader: "yuumi_cat9".into(),
        caption: "photo".into(),
        duration: None,
        thumbnail: Some("https://scontent.cdninstagram.com/thumb.jpg".into()),
        view_count: None,
        items: vec![MediaItem {
            kind: "image".into(),
            format: "jpg".into(),
            url: "https://scontent.cdninstagram.com/photo.jpg".into(),
            width: Some(1080),
            height: Some(1080),
            has_audio: false,
        }],
        extractor: "embed".into(),
        expires_at: None,
        cached: false,
    }
}

async fn app_with(settings: Settings, seeded: Option<MediaInfo>) -> Router {
    let state = Arc::new(AppState::new(settings).unwrap());
    if let Some(info) = seeded {
        state.cache.set(&info.shortcode, &info);
    }
    create_router(state)
}

async fn body_json(response: axum::response::Response) -> Value {
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    serde_json::from_slice(&bytes).unwrap()
}

fn get_req(uri: &str, headers: &[(&str, &str)]) -> Request<Body> {
    let mut builder = Request::builder().method("GET").uri(uri);
    if !headers
        .iter()
        .any(|(name, _)| name.eq_ignore_ascii_case("host"))
    {
        builder = builder.header("host", "testserver");
    }
    for (name, value) in headers {
        builder = builder.header(*name, *value);
    }
    let mut req = builder.body(Body::empty()).unwrap();
    req.extensions_mut()
        .insert(ConnectInfo(SocketAddr::from(([127, 0, 0, 1], 50000))));
    req
}

fn post_form_req(uri: &str, headers: &[(&str, &str)], body: &str) -> Request<Body> {
    let mut builder = Request::builder()
        .method("POST")
        .uri(uri)
        .header("host", "testserver")
        .header("content-type", "application/x-www-form-urlencoded");
    for (name, value) in headers {
        builder = builder.header(*name, *value);
    }
    let mut req = builder.body(Body::from(body.to_string())).unwrap();
    req.extensions_mut()
        .insert(ConnectInfo(SocketAddr::from(([127, 0, 0, 1], 50000))));
    req
}

fn post_json_req(uri: &str, headers: &[(&str, &str)], body: &Value) -> Request<Body> {
    let mut builder = Request::builder()
        .method("POST")
        .uri(uri)
        .header("host", "testserver")
        .header("content-type", "application/json");
    for (name, value) in headers {
        builder = builder.header(*name, *value);
    }
    let mut req = builder
        .body(Body::from(serde_json::to_vec(body).unwrap()))
        .unwrap();
    req.extensions_mut()
        .insert(ConnectInfo(SocketAddr::from(([127, 0, 0, 1], 50000))));
    req
}

// ------------------------------------------------------------------- auth ---

#[tokio::test]
async fn auth_is_required_and_accepts_header_query_and_bearer() {
    let app = app_with(settings(), Some(video_info())).await;

    let missing = app
        .clone()
        .oneshot(post_json_req("/api/download", &[], &json!({"url": REEL})))
        .await
        .unwrap();
    assert_eq!(missing.status(), StatusCode::UNAUTHORIZED);
    assert_eq!(body_json(missing).await["error"], "unauthorized");

    let wrong = app
        .clone()
        .oneshot(post_json_req(
            "/api/download",
            &[("x-api-key", "nope")],
            &json!({"url": REEL}),
        ))
        .await
        .unwrap();
    assert_eq!(wrong.status(), StatusCode::UNAUTHORIZED);

    let ok_header = app
        .clone()
        .oneshot(post_json_req(
            "/api/download",
            &[("x-api-key", TEST_KEY)],
            &json!({"url": REEL}),
        ))
        .await
        .unwrap();
    assert_eq!(ok_header.status(), StatusCode::OK);

    let ok_query = app
        .clone()
        .oneshot(get_req(
            &format!("/api/download?url={REEL}&key={TEST_KEY}"),
            &[],
        ))
        .await
        .unwrap();
    assert_eq!(ok_query.status(), StatusCode::OK);
    let text = body_json(ok_query).await.to_string();
    assert!(!text.contains(TEST_KEY));

    let ok_bearer = app
        .clone()
        .oneshot(post_json_req(
            "/api/download",
            &[("authorization", &format!("Bearer {TEST_KEY}"))],
            &json!({"url": REEL}),
        ))
        .await
        .unwrap();
    assert_eq!(ok_bearer.status(), StatusCode::OK);
}

#[tokio::test]
async fn health_needs_no_auth() {
    let app = app_with(settings(), None).await;
    let res = app
        .oneshot(get_req("/health", &[]))
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::OK);
    let body = body_json(res).await;
    assert_eq!(body["status"], "ok");
    assert!(body.get("cache").is_some());
    assert!(body.get("uptime_seconds").is_some());
}

// -------------------------------------------------------------- resolving ---

#[tokio::test]
async fn download_returns_direct_mp4_payload_and_headers() {
    let app = app_with(settings(), Some(video_info())).await;
    let res = app
        .clone()
        .oneshot(post_json_req(
            "/api/download",
            &[("x-api-key", TEST_KEY)],
            &json!({"url": REEL}),
        ))
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::OK);
    assert_eq!(res.headers()["x-rustagram-extractor"], "embed");
    assert_eq!(res.headers()["x-rustagram-cache"], "hit");
    let body = body_json(res).await;
    assert_eq!(body["status"], "ok");
    assert_eq!(body["shortcode"], SHORTCODE);
    assert_eq!(body["author"], "yuumi_cat9");
    assert_eq!(body["kind"], "reel");
    assert_eq!(body["format"], "mp4");
    assert_eq!(body["has_audio"], true);
    assert_eq!(body["width"], 640);
    assert_eq!(body["height"], 1136);
    assert_eq!(body["url"], CDN);
    assert_eq!(body["items"][0]["url"], CDN);
    assert_eq!(body["title"].as_str().unwrap().chars().count(), 200);
    assert_eq!(body["caption"].as_str().unwrap().chars().count(), 400);
    assert_eq!(
        body["stream_url"],
        format!("http://testserver/api/stream?url={SHORTCODE}")
    );
    assert_eq!(
        body["download_url"],
        format!("http://testserver/api/file?url={SHORTCODE}")
    );
    assert_eq!(
        body["redirect_url"],
        format!("http://testserver/api/redirect?url={SHORTCODE}")
    );
}

#[tokio::test]
async fn get_form_info_alias_and_bare_shortcode() {
    let app = app_with(settings(), Some(video_info())).await;
    let a = app
        .clone()
        .oneshot(get_req(
            &format!("/api/download?url={REEL}&key={TEST_KEY}"),
            &[],
        ))
        .await
        .unwrap();
    assert_eq!(a.status(), StatusCode::OK);
    let b = app
        .clone()
        .oneshot(get_req(
            &format!("/api/info?url={REEL}&key={TEST_KEY}"),
            &[],
        ))
        .await
        .unwrap();
    assert_eq!(b.status(), StatusCode::OK);
    assert_eq!(body_json(a).await["url"], body_json(b).await["url"]);

    let bare = app
        .clone()
        .oneshot(post_json_req(
            "/api/download",
            &[("x-api-key", TEST_KEY)],
            &json!({"url": SHORTCODE}),
        ))
        .await
        .unwrap();
    assert_eq!(bare.status(), StatusCode::OK);
}

#[tokio::test]
async fn invalid_inputs_map_to_invalid_url() {
    let app = app_with(settings(), Some(video_info())).await;

    let missing_get = app
        .clone()
        .oneshot(get_req("/api/download", &[("x-api-key", TEST_KEY)]))
        .await
        .unwrap();
    assert_eq!(missing_get.status(), StatusCode::BAD_REQUEST);
    assert_eq!(body_json(missing_get).await["error"], "invalid_url");

    let missing_post = app
        .clone()
        .oneshot(post_json_req(
            "/api/download",
            &[("x-api-key", TEST_KEY)],
            &json!({}),
        ))
        .await
        .unwrap();
    assert_eq!(missing_post.status(), StatusCode::BAD_REQUEST);
    assert_eq!(body_json(missing_post).await["error"], "invalid_url");

    let non_ig = app
        .clone()
        .oneshot(post_json_req(
            "/api/download",
            &[("x-api-key", TEST_KEY)],
            &json!({"url": "https://example.com/x"}),
        ))
        .await
        .unwrap();
    assert_eq!(non_ig.status(), StatusCode::BAD_REQUEST);
    assert_eq!(body_json(non_ig).await["error"], "invalid_url");

    let bad_json = Request::builder()
        .method("POST")
        .uri("/api/download")
        .header("host", "testserver")
        .header("content-type", "application/json")
        .header("x-api-key", TEST_KEY)
        .body(Body::from("{not json"))
        .unwrap();
    let bad_json = app.clone().oneshot(bad_json).await.unwrap();
    assert_eq!(bad_json.status(), StatusCode::BAD_REQUEST);
    assert_eq!(body_json(bad_json).await["error"], "invalid_url");
}

#[tokio::test]
async fn photo_posts_require_include_images() {
    let app = app_with(settings(), Some(image_info())).await;
    let refused = app
        .clone()
        .oneshot(post_json_req(
            "/api/download",
            &[("x-api-key", TEST_KEY)],
            &json!({"url": REEL}),
        ))
        .await
        .unwrap();
    assert_eq!(refused.status(), StatusCode::BAD_REQUEST);
    let body = body_json(refused).await;
    assert_eq!(body["error"], "no_video");
    assert!(body["message"].as_str().unwrap().contains("include_images"));

    let allowed = app
        .clone()
        .oneshot(post_json_req(
            "/api/download",
            &[("x-api-key", TEST_KEY)],
            &json!({"url": REEL, "include_images": true}),
        ))
        .await
        .unwrap();
    assert_eq!(allowed.status(), StatusCode::OK);
    let body = body_json(allowed).await;
    assert_eq!(body["format"], "jpg");
    assert_eq!(body["items"][0]["kind"], "image");
}

#[tokio::test]
async fn redirect_returns_302_to_cdn() {
    let app = app_with(settings(), Some(video_info())).await;
    let res = app
        .clone()
        .oneshot(get_req(
            &format!("/api/redirect?url={REEL}&key={TEST_KEY}"),
            &[],
        ))
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::FOUND);
    assert_eq!(res.headers()[header::LOCATION], CDN);
}

#[tokio::test]
async fn proxy_rejects_non_cdn_urls_before_any_network_fetch() {
    let mut info = video_info();
    info.items[0].url = "https://169.254.169.254/latest/meta-data/".into();
    let app = app_with(settings(), Some(info)).await;
    let res = app
        .oneshot(get_req(
            &format!("/api/file?url={REEL}&key={TEST_KEY}"),
            &[],
        ))
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::BAD_GATEWAY);
    let body = body_json(res).await;
    assert_eq!(body["error"], "upstream");
    assert!(body["message"].as_str().unwrap().contains("Refusing"));
}

// ------------------------------------------------------------- rate limiting ---

#[tokio::test]
async fn rate_limit_returns_429_and_auth_runs_first() {
    let mut limited = settings();
    limited.rate_limit_per_min = 1;
    let app = app_with(limited, Some(video_info())).await;

    // Unauthorized guesses must not burn the legitimate caller's quota.
    for _ in 0..3 {
        let unauthorized = app
            .clone()
            .oneshot(post_json_req(
                "/api/download",
                &[("x-api-key", "wrong")],
                &json!({"url": REEL}),
            ))
            .await
            .unwrap();
        assert_eq!(unauthorized.status(), StatusCode::UNAUTHORIZED);
    }

    let first = app
        .clone()
        .oneshot(post_json_req(
            "/api/download",
            &[("x-api-key", TEST_KEY)],
            &json!({"url": REEL}),
        ))
        .await
        .unwrap();
    assert_eq!(first.status(), StatusCode::OK);

    let blocked = app
        .clone()
        .oneshot(post_json_req(
            "/api/download",
            &[("x-api-key", TEST_KEY)],
            &json!({"url": REEL}),
        ))
        .await
        .unwrap();
    assert_eq!(blocked.status(), StatusCode::TOO_MANY_REQUESTS);
    assert!(blocked.headers().contains_key("retry-after"));
    let body = body_json(blocked).await;
    assert_eq!(body["error"], "rate_limited");
}

// ------------------------------------------------------------------- UI ---

#[tokio::test]
async fn ui_embeds_key_only_for_loopback_requests() {
    let app = app_with(settings(), Some(video_info())).await;

    let local = app
        .clone()
        .oneshot(get_req("/ui", &[("host", "127.0.0.1:3000")]))
        .await
        .unwrap();
    assert_eq!(local.status(), StatusCode::OK);
    let bytes = local.into_body().collect().await.unwrap().to_bytes();
    let html = String::from_utf8(bytes.to_vec()).unwrap();
    assert!(html.contains(TEST_KEY));
    assert!(!html.contains("__EMBEDDED_KEY__"));

    let lan = app
        .clone()
        .oneshot(get_req("/ui", &[("host", "192.168.1.20:3000")]))
        .await
        .unwrap();
    let bytes = lan.into_body().collect().await.unwrap().to_bytes();
    let html = String::from_utf8(bytes.to_vec()).unwrap();
    assert!(!html.contains(TEST_KEY));

    // Non-loopback peer with loopback Host must not receive the key either.
    let mut req = get_req("/ui", &[("host", "127.0.0.1:3000")]);
    req.extensions_mut()
        .insert(ConnectInfo(SocketAddr::from(([203, 0, 113, 7], 50000))));
    let remote = app.oneshot(req).await.unwrap();
    let bytes = remote.into_body().collect().await.unwrap().to_bytes();
    let html = String::from_utf8(bytes.to_vec()).unwrap();
    assert!(!html.contains(TEST_KEY));
}

use axum::response::IntoResponse;

#[tokio::test]
async fn password_protects_ui_and_api_and_login_sets_a_session() {
    let app = app_with(password_settings(), Some(video_info())).await;

    // Health stays open for readiness checks, but says it is protected.
    let health_res = app.clone().oneshot(get_req("/health", &[])).await.unwrap();
    assert_eq!(health_res.status(), StatusCode::OK);
    assert_eq!(body_json(health_res).await["password_protected"], true);

    // UI and root redirect to the login page.
    let ui = app
        .clone()
        .oneshot(get_req("/ui", &[("host", "127.0.0.1:3000")]))
        .await
        .unwrap();
    assert_eq!(ui.status(), StatusCode::SEE_OTHER);
    assert_eq!(ui.headers()[header::LOCATION], "/login?next=%2Fui");

    let root = app.clone().oneshot(get_req("/", &[])).await.unwrap();
    assert_eq!(root.status(), StatusCode::SEE_OTHER);

    let login_page = app.clone().oneshot(get_req("/login?next=%2Fui", &[])).await.unwrap();
    assert_eq!(login_page.status(), StatusCode::OK);
    let html = String::from_utf8(
        login_page.into_body().collect().await.unwrap().to_bytes().to_vec(),
    )
    .unwrap();
    assert!(html.contains("name=\"password\""));
    assert!(html.contains("action=\"/login\""));

    // API requires password/session/API key.
    let unauth = app
        .clone()
        .oneshot(get_req(&format!("/api/download?url={REEL}"), &[]))
        .await
        .unwrap();
    assert_eq!(unauth.status(), StatusCode::UNAUTHORIZED);

    // Password works as a query credential for API clients / Shortcuts.
    let via_password = app
        .clone()
        .oneshot(get_req(
            &format!("/api/download?url={REEL}&key=s3cret"),
            &[],
        ))
        .await
        .unwrap();
    assert_eq!(via_password.status(), StatusCode::OK);

    // Wrong password is rejected and does not set a cookie.
    let bad = app
        .clone()
        .oneshot(post_form_req(
            "/login",
            &[("x-forwarded-proto", "https")],
            "password=wrong&next=%2Fui",
        ))
        .await
        .unwrap();
    assert_eq!(bad.status(), StatusCode::UNAUTHORIZED);
    assert!(!bad.headers().contains_key(header::SET_COOKIE));

    // Correct password sets a secure cookie (forwarded HTTPS) and redirects.
    let ok = app
        .clone()
        .oneshot(post_form_req(
            "/login",
            &[("x-forwarded-proto", "https")],
            "password=s3cret&next=%2Fui",
        ))
        .await
        .unwrap();
    assert_eq!(ok.status(), StatusCode::SEE_OTHER);
    assert_eq!(ok.headers()[header::LOCATION], "/ui");
    let cookie_header = ok.headers()[header::SET_COOKIE].to_str().unwrap().to_string();
    assert!(cookie_header.contains("rustagram_session="));
    assert!(cookie_header.contains("HttpOnly"));
    assert!(cookie_header.contains("Secure"));
    let token = cookie_header
        .split(';')
        .next()
        .unwrap()
        .trim_start_matches("rustagram_session=")
        .to_string();
    let cookie = format!("rustagram_session={token}");

    // Session unlocks the UI and API without a key.
    let ui_ok = app
        .clone()
        .oneshot(get_req(
            "/ui",
            &[("host", "127.0.0.1:3000"), ("cookie", &cookie)],
        ))
        .await
        .unwrap();
    assert_eq!(ui_ok.status(), StatusCode::OK);

    let api_ok = app
        .clone()
        .oneshot(get_req(
            &format!("/api/download?url={REEL}"),
            &[("cookie", &cookie)],
        ))
        .await
        .unwrap();
    assert_eq!(api_ok.status(), StatusCode::OK);

    // Logout revokes the session.
    let logout = app
        .clone()
        .oneshot(get_req("/logout", &[("cookie", &cookie)]))
        .await
        .unwrap();
    assert_eq!(logout.status(), StatusCode::SEE_OTHER);
    let after_logout = app
        .clone()
        .oneshot(get_req(
            &format!("/api/download?url={REEL}"),
            &[("cookie", &cookie)],
        ))
        .await
        .unwrap();
    assert_eq!(after_logout.status(), StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn password_mode_rejects_open_redirect_next() {
    let app = app_with(password_settings(), Some(video_info())).await;
    let res = app
        .oneshot(post_form_req(
            "/login",
            &[],
            "password=s3cret&next=https%3A%2F%2Fevil.example",
        ))
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::SEE_OTHER);
    assert_eq!(res.headers()[header::LOCATION], "/ui");
}

#[tokio::test]
async fn typed_errors_map_to_uniform_bodies() {
    let cases: Vec<(ApiError, StatusCode, &str)> = vec![
        (ApiError::not_found("gone"), StatusCode::NOT_FOUND, "not_found"),
        (ApiError::private("nope"), StatusCode::FORBIDDEN, "private"),
        (ApiError::blocked("walled"), StatusCode::SERVICE_UNAVAILABLE, "blocked"),
        (ApiError::upstream("bad"), StatusCode::BAD_GATEWAY, "upstream"),
        (ApiError::rate_limited("slow", Some(3.0)), StatusCode::TOO_MANY_REQUESTS, "rate_limited"),
        (ApiError::media_expired("old"), StatusCode::GONE, "media_expired"),
        (ApiError::unauthorized(), StatusCode::UNAUTHORIZED, "unauthorized"),
        (ApiError::invalid_url("bad"), StatusCode::BAD_REQUEST, "invalid_url"),
    ];
    for (error, status, code) in cases {
        let response = error.into_response();
        assert_eq!(response.status(), status);
        let body = body_json(response).await;
        assert_eq!(body["status"], "error");
        assert_eq!(body["error"], code);
        assert!(body["message"].as_str().unwrap().len() > 0);
    }
}

#[tokio::test]
async fn root_endpoint_and_404_are_json() {
    let app = app_with(settings(), None).await;
    let root = app.clone().oneshot(get_req("/", &[])).await.unwrap();
    assert_eq!(root.status(), StatusCode::OK);
    assert_eq!(body_json(root).await["name"], "Rustagram");

    let missing = app.oneshot(get_req("/nope", &[])).await.unwrap();
    assert_eq!(missing.status(), StatusCode::NOT_FOUND);
    assert_eq!(body_json(missing).await["error"], "not_found");
}
