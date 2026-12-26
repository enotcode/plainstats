//! Styles and scripts, which are a part of the binary.

use std::sync::LazyLock;

use axum::{
    extract::{Path, RawQuery},
    http::{StatusCode, header},
    response::{IntoResponse, Response},
};
use sha2::{Digest, Sha256};

const JAVASCRIPT: &str = "text/javascript; charset=utf-8";

/// Name, content type and content.
const ASSETS: [(&str, &str, &str); 15] = [
    ("app-icon.svg", "image/svg+xml", include_str!("../assets/app-icon.svg")),
    ("app.css", "text/css; charset=utf-8", include_str!("../assets/app.css")),
    ("apps.js", JAVASCRIPT, include_str!("../assets/apps.js")),
    ("counting.js", JAVASCRIPT, include_str!("../assets/counting.js")),
    ("event.js", JAVASCRIPT, include_str!("../assets/event.js")),
    ("events.js", JAVASCRIPT, include_str!("../assets/events.js")),
    ("favicon.svg", "image/svg+xml", include_str!("../assets/favicon.svg")),
    ("filters.js", JAVASCRIPT, include_str!("../assets/filters.js")),
    ("htmx.js", JAVASCRIPT, include_str!("../assets/htmx.min.js")),
    ("live.js", JAVASCRIPT, include_str!("../assets/live.js")),
    ("mobile-nav.js", JAVASCRIPT, include_str!("../assets/mobile-nav.js")),
    (
        "notifications.js",
        JAVASCRIPT,
        include_str!("../assets/notifications.js"),
    ),
    ("overview.js", JAVASCRIPT, include_str!("../assets/overview.js")),
    ("theme.js", JAVASCRIPT, include_str!("../assets/theme.js")),
    ("uplot.js", JAVASCRIPT, include_str!("../assets/uplot.min.js")),
];

/// Changes with the content of the assets.
static VERSION: LazyLock<String> = LazyLock::new(|| {
    let hash = ASSETS.iter().fold(Sha256::new(), |hash, (name, _, content)| {
        hash.chain_update(name).chain_update(content)
    });
    hex::encode(&hash.finalize()[..6])
});

/// The address for a page. Browsers and proxies such as Cloudflare keep assets, so a new version needs a new address.
pub fn url(name: &str) -> String {
    format!("/assets/{name}?v={}", *VERSION)
}

pub async fn asset(Path(name): Path<String>, RawQuery(query): RawQuery) -> Response {
    let Some((_, content_type, content)) = ASSETS.iter().find(|asset| asset.0 == name) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    // While an update is running, a new page can reach the old server: its answer must not be kept.
    let is_current = query.is_some_and(|query| query == format!("v={}", *VERSION));
    let caching = if is_current {
        "public, max-age=31536000, immutable"
    } else {
        "no-cache"
    };
    (
        [(header::CONTENT_TYPE, *content_type), (header::CACHE_CONTROL, caching)],
        *content,
    )
        .into_response()
}
