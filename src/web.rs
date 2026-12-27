use std::collections::BTreeMap;

use askama::Template;
use axum::{
    extract::{Query, Request, State},
    http::{HeaderMap, HeaderValue, Method, StatusCode, header},
    middleware::Next,
    response::{Html, IntoResponse, Response},
};
use serde::Deserialize;
use serde_json::value::RawValue;
use time::{OffsetDateTime, macros::format_description};

use crate::{
    App,
    db::{Filter, RegisteredApp, StoredEvent},
    event::is_valid_name,
};

const ROW_LIMIT: u32 = 200;
/// In characters. Longer values are cut.
pub const MAX_VALUE_LENGTH: usize = 1000;
/// Per event. SDKs send around 50 short ones.
const MAX_PARAMETERS: usize = 200;
/// Of all parameters of an event together.
const MAX_PARAMETERS_LENGTH: usize = 20_000;

/// Shown for events without a name.
pub const NO_NAME: &str = "(no name)";

/// Protects the dashboard, including its login, from other websites.
pub async fn guard(request: Request, next: Next) -> Response {
    // Browsers add the cookie to some requests from other websites too.
    if ![Method::GET, Method::HEAD].contains(request.method()) && !is_same_origin(request.headers()) {
        return (StatusCode::FORBIDDEN, "Requests from other websites are not allowed").into_response();
    }
    let mut response = next.run(request).await;
    let headers = response.headers_mut();
    headers.insert(
        header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_static("default-src 'self'; form-action 'self'; frame-ancestors 'none'; base-uri 'none'"),
    );
    headers.insert(header::X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff"));
    headers.insert(header::REFERRER_POLICY, HeaderValue::from_static("same-origin"));
    response
}

/// Whether the browser uses HTTPS, which ends at the proxy.
pub fn is_https(headers: &HeaderMap) -> bool {
    headers
        .get("x-forwarded-proto")
        .is_some_and(|scheme| scheme.as_bytes() == b"https")
}

/// The address the dashboard was opened with. SDKs and agents most likely reach the server there too.
pub fn base_url(headers: &HeaderMap) -> String {
    let scheme = if is_https(headers) { "https" } else { "http" };
    let host = headers.get(header::HOST).and_then(|value| value.to_str().ok());
    format!("{scheme}://{}", host.unwrap_or("localhost"))
}

/// The value of the cookie with this name.
pub fn cookie<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    headers
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|cookies| cookies.split(';'))
        .find_map(|cookie| cookie.trim().strip_prefix(name)?.strip_prefix('='))
}

/// The header that sets a cookie which scripts cannot read.
pub fn new_cookie(name: &str, value: &str, seconds: i64, headers: &HeaderMap) -> String {
    // Without HTTPS, browsers would ignore a secure cookie.
    let secure = if is_https(headers) { "; Secure" } else { "" };
    format!("{name}={value}; Path=/; Max-Age={seconds}; HttpOnly; SameSite=Lax{secure}")
}

/// In milliseconds since 1970.
pub fn now() -> i64 {
    (OffsetDateTime::now_utc().unix_timestamp_nanos() / 1_000_000) as i64
}

pub fn is_same_origin(headers: &HeaderMap) -> bool {
    let get = |name: &str| headers.get(name).and_then(|value| value.to_str().ok());
    match get("sec-fetch-site") {
        Some(site) => site == "same-origin",
        // Browsers leave it out without HTTPS.
        None => {
            let origin = get("origin").and_then(|origin| Some(origin.split_once("://")?.1));
            origin.is_some() && origin == get("host")
        }
    }
}

#[derive(Deserialize, Default)]
#[serde(default)]
pub struct Parameters {
    app: String,
    mode: String,
    after: i64,
    generation: Option<String>,
    /// Empty for events without a name.
    name: Option<String>,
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
            name: self
                .name()
                .map(|name| Some(name.to_owned()).filter(|name| !name.is_empty())),
        }
    }

    fn name(&self) -> Option<&str> {
        self.name
            .as_deref()
            .filter(|name| name.is_empty() || is_valid_name(name))
    }

    /// The part of a link that keeps the name.
    fn name_filter(&self) -> String {
        self.name().map(|name| format!("&name={name}")).unwrap_or_default()
    }
}

