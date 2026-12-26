//! Logging in with the user name and password from the settings.

use std::time::Duration;

use askama::Template;
use axum::{
    Form,
    extract::{Query, Request, State},
    http::{Extensions, HeaderMap, Method, StatusCode, header},
    middleware::Next,
    response::{AppendHeaders, IntoResponse, Redirect, Response},
};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;
use tokio::{sync::Semaphore, time::sleep};

use crate::{
    App, Config,
    db::DAY,
    limit,
    web::{cookie, new_cookie, now, respond},
};

const COOKIE: &str = "plainstats_session";
const SESSION_DAYS: i64 = 30;

/// Guessing the password is limited to a few attempts at a time, each with a delay if it is wrong.
/// Each address can also only try a few wrong ones.
static ATTEMPTS: Semaphore = Semaphore::const_new(4);
const DELAY: Duration = Duration::from_millis(500);

#[derive(Template)]
#[template(path = "login.html")]
struct LoginPage {
    user: String,
    /// The page to open after the login.
    next: String,
    is_wrong: bool,
    /// Too many wrong passwords from this address.
    is_blocked: bool,
}

#[derive(Deserialize, Default)]
#[serde(default)]
pub struct Parameters {
    next: String,
}

#[derive(Deserialize)]
pub struct Login {
    user: String,
    password: String,
    #[serde(default)]
    next: String,
}

/// The hash of the session that a request belongs to. All pages behind the login can get it as an `Extension`.
#[derive(Clone, Copy, PartialEq)]
pub struct Session(pub [u8; 32]);

/// Lets only requests with a valid session through.
pub async fn protect(State(app): State<App>, mut request: Request, next: Next) -> Response {
    if let Some(token) = session_token(request.headers()) {
        let hash = session_hash(token, &app.config);
        match app.write(move |database| database.has_session(&hash, now())).await {
            Ok(true) => {
                request.extensions_mut().insert(Session(hash));
                return crate::notifications::VISIBLE
                    .scope(app.config.notifications, next.run(request))
                    .await;
            }
            Ok(false) => {}
            Err(error) => return failed(&error),
        }
    }
    if request.headers().contains_key("hx-request") {
        // The page itself has to go to the login, not the part of it that is updated.
        return (StatusCode::UNAUTHORIZED, [("hx-refresh", "true")]).into_response();
    }
    let page = request.uri().path_and_query().map_or("/", |path| path.as_str());
    if request.method() != Method::GET || page == "/" {
        return Redirect::to("/login").into_response();
    }
    let encoded: String = page
        .bytes()
        .map(|byte| match byte {
            b'/' | b'-' | b'.' | b'_' => char::from(byte).to_string(),
            _ if byte.is_ascii_alphanumeric() => char::from(byte).to_string(),
            _ => format!("%{byte:02X}"),
        })
        .collect();
    Redirect::to(&format!("/login?next={encoded}")).into_response()
}

pub async fn show(Query(parameters): Query<Parameters>) -> Response {
    respond(Ok(LoginPage {
        user: String::new(),
        next: parameters.next,
        is_wrong: false,
        is_blocked: false,
    }))
}

pub async fn log_in(
    State(app): State<App>,
    headers: HeaderMap,
    extensions: Extensions,
    Form(form): Form<Login>,
) -> Response {
    // Counted before the check, so attempts that are sent at once count too.
    let address = limit::client_address(&headers, &extensions);
    if let Err(wait) = app.login_limit.take(address) {
        let mut response = respond(Ok(LoginPage {
            user: form.user,
            next: form.next,
            is_wrong: false,
            is_blocked: true,
        }));
        *response.status_mut() = StatusCode::TOO_MANY_REQUESTS;
        let wait = limit::seconds(wait).parse().expect("digits are a valid header");
        response.headers_mut().insert(header::RETRY_AFTER, wait);
        return response;
    }
    let _attempt = ATTEMPTS.acquire().await.expect("the semaphore is never closed");
    // Both are always compared, so the time does not reveal which one is wrong.
    if !(is_equal(&form.user, &app.config.user) & is_equal(&form.password, &app.config.password)) {
        sleep(DELAY).await;
        let mut response = respond(Ok(LoginPage {
            user: form.user,
            next: form.next,
            is_wrong: true,
            is_blocked: false,
        }));
        *response.status_mut() = StatusCode::UNPROCESSABLE_ENTITY;
        return response;
    }
    // Only wrong passwords count.
    app.login_limit.give_back(address);

    let mut bytes = [0; 32];
    getrandom::fill(&mut bytes).expect("the system provides random numbers");
    let token = hex::encode(bytes);
    let hash = session_hash(&token, &app.config);
    let result = app
        .write(move |database| database.add_session(&hash, now(), now() + SESSION_DAYS * DAY))
        .await;
    if let Err(error) = result {
        return failed(&error);
    }
    let next = if is_local(&form.next) { &form.next } else { "/" };
    (
        set_cookie(&token, SESSION_DAYS * DAY / 1000, &headers),
        Redirect::to(next),
    )
        .into_response()
}

pub async fn log_out(State(app): State<App>, headers: HeaderMap) -> Response {
    if let Some(token) = session_token(&headers) {
        let hash = session_hash(token, &app.config);
        if let Err(error) = app.write(move |database| database.delete_session(&hash)).await {
            return failed(&error);
        }
        crate::notifications::forget_draft(&app, Session(hash));
    }
    (set_cookie("", 0, &headers), Redirect::to("/login")).into_response()
}

fn session_token(headers: &HeaderMap) -> Option<&str> {
    cookie(headers, COOKIE)
}

/// What is stored of a session. A new user name or password ends all sessions, because the hash changes.
fn session_hash(token: &str, config: &Config) -> [u8; 32] {
    Sha256::new()
        .chain_update(Sha256::digest(token))
        .chain_update(Sha256::digest(&config.user))
        .chain_update(Sha256::digest(&config.password))
        .finalize()
        .into()
}

fn set_cookie(token: &str, seconds: i64, headers: &HeaderMap) -> AppendHeaders<[(header::HeaderName, String); 1]> {
    AppendHeaders([(header::SET_COOKIE, new_cookie(COOKIE, token, seconds, headers))])
}

/// Hashes have the same length, so the comparison does not reveal the length of the password.
fn is_equal(given: &str, expected: &str) -> bool {
    Sha256::digest(given).ct_eq(&Sha256::digest(expected)).into()
}

/// Whether this is a page of the dashboard. Browsers take "//" and "/\" for the start of another website.
fn is_local(page: &str) -> bool {
    page.starts_with('/') && !page[1..].starts_with(['/', '\\']) && page.bytes().all(|byte| byte.is_ascii_graphic())
}

fn failed(error: &str) -> Response {
    eprintln!("Checking the login failed: {error}");
    (
        StatusCode::INTERNAL_SERVER_ERROR,
        "Something went wrong, see the server log",
    )
        .into_response()
}
