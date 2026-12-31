//! The web app, built from `web/` and put into the program.

use axum::extract::Path;
use axum::http::{StatusCode, header};
use axum::response::{IntoResponse, Response};

use crate::api::Fault;

// FILES: &[(&str, &[u8])], by `build.rs`.
include!(concat!(env!("OUT_DIR"), "/page.rs"));

const MISSING: &str = "<!doctype html><html lang=\"en\"><meta charset=\"utf-8\"><title>Groningen map</title>\
    <h1>The page is not in this server</h1><p>Build it, then build the server again:</p>\
    <pre>cd web &amp;&amp; npm ci &amp;&amp; npm run build\ncargo build --release -p server</pre>\
    <p>The rest of the server works without it.</p></html>";

/// Public on purpose: whatever an agent fetches it with has no token.
pub async fn checklist() -> impl IntoResponse {
    let headers = [
        (header::CONTENT_TYPE, "text/markdown; charset=utf-8"),
        (header::CACHE_CONTROL, "no-cache"),
    ];
    (headers, include_str!("../checklist.md"))
}

pub async fn start() -> Response {
    find("index.html").unwrap_or_else(|| {
        let html = [(header::CONTENT_TYPE, "text/html; charset=utf-8")];
        (StatusCode::OK, html, MISSING).into_response()
    })
}

pub async fn file(Path(path): Path<String>) -> Result<Response, Fault> {
    find(&path).ok_or_else(|| Fault::not_found("There is nothing at this address."))
}

fn find(path: &str) -> Option<Response> {
    let (_, content) = FILES.iter().find(|(name, _)| *name == path)?;
    let kind = match path.rsplit('.').next()? {
        "html" => "text/html; charset=utf-8",
        "js" => "text/javascript; charset=utf-8",
        "css" => "text/css; charset=utf-8",
        "svg" => "image/svg+xml",
        "png" => "image/png",
        "webmanifest" => "application/manifest+json",
        _ => "application/octet-stream",
    };
    // Vite names what is in there after its content.
    let keep = if path.starts_with("assets/") {
        "public, max-age=31536000, immutable"
    } else {
        "no-cache"
    };
    let headers = [(header::CONTENT_TYPE, kind), (header::CACHE_CONTROL, keep)];
    Some((headers, *content).into_response())
}
