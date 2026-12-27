//! Accent colors for the browser and scheduled summaries.

use askama::Template;
use axum::{Form, extract::State, http::StatusCode, response::Response};
use serde::Deserialize;

use crate::{App, web::respond};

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

#[derive(Deserialize)]
pub struct Choice {
    accent: String,
}

pub async fn update(State(app): State<App>, Form(choice): Form<Choice>) -> StatusCode {
    if !ACCENTS.iter().any(|(value, _)| *value == choice.accent) {
        return StatusCode::BAD_REQUEST;
    }
    let _guard = app.notifications.lock().await;
    match app
        .write(move |db| db.save_setting("summary_accent", &choice.accent))
        .await
    {
        Ok(()) => StatusCode::NO_CONTENT,
        Err(_) => StatusCode::INTERNAL_SERVER_ERROR,
    }
}

pub fn colors(name: &str) -> ([u8; 3], [u8; 3]) {
    let (accent, tint) = match name {
        "blue" => ([31, 95, 191], [232, 240, 252]),
        "violet" => ([109, 69, 196], [241, 235, 252]),
        "pink" => ([176, 42, 112], [252, 233, 243]),
        "amber" => ([134, 85, 0], [251, 242, 222]),
        "graphite" => ([70, 84, 87], [235, 239, 239]),
        _ => ([11, 122, 99], [231, 245, 239]),
    };
    (accent, tint)
}

/// A script loaded before the theme is applied, with the shared server choice.
pub async fn color(State(app): State<App>) -> Response {
    use axum::{http::header, response::IntoResponse};
    let value = match app.read(|db| db.setting("summary_accent")).await {
        Ok(value) => value.unwrap_or_default(),
        Err(_) => return StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    };
    let value = ACCENTS
        .iter()
        .find(|(name, _)| *name == value)
        .map_or("green", |(name, _)| *name);
    (
        [
            (header::CONTENT_TYPE, "text/javascript; charset=utf-8"),
            (header::CACHE_CONTROL, "no-store"),
        ],
        format!("window.plainstatsAccent = '{value}';"),
    )
        .into_response()
}
