/// Render the bundled single-file web console, embedding an API key only for
/// local (loopback) requests.
pub fn render_console(embedded_key: &str) -> String {
    let key_json = serde_json::to_string(embedded_key).unwrap_or_else(|_| "\"\"".to_string());
    include_str!("../static/ui.html").replace("__EMBEDDED_KEY__", &key_json)
}
