//! The errors that apps report with their SDK: how often each occurred, for how many users and in which versions.

use askama::Template;
use axum::{
    extract::{Query, State},
    response::Response,
};

use crate::{
    App,
    db::{ERROR, ErrorCounts, RegisteredApp, Segment},
    overview::{Total, grouped, total},
    selection::{PERIODS, Parameters, Selection},
    web::{MAX_VALUE_LENGTH, app_name, app_with_keys, has_events, respond, shorten},
};

/// More are only possible if an app puts changing values into the IDs.
const ROW_LIMIT: usize = 100;
/// Of each error, those with the most users.
const VERSION_LIMIT: usize = 3;
const MAX_LABEL_LENGTH: usize = 60;

#[derive(Template)]
#[template(path = "errors.html")]
struct ErrorsPage {
    apps: Vec<RegisteredApp>,
    app: String,
    is_test: bool,
    days: i64,
    segment: Segment,
    totals: [Total; 2],
    has_errors: bool,
    /// There are events in this period, but maybe no errors.
    has_events_in_period: bool,
    /// One of the selected apps has events, but maybe not in this period.
    has_events: bool,
    app_with_keys: String,
    /// There are events in this period, but only in the other mode.
    other_mode_has_events: bool,
}

impl ErrorsPage {
    fn app_name(&self) -> &str {
        app_name(&self.apps, &self.app)
    }

    /// The rest of a link that changes the app.
    fn other_filters(&self) -> String {
        let mode = if self.is_test { "test" } else { "production" };
        format!("&mode={mode}&days={}", self.days)
    }

    /// The rest of a link that changes another filter.
    fn view(&self) -> &str {
        ""
    }
}

pub async fn page(State(app): State<App>, Query(parameters): Query<Parameters>) -> Response {
    let selection = Selection::new(parameters);
    let selected = selection.clone();
    let result = app
        .read(move |database| {
            let apps = database.apps()?;
            let range = selected.range(&apps);
            let errors = database.event_counts(&range, Some(ERROR))?.0;
            let previous = database.event_counts(&selected.previous(&range), Some(ERROR))?.0;
            let has_events = errors[0] > 0 || database.has_events(&range)?;
            let other_mode_has_events = !has_events && database.has_events(&selected.other_mode(&range))?;
            Ok((apps, errors, previous, has_events, other_mode_has_events))
        })
        .await;

    respond(result.map(
        |(apps, [count, users], previous, has_events_in_period, other_mode_has_events)| ErrorsPage {
            has_events: has_events(&apps, &selection.app),
            app_with_keys: app_with_keys(&apps, &selection.app),
            apps,
            app: selection.app,
            is_test: selection.is_test,
            days: selection.days,
            segment: selection.segment,
            totals: [
                total("Errors", count, previous[0], selection.days),
                total("Affected users", users, previous[1], selection.days),
            ],
            has_errors: count > 0,
            has_events_in_period,
            other_mode_has_events,
        },
    ))
}

struct VersionView {
    label: String,
    users: String,
    /// The filters of a link to the errors of this version.
    query: String,
}

struct RowView {
    label: String,
    has_id: bool,
    /// Both may be empty.
    category: String,
    message: String,
    count: String,
    /// In percent of the most frequent error.
    share: String,
    users: String,
    versions: Vec<VersionView>,
    hidden_versions: usize,
}

#[derive(Template)]
#[template(path = "errors_list.html")]
struct ErrorsPart {
    app: String,
    is_test: bool,
    days: i64,
    rows: Vec<RowView>,
    hidden_count: usize,
}

/// Reads the parameters of every error, so it can take seconds. The page does not wait for it.
pub async fn list(State(app): State<App>, Query(parameters): Query<Parameters>) -> Response {
    let selection = Selection::new(parameters);
    let selected = selection.clone();
    let result = app
        .read_slowly(move |database| database.errors(&selected.range(&database.apps()?), ROW_LIMIT))
        .await;

    respond(result.map(|(errors, hidden_count)| {
        let most = errors.first().map_or(1, |error| error.count);
        ErrorsPart {
            app: selection.app,
            is_test: selection.is_test,
            days: selection.days,
            rows: errors
                .into_iter()
                .map(|error| row(error, most, &selection.segment))
                .collect(),
            hidden_count,
        }
    }))
}

fn row(error: ErrorCounts, most: i64, segment: &Segment) -> RowView {
    let hidden_versions = error.versions.len().saturating_sub(VERSION_LIMIT);
    let versions = error.versions.into_iter().take(VERSION_LIMIT);
    RowView {
        has_id: error.id.is_some(),
        label: error
            .id
            .map_or_else(|| "(no ID)".into(), |id| shorten(id, MAX_VALUE_LENGTH)),
        category: error.category.map(category).unwrap_or_default(),
        message: shorten(error.message.unwrap_or_default(), MAX_VALUE_LENGTH),
        count: grouped(error.count),
        share: format!("{:.1}", error.count as f64 / most as f64 * 100.0),
        users: grouped(error.users),
        versions: versions
            .map(|(version, users)| VersionView {
                query: Segment {
                    version: Some(version.clone()),
                    ..segment.clone()
                }
                .query(),
                label: shorten(version, MAX_LABEL_LENGTH),
                users: grouped(users),
            })
            .collect(),
        hidden_versions,
    }
}

/// The SDKs only send these three, but apps can replace them.
fn category(value: String) -> String {
    match value.as_str() {
        "thrown-exception" => "Thrown exception".into(),
        "user-input" => "User input".into(),
        "app-state" => "App state".into(),
        _ => shorten(value, MAX_LABEL_LENGTH),
    }
}