/// At most this many characters of a text.
pub fn shorten(mut text: String, length: usize) -> String {
    if let Some((end, _)) = text.char_indices().nth(length) {
        text.truncate(end);
        text.push('…');
    }
    text
}

/// In UTC, from milliseconds since 1970.
pub fn format_time(time: i64) -> String {
    let format = format_description!("[month repr:short] [day] [hour]:[minute]:[second]");
    OffsetDateTime::from_unix_timestamp(time.div_euclid(1000))
        .ok()
        .and_then(|time| time.format(&format).ok())
        .unwrap_or_default()
}

/// How long ago a time was, such as "5 minutes ago". Both are in milliseconds since 1970.
pub fn format_age(time: i64, now: i64) -> String {
    let minutes = (now - time) / 60_000;
    let (count, unit) = match minutes {
        ..1 => return "less than a minute ago".into(),
        1..60 => (minutes, "minute"),
        60..1440 => (minutes / 60, "hour"),
        _ => (minutes / 1440, "day"),
    };
    let plural = if count == 1 { "" } else { "s" };
    format!("{count} {unit}{plural} ago")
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
    /// How many parameters are left out.
    hidden_count: usize,
}

impl RowView {
    fn origin(&self) -> [(&str, &str); 3] {
        [("App", &self.app), ("User", &self.user), ("Session", &self.session)]
    }
}

impl From<StoredEvent> for RowView {
    fn from(event: StoredEvent) -> Self {
        let short = |text: &str| text.chars().take(8).collect::<String>();
        let all: BTreeMap<String, &RawValue> = serde_json::from_str(&event.parameters).unwrap_or_default();
        let count = all.len();
        let mut length = 0;
        let parameters: Vec<_> = all
            .into_iter()
            .take(MAX_PARAMETERS)
            .map(|(key, value)| {
                let text = serde_json::from_str(value.get()).unwrap_or_else(|_| value.get().to_owned());
                (key, shorten(text, MAX_VALUE_LENGTH))
            })
            .take_while(|(key, value)| {
                length += key.len() + value.len();
                length <= MAX_PARAMETERS_LENGTH
            })
            .collect();
        Self {
            time: format_time(event.received_at),
            name: event.name.unwrap_or_else(|| NO_NAME.into()),
            app: event.app,
            user: short(&event.user),
            session: event.session.as_deref().map(short).unwrap_or_default(),
            is_test: event.is_test,
            value: event.value.map(|value| value.to_string()).unwrap_or_default(),
            hidden_count: count - parameters.len(),
            parameters,
        }
    }
}

#[derive(Template)]
#[template(path = "live.html")]
struct LivePage {
    has_events: bool,
    app_with_keys: String,
    apps: Vec<RegisteredApp>,
    app: String,
    only_name: String,
    /// "test", "production" or empty for both.
    mode: &'static str,
    after: i64,
    /// The rows arrived while the page was open.
    is_new: bool,
    /// More arrived than there are rows.
    has_skipped: bool,
    name_filter: String,
    generation: String,
    rows: Vec<RowView>,
}

impl LivePage {
    fn app_name(&self) -> &str {
        app_name(&self.apps, &self.app)
    }

