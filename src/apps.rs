//! The apps, and the keys that SDKs need.

use askama::Template;
use axum::{
    Form,
    extract::{Path, Query, State},
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Redirect, Response},
};
use serde::Deserialize;

use crate::{
    App,
    db::{AppDetails, RegisteredApp},
    event::is_valid_namespace,
    overview::grouped,
    web::{format_time, respond},
};

const MAX_NAME_CHARS: usize = 100;
const MAX_URL_CHARS: usize = 500;

/// The apps with the same namespace.
struct Group {
    namespace: String,
    apps: Vec<AppView>,
}

struct AppView {
    id: String,
    name: String,
    /// Empty if there are no events.
    last_event: String,
}

#[derive(Template)]
#[template(path = "apps.html")]
struct AppsPage {
    groups: Vec<Group>,
    adding: bool,
    form: AppDetails,
    error: String,
}

#[derive(Template)]
#[template(path = "app.html")]
struct AppPage {
    app: RegisteredApp,
    base_url: String,
    events: String,
    form: AppDetails,
    error: String,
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
async fn list_page(app: &App, adding: bool, rejected: Option<(AppDetails, String)>) -> Response {
    let is_error = rejected.is_some();
    let result = app.query(|database| database.apps()).await;
    let page = result.map(|apps| {
        let namespaces = namespaces(&apps);
        let (form, error) = rejected.unwrap_or_else(|| {
            // Most likely, the next app has the same namespace.
            let form = AppDetails {
                namespace: namespaces.first().cloned().unwrap_or_default(),
                ..AppDetails::default()
            };
            (form, String::new())
        });
        let groups = namespaces.iter().map(|namespace| Group {
            namespace: namespace.clone(),
            apps: apps
                .iter()
                .filter(|app| app.namespace == *namespace)
                .map(|app| AppView {
                    id: app.id.clone(),
                    name: app.name.clone(),
                    last_event: app.last_event.map(format_time).unwrap_or_default(),
                })
                .collect(),
        });
        AppsPage {
            groups: groups.collect(),
            adding: adding || is_error,
            form,
            error,
        }
    });
    with_error_status(is_error, respond(page))
}

pub async fn create(State(app): State<App>, Form(form): Form<AppDetails>) -> Response {
    let details = match checked(form) {
        Ok(details) => details,
        Err(rejected) => return list_page(&app, true, Some(rejected)).await,
    };
    let id = new_id();
    let path = format!("/apps/{id}");
    match app.query(move |database| database.add_app(&id, &details)).await {
        Ok(()) => Redirect::to(&path).into_response(),
        Err(error) => failed(&error),
    }
}

/// What is different from the usual page of an app.
#[derive(Default)]
struct Changes {
    rejected: Option<(AppDetails, String)>,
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
        .query(move |database| {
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
    let (form, error) = changes.rejected.unwrap_or_else(|| {
        let form = AppDetails {
            namespace: found.namespace.clone(),
            name: found.name.clone(),
            store_url: found.store_url.clone(),
        };
        (form, String::new())
    });
    let page = AppPage {
        app: found,
        base_url: base_url(headers),
        events: grouped(events),
        form,
        error,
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
    let details = match checked(form) {
        Ok(details) => details,
        Err(rejected) => {
            let changes = Changes {
                rejected: Some(rejected),
                editing: true,
                ..Changes::default()
            };
            return app_page(&app, id, &headers, changes).await;
        }
    };
    match app.query(move |database| database.update_app(&id, &details)).await {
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
        .query(move |database| database.delete_app(&old, form.name.trim()))
        .await
    {
        Ok(true) => Redirect::to("/apps").into_response(),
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

/// Without surrounding spaces, or as it was with the reason why it is not valid.
fn checked(form: AppDetails) -> Result<AppDetails, (AppDetails, String)> {
    let details = AppDetails {
        namespace: form.namespace.trim().to_owned(),
        name: form.name.trim().to_owned(),
        store_url: form.store_url.trim().to_owned(),
    };
    let url = &details.store_url;
    // Other schemes, such as javascript:, would be dangerous in a link.
    let is_web_address = ["https://", "http://"]
        .iter()
        .any(|scheme| url.strip_prefix(scheme).is_some_and(|rest| !rest.is_empty()));
    let error = if !is_valid_namespace(&details.namespace) || details.namespace.len() > MAX_NAME_CHARS {
        "The namespace may only contain letters, digits, '.', '_' and '-', and must not be 'w'.".to_owned()
    } else if details.name.is_empty() || details.name.chars().count() > MAX_NAME_CHARS {
        format!("The name needs 1 to {MAX_NAME_CHARS} characters.")
    } else if !url.is_empty() && (!is_web_address || url.chars().count() > MAX_URL_CHARS) {
        "The store page has to be an address that starts with https://.".to_owned()
    } else {
        return Ok(details);
    };
    Err((form, error))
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

/// The address the dashboard was opened with, because SDKs most likely reach the server there too.
fn base_url(headers: &HeaderMap) -> String {
    let get = |name| headers.get(name).and_then(|value| value.to_str().ok());
    let scheme = match get(header::HeaderName::from_static("x-forwarded-proto")) {
        Some("https") => "https",
        _ => "http",
    };
    format!("{scheme}://{}", get(header::HOST).unwrap_or("localhost"))
}

fn with_error_status(is_error: bool, mut response: Response) -> Response {
    if is_error && response.status().is_success() {
        *response.status_mut() = StatusCode::UNPROCESSABLE_ENTITY;
    }
    response
}

fn not_found() -> Response {
    (StatusCode::NOT_FOUND, "This app does not exist").into_response()
}

fn failed(error: &str) -> Response {
    eprintln!("Changing the apps failed: {error}");
    (
        StatusCode::INTERNAL_SERVER_ERROR,
        "Something went wrong, see the server log",
    )
        .into_response()
}
