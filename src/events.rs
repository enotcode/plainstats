//! How often each event was sent, and by how many users.

use std::collections::HashMap;

use askama::Template;
use axum::{
    extract::{Query, State},
    response::Response,
};
use serde::Deserialize;

use crate::{
    App,
    db::{ERROR, EventCounts, RegisteredApp, Segment},
    overview::grouped,
    selection::{PERIODS, Parameters, Selection, change},
    web::{NO_NAME, app_name, app_with_keys, has_events, respond},
};

/// SDKs send events with this prefix by themselves.
pub const SDK_PREFIX: &str = "TelemetryDeck.";

/// More are only possible if an app puts changing values into the names.
const ROW_LIMIT: usize = 1000;

#[derive(Deserialize, Default)]
#[serde(default)]
pub struct View {
    /// "app" or "sdk".
    from: String,
}

struct RowView {
    name: String,
    /// Empty for events without a name.
    name_in_link: String,
    count: String,
    /// In percent of the most frequent event.
    share: String,
    change: String,
    users: String,
}

#[derive(Template)]
#[template(path = "events.html")]
struct EventsPage {
    apps: Vec<RegisteredApp>,
    app: String,
    is_test: bool,
    days: i64,
    segment: Segment,
    from_sdk: bool,
    /// How many different events there are.
    own_count: usize,
    sdk_count: usize,
    has_errors: bool,
    rows: Vec<RowView>,
    hidden_count: usize,
    has_events: bool,
    app_with_keys: String,
    /// There are events in this period, but only in the other mode.
    other_mode_has_events: bool,
}

impl EventsPage {
    fn app_name(&self) -> &str {
        app_name(&self.apps, &self.app)
    }

    /// The rest of a link that changes the app.
    fn other_filters(&self) -> String {
        let mode = if self.is_test { "test" } else { "production" };
        format!("&mode={mode}&days={}{}", self.days, self.view())
    }

    /// The rest of a link that changes another filter.
    fn view(&self) -> &str {
        if self.from_sdk { "&from=sdk" } else { "" }
    }
}

pub async fn page(State(app): State<App>, Query(parameters): Query<Parameters>, Query(view): Query<View>) -> Response {
    let selection = Selection::new(parameters);
    let selected = selection.clone();
    let result = app
        .read(move |database| {
            let apps = database.apps()?;
            let range = selected.range(&apps);
            let events = database.events(&range)?;
            let previous = database.events(&selected.previous(&range))?;
            let other_mode_has_events = events.is_empty() && database.has_events(&selected.other_mode(&range))?;
            Ok((apps, events, previous, other_mode_has_events))
        })
        .await;

    respond(result.map(|(apps, events, previous, other_mode_has_events)| {
        let (sdk, own): (Vec<_>, Vec<_>) = events.into_iter().partition(is_from_sdk);
        let (own_count, sdk_count) = (own.len(), sdk.len());
        let has_errors = sdk.iter().any(|event| event.name.as_deref() == Some(ERROR));
        let from_sdk = match view.from.as_str() {
            "sdk" => true,
            "app" => false,
            // An app may only have the events of its SDK.
            _ => own.is_empty(),
        };
        let events = if from_sdk { sdk } else { own };
        EventsPage {
            has_events: has_events(&apps, &selection.app),
            app_with_keys: app_with_keys(&apps, &selection.app),
            apps,
            app: selection.app,
            is_test: selection.is_test,
            days: selection.days,
            segment: selection.segment,
            from_sdk,
            own_count,
            sdk_count,
            has_errors,
            hidden_count: events.len().saturating_sub(ROW_LIMIT),
            rows: rows(events, previous),
            other_mode_has_events,
        }
    }))
}

pub fn is_from_sdk(event: &EventCounts) -> bool {
    event.name.as_deref().is_some_and(|name| name.starts_with(SDK_PREFIX))
}

fn rows(events: Vec<EventCounts>, previous: Vec<EventCounts>) -> Vec<RowView> {
    let previous: HashMap<_, _> = previous.into_iter().map(|event| (event.name, event.count)).collect();
    // Without anything to compare with, "new" would be wrong for events that are only older than the data.
    let without_change = if previous.is_empty() { "–" } else { "new" };
    let most = events.first().map_or(1, |event| event.count);
    events
        .into_iter()
        .take(ROW_LIMIT)
        .map(|event| {
            let before = previous.get(&event.name).copied().unwrap_or_default();
            RowView {
                count: grouped(event.count),
                share: format!("{:.1}", event.count as f64 / most as f64 * 100.0),
                change: change(event.count, before).unwrap_or_else(|| without_change.into()),
                users: grouped(event.users),
                name_in_link: event.name.clone().unwrap_or_default(),
                name: event.name.unwrap_or_else(|| NO_NAME.into()),
            }
        })
        .collect()
}