    /// The rest of a link that changes the app.
    fn other_filters(&self) -> String {
        format!("&mode={}{}", self.mode, self.name_filter)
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
    /// More arrived than there are rows.
    has_skipped: bool,
    name_filter: String,
    generation: String,
    rows: Vec<RowView>,
}

pub async fn live(State(app): State<App>, Query(parameters): Query<Parameters>) -> Response {
    let filter = parameters.filter();
    let filter_mode = filter.is_test;
    let result = app
        .read(move |database| {
            Ok((
                database.apps()?,
                database.newest_id()?,
                database.setting("live_generation")?.unwrap_or_default(),
                database.latest(&filter, 0, ROW_LIMIT, RowView::from)?,
            ))
        })
        .await;
    respond(result.map(|(apps, newest, generation, rows)| LivePage {
        generation,
        name_filter: parameters.name_filter(),
        only_name: match parameters.name() {
            Some(name) if !name.is_empty() => name.to_owned(),
            _ => NO_NAME.into(),
        },
        has_events: has_events(&apps, &parameters.app),
        app_with_keys: app_with_keys(&apps, &parameters.app),
        apps,
        app: parameters.app,
        mode: match filter_mode {
            Some(true) => "test",
            Some(false) => "production",
            None => "",
        },
        after: newest,
        is_new: false,
        has_skipped: false,
        rows,
    }))
}

/// Only the events that are newer than those already on the page.
pub async fn rows(State(app): State<App>, Query(parameters): Query<Parameters>) -> Response {
    let filter = parameters.filter();
    let after = parameters.after;
    let generation = parameters.generation.clone();
    let result = app
        .read(move |database| {
            let newest = database.newest_id()?;
            let current_generation = database.setting("live_generation")?.unwrap_or_default();
            if generation
                .as_ref()
                .is_some_and(|generation| *generation != current_generation)
            {
                return Ok((newest, current_generation, Vec::new(), false, true));
            }
            // A restored backup can have an older cursor than the open page.
            // One more, to know whether there are others.
            let mut rows = database.latest(&filter, after.min(newest), ROW_LIMIT + 1, RowView::from)?;
            let has_skipped = rows.len() > ROW_LIMIT as usize;
            rows.truncate(ROW_LIMIT as usize);
            Ok((newest, current_generation, rows, has_skipped, false))
        })
        .await;
    if matches!(&result, Ok((_, _, _, _, true))) {
        return ([("HX-Refresh", "true")], "").into_response();
    }
    respond(result.map(|(newest, generation, rows, has_skipped, _)| RowsPart {
        generation,
        name_filter: parameters.name_filter(),
        app: parameters.app,
        mode: parameters.mode,
        after: newest,
        is_new: true,
        has_skipped,
        rows,
    }))
}

#[derive(Template)]
#[template(path = "not_found.html")]
struct NotFoundPage {
    message: &'static str,
    link: &'static str,
    label: &'static str,
}

/// Leads to a page that lists what there is.
pub fn not_found(message: &'static str, link: &'static str, label: &'static str) -> Response {
    let mut response = respond(Ok(NotFoundPage { message, link, label }));
    if response.status() == StatusCode::OK {
        *response.status_mut() = StatusCode::NOT_FOUND;
    }
    response
}

pub async fn no_such_page() -> Response {
    not_found("This page does not exist", "/", "Go to the overview")
}

/// The name of the app with this ID, or of the choice of all apps.
pub fn app_name<'a>(apps: &'a [RegisteredApp], id: &'a str) -> &'a str {
    if id.is_empty() {
        return "All apps";
    }
    apps.iter().find(|app| app.id == id).map_or(id, |app| &app.name)
}

/// Whether the app with this ID has events, or any app if it is empty.
pub fn has_events(apps: &[RegisteredApp], id: &str) -> bool {
    apps.iter()
        .any(|app| (id.is_empty() || app.id == id) && app.last_event.is_some())
}

/// The ID of the app to show the keys of, or empty if there are several.
pub fn app_with_keys(apps: &[RegisteredApp], id: &str) -> String {
    match apps {
        [app] => app.id.clone(),
        _ => apps
            .iter()
            .find(|app| app.id == id)
            .map(|app| app.id.clone())
            .unwrap_or_default(),
    }
}

pub fn respond<T: Template>(page: Result<T, String>) -> Response {
    match page.and_then(|page| page.render().map_err(|error| error.to_string())) {
        // Proxies must not add scripts either, as Cloudflare does for its own analytics.
        Ok(html) => ([(header::CACHE_CONTROL, "no-store, no-transform")], Html(html)).into_response(),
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ages_are_rounded_down() {
        const MINUTE: i64 = 60_000;
        for (age, expected) in [
            // The clock of the server was set back.
            (-MINUTE, "less than a minute ago"),
            (MINUTE - 1, "less than a minute ago"),
            (MINUTE, "1 minute ago"),
            (60 * MINUTE - 1, "59 minutes ago"),
            (60 * MINUTE, "1 hour ago"),
            (24 * 60 * MINUTE - 1, "23 hours ago"),
            (24 * 60 * MINUTE, "1 day ago"),
            (400 * 24 * 60 * MINUTE, "400 days ago"),
        ] {
            assert_eq!(format_age(1_000_000_000_000 - age, 1_000_000_000_000), expected);
        }
    }
}
