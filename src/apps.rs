//! The apps, and the keys that SDKs need.

use std::time::{Duration, Instant};

use askama::Template;
use axum::{
    Form,
    extract::{Path, Query, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Redirect, Response},
};
use serde::Deserialize;
use tokio::time::{sleep, timeout};

use crate::{
    App,
    app_form::{Messages, checked},
    db::{AppDetails, Database, RegisteredApp},
    overview::grouped,
    web::{self, base_url, format_age, format_time, now, respond},
};

/// The apps with the same namespace.
struct Group {
    namespace: String,
    apps: Vec<AppView>,
}

struct AppView {
    app: RegisteredApp,
    /// Empty if there are no events.
    last_event: String,
}

#[derive(Template)]
#[template(path = "apps.html")]
struct AppsPage {
    groups: Vec<Group>,
    adding: bool,
    form: AppDetails,
    errors: Messages,
}

#[derive(Template)]
#[template(path = "app.html")]
struct AppPage {
    app: RegisteredApp,
    base_url: String,
    /// When the last event arrived, and how long ago. Empty if there are no events.
    last_event: String,
    last_event_age: String,
    events: String,
    form: AppDetails,
    errors: Messages,
    saved: bool,
    editing: bool,
    deleting: bool,
    delete_error: String,
}

#[derive(Deserialize, Default)]
#[serde(default)]
pub struct Parameters {
    /// The one to open: "add", "edit" or "delete".
    dialog: String,
    saved: bool,
}

#[derive(Deserialize)]
pub struct Confirmation {
    name: String,
}

pub async fn list(State(app): State<App>, Query(parameters): Query<Parameters>) -> Response {
    list_page(&app, parameters.dialog == "add", None).await
}

/// `rejected` is a form that was sent, and what is wrong with it.
async fn list_page(app: &App, adding: bool, rejected: Option<(AppDetails, Messages)>) -> Response {
    let is_error = rejected.is_some();
    let result = app.read(|database| database.apps()).await;
    let page = result.map(|apps| {
        let namespaces = namespaces(&apps);
        let (form, errors) = rejected.unwrap_or_else(|| {
            // Most likely, the next app has the same namespace.
            let form = AppDetails {
                namespace: namespaces.first().cloned().unwrap_or_default(),
                ..AppDetails::default()
            };
            (form, Messages::default())
        });
        let groups = namespaces.iter().map(|namespace| Group {
            namespace: namespace.clone(),
            apps: apps
                .iter()
                .filter(|app| app.namespace == *namespace)
                .map(|app| AppView {
                    app: app.clone(),
                    last_event: app.last_event.map(format_time).unwrap_or_default(),
                })
                .collect(),
        });
        AppsPage {
            groups: groups.collect(),
            adding: adding || is_error,
            form,
            errors,
        }
    });
    with_error_status(is_error, respond(page))
}

pub async fn create(State(app): State<App>, Form(form): Form<AppDetails>) -> Response {
    let details = match checked(&form) {
        Ok(details) => details,
        Err(errors) => return list_page(&app, true, Some((form, errors))).await,
    };
    let id = new_id();
    let path = format!("/apps/{id}");
    match app.write(move |database| database.add_app(&id, &details)).await {
        Ok(()) => Redirect::to(&path).into_response(),
        Err(error) => failed(&error),
    }
}

/// What is different from the usual page of an app.
#[derive(Default)]
struct Changes {
    rejected: Option<(AppDetails, Messages)>,
    saved: bool,
    editing: bool,
    deleting: bool,
    delete_error: String,
}

pub async fn show(
    State(app): State<App>,
    Path(id): Path<String>,
    Query(parameters): Query<Parameters>,
    headers: HeaderMap,
) -> Response {
    let changes = Changes {
        saved: parameters.saved,
        editing: parameters.dialog == "edit",
        deleting: parameters.dialog == "delete",
        ..Changes::default()
    };
    app_page(&app, id, &headers, changes).await
}

async fn app_page(app: &App, id: String, headers: &HeaderMap, changes: Changes) -> Response {
    let result = app
        .read(move |database| {
            let Some(found) = database.apps()?.into_iter().find(|app| app.id == id) else {
                return Ok(None);
            };
            let events = database.count_events(&found.id)?;
            Ok(Some((found, events)))
        })
        .await;
    let (found, events) = match result {
        Ok(Some(found)) => found,
        Ok(None) => return not_found(),
        Err(error) => return failed(&error),
    };
    let is_error = changes.rejected.is_some() || !changes.delete_error.is_empty();
    let (form, errors) = changes.rejected.unwrap_or_else(|| {
        let form = AppDetails {
            namespace: found.namespace.clone(),
            name: found.name.clone(),
            store_url: found.store_url.clone(),
        };
        (form, Messages::default())
    });
    let page = AppPage {
        last_event: found.last_event.map(format_time).unwrap_or_default(),
        last_event_age: found.last_event.map(|time| format_age(time, now())).unwrap_or_default(),
        app: found,
        base_url: base_url(headers),
        events: grouped(events),
        form,
        errors,
        saved: changes.saved,
        editing: changes.editing,
        deleting: changes.deleting,
        delete_error: changes.delete_error,
    };
    with_error_status(is_error, respond(Ok(page)))
}

