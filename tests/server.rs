use axum::{
    Router,
    body::{Body, to_bytes},
    http::{Method, Request, StatusCode, header},
};
use base64::{Engine, prelude::BASE64_STANDARD};
use plainstats::{App, Config, db::Database, router};
use serde_json::{Value, json};
use time::{Duration, OffsetDateTime, format_description::well_known::Rfc3339};
use tower::ServiceExt;

fn server() -> Router {
    let config = Config {
        address: String::new(),
        database: String::new(),
        namespace: "com.example".into(),
        password: "secret".into(),
    };
    router(App::new(config, Database::open(":memory:").unwrap()))
}

fn event(name: &str) -> Value {
    json!({
        "appID": "abc", "clientUser": "raw-user-hash", "sessionID": "S1", "type": name,
        "receivedAt": "2026-12-23T04:05:06.789Z", "isTestMode": "true", "floatValue": 42.5, "Level.number": 3,
    })
}

async fn send(server: &Router, request: Request<Body>) -> (StatusCode, String) {
    let response = server.clone().oneshot(request).await.unwrap();
    let status = response.status();
    let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    (status, String::from_utf8(body.to_vec()).unwrap())
}

async fn ingest(server: &Router, path: &str, body: &Value) -> (StatusCode, String) {
    let request = Request::post(path)
        .header(header::CONTENT_TYPE, "application/json; charset=utf-8")
        .body(body.to_string().into())
        .unwrap();
    send(server, request).await
}

async fn open(server: &Router, path: &str) -> String {
    let login = format!("Basic {}", BASE64_STANDARD.encode("me:secret"));
    let request = Request::get(path)
        .header(header::AUTHORIZATION, login)
        .body(Body::empty())
        .unwrap();
    let (status, body) = send(server, request).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    body
}

fn count(html: &str) -> usize {
    html.matches("<tr class=\"event").count()
}

#[tokio::test]
async fn events_appear_on_the_page() {
    let server = server();
    let answer = ingest(
        &server,
        "/v3/com.example/",
        &json!([event("Level.done"), event("Other")]),
    )
    .await;
    assert_eq!(answer, (StatusCode::OK, "2".into()));
    let page = open(&server, "/live").await;
    assert_eq!(count(&page), 2);
    for text in ["Level.done", "Dec 23 04:05:06", "42.5", "Level.number", "ABC"] {
        assert!(page.contains(text), "{text} is missing");
    }
    assert!(!page.contains("raw-user"), "the identifier is hashed again");
}

#[tokio::test]
async fn repeated_batches_are_stored_once() {
    let server = server();
    // Two equal events in one batch are two events.
    let batch = json!([event("Twice"), event("Twice"), event("Once")]);
    for _ in 0..3 {
        assert_eq!(
            ingest(&server, "/v3/com.example/", &batch).await,
            (StatusCode::OK, "3".into())
        );
    }
    assert_eq!(count(&open(&server, "/live").await), 3);
}

#[tokio::test]
async fn one_invalid_event_rejects_the_batch() {
    let server = server();
    let changes = [
        ("appID", Value::Null),
        ("clientUser", json!(5)),
        ("receivedAt", json!("yesterday")),
        ("receivedAt", json!("2026-12-23T04:05:06")),
        ("type", json!("has space")),
        ("bad key", json!(1)),
        ("large", json!("x".repeat(1_000_000))),
    ];
    for (key, value) in changes {
        let mut invalid = event("Invalid");
        invalid[key] = value;
        let (status, message) = ingest(&server, "/v3/com.example/", &json!([event("Valid"), invalid])).await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{key}");
        assert!(message.starts_with("event 1: "), "{message}");
    }
    assert_eq!(
        ingest(&server, "/v3/com.example/", &event("NoArray")).await.0,
        StatusCode::UNPROCESSABLE_ENTITY
    );
    assert_eq!(count(&open(&server, "/live").await), 0);
}

#[tokio::test]
async fn unknown_namespace_is_an_error() {
    let answer = ingest(&server(), "/v3/example/", &json!([event("A")])).await;
    assert_eq!(answer, (StatusCode::NOT_FOUND, "unknown namespace 'example'".into()));
}

#[tokio::test]
async fn dashboard_needs_the_password() {
    let server = server();
    for path in [
        "/",
        "/live",
        "/rows",
        "/assets/app.css",
        "/assets/filters.js",
        "/assets/overview.js",
        "/assets/favicon.svg",
    ] {
        for login in [None, Some("me:wrong"), Some("me:")] {
            let mut request = Request::get(path);
            if let Some(login) = login {
                request = request.header(
                    header::AUTHORIZATION,
                    format!("Basic {}", BASE64_STANDARD.encode(login)),
                );
            }
            let (status, _) = send(&server, request.body(Body::empty()).unwrap()).await;
            assert_eq!(status, StatusCode::UNAUTHORIZED, "{path}");
        }
    }
}

#[tokio::test]
async fn rows_and_filters() {
    let server = server();
    let mut production = event("Real");
    production["isTestMode"] = json!("false");
    production["appID"] = json!("other");
    ingest(&server, "/v3/com.example/", &json!([event("Debug"), production])).await;
    assert_eq!(count(&open(&server, "/live?mode=test").await), 1);
    assert!(open(&server, "/live?mode=production").await.contains("Real"));
    assert!(open(&server, "/live?app=ABC&mode=").await.contains("Debug"));
    assert_eq!(count(&open(&server, "/rows?after=1").await), 1);
    let nothing_new = open(&server, "/rows?after=2&app=A%26B&mode=test").await;
    assert_eq!(count(&nothing_new), 0);
    assert!(nothing_new.contains("after=2"), "the position is kept");
    assert!(nothing_new.contains("app=A%26B"), "the filter is kept: {nothing_new}");
}

