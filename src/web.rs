use askama::Template;
use axum::{
    extract::{Query, Request, State},
    http::{HeaderValue, StatusCode, header},
    middleware::Next,
    response::{Html, IntoResponse, Response},
};
use base64::{Engine, prelude::BASE64_STANDARD};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;
use time::{OffsetDateTime, macros::format_description};

use crate::{
    App,
    db::{Filter, StoredEvent},
};

const ROW_LIMIT: u32 = 200;

/// HTTP Basic authentication with any user name.
pub async fn protect(State(app): State<App>, request: Request, next: Next) -> Response {
    let password = request
        .headers()
        .get(header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok()?.strip_prefix("Basic "))
        .and_then(|text| BASE64_STANDARD.decode(text).ok())
        .and_then(|bytes| Some(String::from_utf8(bytes).ok()?.split_once(':')?.1.to_owned()));
    // Hashes have the same length, so the comparison does not reveal the length of the password.
    let allowed = password.is_some_and(|password| {
        Sha256::digest(password)
            .ct_eq(&Sha256::digest(&app.config.password))
            .into()
    });
    if !allowed {
        let challenge = [(
            header::WWW_AUTHENTICATE,
            "Basic realm=\"Plainstats\", charset=\"UTF-8\"",
        )];
        return (StatusCode::UNAUTHORIZED, challenge, "Password required").into_response();
    }
    let mut response = next.run(request).await;
    let headers = response.headers_mut();
    headers.insert(
        header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_static("default-src 'self'; frame-ancestors 'none'; base-uri 'none'"),
    );
    headers.insert(header::X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff"));
    headers.insert(header::REFERRER_POLICY, HeaderValue::from_static("no-referrer"));
    response
}

#[derive(Deserialize, Default)]
#[serde(default)]
pub struct Parameters {
    app: String,
    mode: String,
    after: i64,
}

impl Parameters {
    fn filter(&self) -> Filter {
        Filter {
            app_id: Some(self.app.clone()).filter(|app| !app.is_empty()),
            is_test: match self.mode.as_str() {
                "test" => Some(true),
                "production" => Some(false),
                _ => None,
            },
        }
    }
}

struct RowView {
    time: String,
    name: String,
    app: String,
    user: String,
    session: String,
    is_test: bool,
    value: String,
    parameters: Vec<(String, String)>,
}

impl From<StoredEvent> for RowView {
    fn from(event: StoredEvent) -> Self {
        let short = |text: &str| text.chars().take(8).collect::<String>();
        let format = format_description!("[month repr:short] [day] [hour]:[minute]:[second]");
        let parameters: serde_json::Map<String, serde_json::Value> =
            serde_json::from_str(&event.parameters).unwrap_or_default();
        Self {
            time: OffsetDateTime::from_unix_timestamp(event.received_at.div_euclid(1000))
                .ok()
                .and_then(|time| time.format(&format).ok())
                .unwrap_or_default(),
            name: event.name.unwrap_or_else(|| "(no name)".into()),
            app: short(&event.app_id),
            user: short(&event.user),
            session: event.session.as_deref().map(short).unwrap_or_default(),
            is_test: event.is_test,
            value: event.value.map(|value| value.to_string()).unwrap_or_default(),
            parameters: parameters
                .into_iter()
                .map(|(key, value)| match value {
                    serde_json::Value::String(text) => (key, text),
                    other => (key, other.to_string()),
                })
                .collect(),
        }
    }
}

#[derive(Template)]
#[template(path = "live.html")]
struct LivePage {
    apps: Vec<String>,
    namespace: String,
    app: String,
    /// "test", "production" or empty for both.
    mode: &'static str,
    after: i64,
    /// The rows arrived while the page was open.
    is_new: bool,
    rows: Vec<RowView>,
}

impl LivePage {
    /// The rest of a link that changes the app.
    fn other_filters(&self) -> String {
        format!("&mode={}", self.mode)
    }
}

#[derive(Template)]
#[template(path = "rows.html")]
struct RowsPart {
    app: String,
    mode: String,
    after: i64,
    /// The rows arrived while the page was open.
    is_new: bool,
    rows: Vec<RowView>,
}

pub async fn live(State(app): State<App>, Query(parameters): Query<Parameters>) -> Response {
    let filter = parameters.filter();
    let filter_mode = filter.is_test;
    let result = app
        .query(move |database| Ok((database.app_ids()?, database.latest(&filter, 0, ROW_LIMIT)?)))
        .await;
    respond(result.map(|(apps, events)| LivePage {
        apps,
        namespace: app.config.namespace.clone(),
        app: parameters.app,
        mode: match filter_mode {
            Some(true) => "test",
            Some(false) => "production",
            None => "",
        },
        after: events.first().map_or(0, |event| event.id),
        is_new: false,
        rows: events.into_iter().map(RowView::from).collect(),
    }))
}

/// Only the events that are newer than those already on the page.
pub async fn rows(State(app): State<App>, Query(parameters): Query<Parameters>) -> Response {
    let filter = parameters.filter();
    let after = parameters.after;
    let result = app
        .query(move |database| database.latest(&filter, after, ROW_LIMIT))
        .await;
    respond(result.map(|events| RowsPart {
        app: parameters.app,
        mode: parameters.mode,
        after: events.first().map_or(after, |event| event.id),
        is_new: true,
        rows: events.into_iter().map(RowView::from).collect(),
    }))
}

pub async fn css() -> impl IntoResponse {
    (
        [(header::CONTENT_TYPE, "text/css; charset=utf-8")],
        include_str!("../assets/app.css"),
    )
}

pub async fn htmx() -> impl IntoResponse {
    (
        [(header::CONTENT_TYPE, "text/javascript; charset=utf-8")],
        include_str!("../assets/htmx.min.js"),
    )
}

pub async fn uplot() -> impl IntoResponse {
    (
        [(header::CONTENT_TYPE, "text/javascript; charset=utf-8")],
        include_str!("../assets/uplot.min.js"),
    )
}

pub async fn filters_js() -> impl IntoResponse {
    (
        [(header::CONTENT_TYPE, "text/javascript; charset=utf-8")],
        include_str!("../assets/filters.js"),
    )
}

pub async fn overview_js() -> impl IntoResponse {
    (
        [(header::CONTENT_TYPE, "text/javascript; charset=utf-8")],
        include_str!("../assets/overview.js"),
    )
}

pub async fn favicon() -> impl IntoResponse {
    (
        [(header::CONTENT_TYPE, "image/svg+xml")],
        include_str!("../assets/favicon.svg"),
    )
}

pub fn respond<T: Template>(page: Result<T, String>) -> Response {
    match page.and_then(|page| page.render().map_err(|error| error.to_string())) {
        Ok(html) => ([(header::CACHE_CONTROL, "no-store")], Html(html)).into_response(),
        Err(error) => {
            eprintln!("Showing the page failed: {error}");
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                "Something went wrong, see the server log",
            )
                .into_response()
        }
    }
}
