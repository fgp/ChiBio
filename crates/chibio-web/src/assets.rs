//! The frontend (`web/`): embedded in the binary at build time
//! (`build.rs`), or served from a directory with `--web-root` (development:
//! edit and reload, no rebuild).
//!
//! Everything outside `/api/` is a file of the frontend; `/` is
//! `index.html`. The UI routes with `#/...`, so no other fallback is needed.

use std::path::{Component, Path};
use std::sync::Arc;

use axum::body::Body;
use axum::extract::State;
use axum::http::{HeaderValue, StatusCode, Uri, header};
use axum::response::{IntoResponse, Response};

use crate::AppState;

include!(concat!(env!("OUT_DIR"), "/web_assets.rs"));

/// The content type of a frontend file.
pub fn content_type(path: &str) -> &'static str {
    match Path::new(path).extension().and_then(|e| e.to_str()).unwrap_or("") {
        "html" => "text/html; charset=utf-8",
        "js" | "mjs" => "text/javascript; charset=utf-8",
        "css" => "text/css; charset=utf-8",
        "svg" => "image/svg+xml",
        "png" => "image/png",
        "ico" => "image/x-icon",
        "json" => "application/json",
        "md" | "txt" | "LICENSE" => "text/plain; charset=utf-8",
        _ => "application/octet-stream",
    }
}

/// The embedded file at `path` (relative to `web/`).
pub fn embedded(path: &str) -> Option<&'static [u8]> {
    ASSETS.iter().find(|(p, _)| *p == path).map(|(_, b)| *b)
}

/// A request path as a safe relative path (no `..`, no absolute parts).
fn relative(uri: &Uri) -> Option<String> {
    let p = uri.path().trim_start_matches('/');
    let p = if p.is_empty() { "index.html" } else { p };
    let ok = Path::new(p).components().all(|c| matches!(c, Component::Normal(_)));
    ok.then(|| p.to_string())
}

fn respond(path: &str, bytes: Vec<u8>) -> Response {
    let mut r = Response::new(Body::from(bytes));
    let h = r.headers_mut();
    h.insert(header::CONTENT_TYPE, HeaderValue::from_static(content_type(path)));
    // Small files on a LAN: always revalidate, so an update is seen at once.
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-cache"));
    r
}

/// The fallback handler: a frontend file, or 404.
pub async fn serve(State(s): State<Arc<AppState>>, uri: Uri) -> Response {
    let Some(path) = relative(&uri) else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    let bytes = match &s.web_root {
        Some(root) => tokio::fs::read(root.join(&path)).await.ok(),
        None => embedded(&path).map(<[u8]>::to_vec),
    };
    match bytes {
        Some(b) => respond(&path, b),
        None => (StatusCode::NOT_FOUND, "not found").into_response(),
    }
}