pub async fn update(
    State(app): State<App>,
    Path(id): Path<String>,
    headers: HeaderMap,
    Form(form): Form<AppDetails>,
) -> Response {
    let details = match checked(&form) {
        Ok(details) => details,
        Err(errors) => {
            let changes = Changes {
                rejected: Some((form, errors)),
                editing: true,
                ..Changes::default()
            };
            return app_page(&app, id, &headers, changes).await;
        }
    };
    match app.write(move |database| database.update_app(&id, &details)).await {
        // Relative to the address of the form, which has the ID.
        Ok(true) => Redirect::to("?saved=true").into_response(),
        Ok(false) => not_found(),
        Err(error) => failed(&error),
    }
}

/// Deletes the app with all its events, if its name was typed to confirm.
pub async fn delete(
    State(app): State<App>,
    Path(id): Path<String>,
    headers: HeaderMap,
    Form(form): Form<Confirmation>,
) -> Response {
    let old = id.clone();
    match app
        .write(move |database| database.delete_app(&old, form.name.trim()))
        .await
    {
        Ok(true) => {
            // The events of a small app are gone when the page is shown. The others are not shown anymore.
            let _ = timeout(Duration::from_millis(500), tokio::spawn(delete_events(app))).await;
            Redirect::to("/apps").into_response()
        }
        Ok(false) => {
            let changes = Changes {
                deleting: true,
                delete_error: "Nothing was deleted: this is not the name of the app.".into(),
                ..Changes::default()
            };
            app_page(&app, id, &headers, changes).await
        }
        Err(error) => failed(&error),
    }
}

fn namespaces(apps: &[RegisteredApp]) -> Vec<String> {
    let mut namespaces: Vec<String> = apps.iter().map(|app| app.namespace.clone()).collect();
    namespaces.sort();
    namespaces.dedup();
    namespaces
}

/// Deletes what is left of the events of deleted apps. This can take minutes, so others can write in between.
pub async fn delete_events(app: App) {
    loop {
        let started = Instant::now();
        match app.write(Database::delete_some_events).await {
            Ok(true) => sleep(started.elapsed()).await,
            Ok(false) => return,
            Err(error) => {
                eprintln!("Deleting the events of a deleted app failed: {error}");
                return;
            }
        }
    }
}

/// Restores from another process can bring back unfinished deletions at any time.
pub async fn keep_deleting_events(app: App) {
    delete_events_periodically(app, Duration::from_secs(15)).await;
}

async fn delete_events_periodically(app: App, interval: Duration) {
    loop {
        delete_events(app.clone()).await;
        sleep(interval).await;
    }
}

/// A random UUID. In uppercase, as SDKs may send the ID in any case and it is stored like this.
fn new_id() -> String {
    let mut bytes = [0; 16];
    getrandom::fill(&mut bytes).expect("the system provides random numbers");
    bytes[6] = bytes[6] & 0x0f | 0x40;
    bytes[8] = bytes[8] & 0x3f | 0x80;
    let hex = hex::encode_upper(bytes);
    [&hex[..8], &hex[8..12], &hex[12..16], &hex[16..20], &hex[20..]].join("-")
}

fn with_error_status(is_error: bool, mut response: Response) -> Response {
    if is_error && response.status().is_success() {
        *response.status_mut() = StatusCode::UNPROCESSABLE_ENTITY;
    }
    response
}

fn not_found() -> Response {
    web::not_found("This app does not exist", "/apps", "Show my apps")
}

fn failed(error: &str) -> Response {
    eprintln!("Changing the apps failed: {error}");
    (
        StatusCode::INTERNAL_SERVER_ERROR,
        "Something went wrong, see the server log",
    )
        .into_response()
}

#[cfg(test)]
mod restore_tests {
    use super::*;

    #[tokio::test]
    async fn cleanup_resumes_after_a_restore_in_another_connection() {
        let place = std::env::temp_dir().join(format!("plainstats-restore-deleted-{}", getrandom::u64().unwrap()));
        std::fs::create_dir_all(&place).unwrap();
        let path = place.join("database.db").to_str().unwrap().to_owned();
        let backup = place.join("before.db").to_str().unwrap().to_owned();
        let mut db = Database::open(&path).unwrap();
        db.add_app("ABC", &AppDetails::default()).unwrap();
        let json = serde_json::json!([{"appID":"ABC", "clientUser":"u", "sessionID":"s", "type":"A", "receivedAt":"2026-12-23T04:05:06.789Z", "isTestMode":"false"}]);
        db.insert(&crate::event::parse_batch(json.to_string().as_bytes()).unwrap())
            .unwrap();
        db.delete_app("ABC", "").unwrap();
        crate::db::back_up(&path, &backup).unwrap();
        let app = App::new(crate::Config {
            address: String::new(),
            database: path.clone(),
            user: String::new(),
            password: String::new(),
            rate_limit: 0,
            notifications: false,
            update_check: false,
        })
        .unwrap();
        let worker = tokio::spawn(delete_events_periodically(app.clone(), Duration::from_millis(20)));
        async fn wait_for_count(path: &str, expected: i64) {
            tokio::time::timeout(Duration::from_secs(5), async {
                loop {
                    let count = crate::db::read(path, |db| db.count_events("ABC")).unwrap();
                    if count == expected {
                        break;
                    }
                    sleep(Duration::from_millis(10)).await;
                }
            })
            .await
            .unwrap();
        }
        wait_for_count(&path, 0).await;
        crate::backups::restore_file(&path, &backup).unwrap();
        // The restored copy contains the events and the outstanding deletion.
        wait_for_count(&path, 0).await;
        worker.abort();
        drop(app);
        drop(db);
        std::fs::remove_dir_all(place).unwrap();
    }
}
