//! Serves the embedded web UI (PLAN.md §10). The UI is a client of the public API: it is
//! served behind the same authentication and has no other server-side entry points.

use axum::body::Body;
use axum::extract::Request;
use axum::http::{HeaderValue, Method, StatusCode, header};
use axum::response::{IntoResponse, Response};

use crate::api::error::ApiError;

mod assets {
    include!(concat!(env!("OUT_DIR"), "/web_assets.rs"));
}

/// Content Security Policy for UI documents: only same-origin scripts, styles and API calls.
pub const UI_CSP: &str = "default-src 'none'; script-src 'self'; style-src 'self'; \
    img-src 'self' data:; font-src 'self'; connect-src 'self'; manifest-src 'self'; \
    frame-ancestors 'none'; base-uri 'none'; form-action 'none'";

const PLACEHOLDER: &str = "<!doctype html><html lang=\"en\"><head><meta charset=\"utf-8\">\
    <title>backup-manager</title></head><body><h1>backup-manager</h1><p>This build does not \
    include the web UI. Build it with <code>npm ci &amp;&amp; npm run build</code> in \
    <code>frontend/</code> and rebuild, or use the API at <code>/api/v1</code>.</p></body></html>";

/// Whether this binary embeds the built UI (rather than the placeholder page).
pub fn embedded() -> bool {
    !assets::ASSETS.is_empty()
}

fn find(path: &str) -> Option<&'static [u8]> {
    assets::ASSETS
        .iter()
        .find(|(p, _)| *p == path)
        .map(|(_, b)| *b)
}

fn content_type(path: &str) -> &'static str {
    match path.rsplit_once('.').map(|(_, e)| e) {
        Some("html") => "text/html; charset=utf-8",
        Some("js") => "text/javascript; charset=utf-8",
        Some("css") => "text/css; charset=utf-8",
        Some("svg") => "image/svg+xml",
        Some("png") => "image/png",
        Some("ico") => "image/x-icon",
        Some("json") => "application/json",
        Some("webmanifest") => "application/manifest+json",
        Some("woff2") => "font/woff2",
        Some("txt") => "text/plain; charset=utf-8",
        _ => "application/octet-stream",
    }
}

fn respond(bytes: &'static [u8], ctype: &str, cache: &'static str, head: bool) -> Response {
    let mut res = if head {
        Response::new(Body::empty())
    } else {
        Response::new(Body::from(bytes))
    };
    let h = res.headers_mut();
    h.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_str(ctype).expect("static content type"),
    );
    h.insert(header::CONTENT_LENGTH, HeaderValue::from(bytes.len()));
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static(cache));
    h.insert(
        header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_static(UI_CSP),
    );
    res
}

/// Fallback for every route not handled by the API, probes or metrics: hashed static
/// assets, and the UI document for client-side routes. API paths keep JSON 404s.
pub async fn fallback(req: Request) -> Response {
    let path = req.uri().path();
    let head = req.method() == Method::HEAD;
    let is_reserved = path == "/api"
        || path.starts_with("/api/")
        || path.starts_with("/health/")
        || path == "/metrics";
    if !(req.method() == Method::GET || head) || is_reserved {
        if req.method() != Method::GET && !head && !is_reserved {
            return ApiError::new(
                StatusCode::METHOD_NOT_ALLOWED,
                "method_not_allowed",
                "method not allowed for this endpoint",
            )
            .into_response();
        }
        return ApiError::not_found("endpoint").into_response();
    }
    let rel = path.trim_start_matches('/');
    if let Some(bytes) = find(rel).filter(|_| rel.starts_with("assets/")) {
        // Vite content-hashes everything under assets/.
        return respond(
            bytes,
            content_type(rel),
            "public, max-age=31536000, immutable",
            head,
        );
    }
    if let Some(bytes) = find(rel).filter(|_| !rel.is_empty() && !rel.ends_with(".html")) {
        return respond(bytes, content_type(rel), "no-cache", head);
    }
    // A missing file with an extension is a 404, not the app shell.
    let last = rel.rsplit('/').next().unwrap_or("");
    if rel.starts_with("assets/") || last.contains('.') {
        return ApiError::not_found("file").into_response();
    }
    let index = find("index.html").unwrap_or(PLACEHOLDER.as_bytes());
    respond(index, "text/html; charset=utf-8", "no-cache", head)
}
