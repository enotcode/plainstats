//! The choice of the accent color. The browser keeps it, so the server only shows the page.

use askama::Template;
use axum::response::Response;

use crate::web::respond;

/// Value and label, the default first. The colors themselves are in `styles/app.css`.
const ACCENTS: [(&str, &str); 6] = [
    ("green", "Green"),
    ("blue", "Blue"),
    ("violet", "Violet"),
    ("pink", "Pink"),
    ("amber", "Amber"),
    ("graphite", "Graphite"),
];

#[derive(Template)]
#[template(path = "appearance.html")]
struct Page;

pub async fn page() -> Response {
    respond(Ok(Page))
}
