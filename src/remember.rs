//! Remembers the filters that were chosen last, in a cookie: the server needs them before the page is drawn.

use axum::{
    extract::{Request, State},
    http::{HeaderValue, header},
    middleware::Next,
    response::{IntoResponse, Redirect, Response},
};
use form_urlencoded::Serializer;

use crate::{
    App,
    selection::PERIODS,
    web::{cookie, new_cookie},
};

const COOKIE: &str = "plainstats_filters";
/// Browsers do not keep cookies for much longer.
const SECONDS: i64 = 365 * 24 * 60 * 60;
/// Long enough for every ID, and short enough for a cookie.
const MAX_APP_LENGTH: usize = 200;

const MODE: &str = "mode";
/// Only in the cookie.
const LIVE_MODE: &str = "live";

type Pairs = Vec<(String, String)>;

/// Adds the remembered filters to an address without them, and remembers those that it has.
/// They are always in the address, so the back button and links to a page work as expected.
pub async fn filters(State(app): State<App>, request: Request, next: Next) -> Response {
    let path = request.uri().path().to_owned();
    let query = request.uri().query().unwrap_or_default().to_owned();
    let given = parse(&query);
    let mut remembered = parse(cookie(request.headers(), COOKIE).unwrap_or_default());
    remembered.retain(is_filter);

    // Live shows all events at first, the other pages those of production. So each has its own choice.
    let is_live = path == "/live";
    let (mode, other_mode) = if is_live { (LIVE_MODE, MODE) } else { (MODE, LIVE_MODE) };
    let mut missing = remembered.clone();
    missing.retain(|(key, _)| key != other_mode && (key != "days" || !is_live));
    for (key, _) in &mut missing {
        if key == mode {
            *key = MODE.into();
        }
    }
    missing.retain(|(key, _)| !has(&given, key));
    if let Some((_, id)) = missing.iter().find(|(key, id)| key == "app" && !id.is_empty()) {
        // It may have been deleted.
        let id = id.clone();
        let exists = app
            .read(move |database| Ok(database.apps()?.iter().any(|app| app.id == id)))
            .await;
        if exists != Ok(true) {
            missing.retain(|(key, _)| key != "app");
        }
    }
    if !missing.is_empty() {
        let separator = if query.is_empty() { "" } else { "&" };
        return Redirect::to(&format!("{path}?{query}{separator}{}", format(&missing))).into_response();
    }

    // A link to the events with one name is not a choice for all others.
    let is_choice = |key: &str| key != MODE || !is_live || !has(&given, "name");
    let mut chosen: Pairs = given
        .iter()
        .filter(|pair| is_filter(pair) && is_choice(&pair.0))
        .cloned()
        .collect();
    for (key, _) in &mut chosen {
        if key == MODE {
            *key = mode.into();
        }
    }
    let new_cookie = (!chosen.is_empty()).then(|| {
        remembered.retain(|(key, _)| !has(&chosen, key));
        remembered.extend(chosen);
        new_cookie(COOKIE, &format(&remembered), SECONDS, request.headers())
    });
    let mut response = next.run(request).await;
    // An address that is not valid must not come back with every visit.
    if response.status().is_success()
        && let Some(value) = new_cookie.and_then(|cookie| HeaderValue::from_str(&cookie).ok())
    {
        response.headers_mut().append(header::SET_COOKIE, value);
    }
    response
}

fn is_filter((key, value): &(String, String)) -> bool {
    match key.as_str() {
        "app" => value.len() <= MAX_APP_LENGTH,
        // Empty for both, under Live.
        MODE | LIVE_MODE => ["", "production", "test"].contains(&value.as_str()),
        "days" => value.parse().is_ok_and(|days| PERIODS.contains(&days)),
        _ => false,
    }
}

fn has(pairs: &Pairs, key: &str) -> bool {
    pairs.iter().any(|(other, _)| other == key)
}

fn parse(query: &str) -> Pairs {
    form_urlencoded::parse(query.as_bytes()).into_owned().collect()
}

fn format(pairs: &Pairs) -> String {
    Serializer::new(String::new()).extend_pairs(pairs).finish()
}