#[tokio::test]
async fn html_is_escaped() {
    let server = server();
    let mut attack = event("A");
    attack["text"] = json!("<script>alert(1)</script>");
    attack["sessionID"] = json!("<b>");
    ingest(&server, "/v3/com.example/", &json!([attack])).await;
    let page = open(&server, "/live").await;
    assert!(!page.contains("<script>alert") && !page.contains("<b>"));
}

#[tokio::test]
async fn games_in_the_browser_may_send_events() {
    let request = Request::builder()
        .method(Method::OPTIONS)
        .uri("/v3/com.example/")
        .header(header::ORIGIN, "https://game.example")
        .header(header::ACCESS_CONTROL_REQUEST_METHOD, "POST")
        .header(header::ACCESS_CONTROL_REQUEST_HEADERS, "content-type")
        .body(Body::empty())
        .unwrap();
    let response = server().oneshot(request).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(response.headers()[header::ACCESS_CONTROL_ALLOW_ORIGIN], "*");
}

/// A production event of a player, sent some time ago.
fn played(user: &str, session: &str, ago: Duration) -> Value {
    let mut event = event("Level.done");
    event["clientUser"] = json!(user);
    event["sessionID"] = json!(session);
    event["isTestMode"] = json!("false");
    event["receivedAt"] = json!((OffsetDateTime::now_utc() - ago).format(&Rfc3339).unwrap());
    event
}

/// The three totals of the overview, each with its change.
fn totals(html: &str) -> Vec<String> {
    html.split("<dd ")
        .skip(1)
        .map(|part| {
            let text = part.split_once('>').unwrap().1;
            text.split_once("</dd>").unwrap().0.trim().to_owned()
        })
        .collect()
}

/// Players, sessions and new installs of a day.
fn day(html: &str, ago: Duration) -> Vec<String> {
    let date = (OffsetDateTime::now_utc() - ago).date();
    let row = html
        .split_once(&format!("datetime=\"{date}\""))
        .expect("the day is listed")
        .1;
    let row = row.split_once("</tr>").unwrap().0;
    row.split("<td class=\"cell\">")
        .skip(1)
        .map(|cell| cell.split_once("</td>").unwrap().0.to_owned())
        .collect()
}

#[tokio::test]
async fn overview_counts_per_day_and_in_total() {
    let server = server();
    let mut install = played("anna", "S1", Duration::days(2));
    install["type"] = json!("TelemetryDeck.Acquisition.newInstallDetected");
    let batch = json!([
        install,
        played("anna", "S1", Duration::days(2)),
        played("ben", "S2", Duration::days(2)),
        // The same player on another day, in two sessions.
        played("anna", "S3", Duration::ZERO),
        played("anna", "S4", Duration::ZERO),
        event("Test"),
    ]);
    ingest(&server, "/v3/com.example/", &batch).await;
    let page = open(&server, "/").await;
    assert_eq!(day(&page, Duration::days(2)), ["2", "2", "1"]);
    assert_eq!(
        day(&page, Duration::days(1)),
        ["0", "0", "0"],
        "days without events are listed"
    );
    assert_eq!(day(&page, Duration::ZERO), ["1", "2", "0"]);
    let none = "none in the previous 30 days";
    assert_eq!(totals(&page), ["2", none, "4", none, "1", none]);
    assert_eq!(page.matches("<time ").count(), 30);
    assert_eq!(open(&server, "/?days=7").await.matches("<time ").count(), 7);
    assert_eq!(open(&server, "/?days=all").await.matches("<time ").count(), 30);
}

#[tokio::test]
async fn overview_compares_with_the_same_time_of_the_previous_period() {
    let server = server();
    let minute = Duration::minutes(1);
    let batch = json!([
        played("a", "S1", Duration::ZERO),
        played("b", "S2", Duration::ZERO),
        played("c", "S3", Duration::ZERO),
        played("d", "S4", Duration::days(7) + minute),
        played("e", "S5", Duration::days(8)),
        // Before both periods.
        played("f", "S6", Duration::days(15)),
    ]);
    ingest(&server, "/v3/com.example/", &batch).await;
    let page = open(&server, "/?days=7").await;
    assert_eq!(totals(&page)[..2], ["3", "+50% vs previous 7 days"]);
}

#[tokio::test]
async fn overview_filters() {
    let server = server();
    let mut other = played("ben", "S2", Duration::ZERO);
    other["appID"] = json!("other");
    ingest(
        &server,
        "/v3/com.example/",
        &json!([played("anna", "S1", Duration::ZERO), other]),
    )
    .await;
    assert_eq!(totals(&open(&server, "/").await)[0], "2");
    assert_eq!(totals(&open(&server, "/?app=OTHER").await)[0], "1");
    let page = open(&server, "/?app=OTHER&mode=test").await;
    assert!(page.contains("No test events in the last 30 days"));
    assert!(page.contains("/?app=OTHER&amp;days=30&amp;mode=production"));
    assert!(
        open(&server, "/?app=NOTHING")
            .await
            .contains("No events in the last 30 days")
    );
}

#[tokio::test]
async fn overview_without_production_events() {
    let server = server();
    assert!(open(&server, "/").await.contains("No events yet"));
    let mut test = played("anna", "S1", Duration::ZERO);
    test["isTestMode"] = json!("true");
    ingest(&server, "/v3/com.example/", &json!([test])).await;
    assert!(
        open(&server, "/")
            .await
            .contains("Only test events in the last 30 days")
    );
    assert_eq!(totals(&open(&server, "/?mode=test").await)[0], "1");
}
