//! One event: how often it was sent per day, and the values of its parameters.

use askama::Template;
use axum::{
    extract::{Query, State},
    http::StatusCode,
    response::{IntoResponse, Response},
};
use serde::Deserialize;

use crate::{
    App,
    db::{Breakdown, NumberSummary, RegisteredApp},
    event::is_valid_name,
    events::SDK_PREFIX,
    overview::{DayView, Total, grouped, rows, total},
    selection::{PERIODS, Parameters, Selection},
    web::{NO_NAME, app_name, app_with_keys, has_events, respond},
};

/// How many values are listed. The others are summed up.
const VALUE_LIMIT: usize = 20;

#[derive(Deserialize, Default)]
#[serde(default)]
pub struct View {
    /// Empty for events without a name.
    name: String,
    /// The parameter to break the event down by.
    by: String,
}

impl View {
    /// What is not valid cannot have been sent.
    fn is_valid(&self) -> bool {
        (self.name.is_empty() || is_valid_name(&self.name)) && (self.by.is_empty() || is_valid_name(&self.by))
    }

    fn stored_name(&self) -> Option<&str> {
        Some(self.name.as_str()).filter(|name| !name.is_empty())
    }
}

#[derive(Template)]
#[template(path = "event.html")]
struct EventPage {
    /// Empty for events without a name.
    name: String,
    title: String,
    is_from_sdk: bool,
    by: String,
    apps: Vec<RegisteredApp>,
    app: String,
    is_test: bool,
    days: i64,
    totals: [Total; 2],
    /// The newest first. Empty if there are no events.
    rows: Vec<DayView<2>>,
    has_events: bool,
    app_with_keys: String,
    /// There are events with this name in this period, but only in the other mode.
    other_mode_has_events: bool,
}

impl EventPage {
    fn app_name(&self) -> &str {
        app_name(&self.apps, &self.app)
    }

    /// The rest of a link that changes the app.
    fn other_filters(&self) -> String {
        let mode = if self.is_test { "test" } else { "production" };
        format!("&mode={mode}&days={}{}", self.days, self.view())
    }

    /// The rest of a link that changes another filter.
    fn view(&self) -> String {
        format!("&name={}&by={}", self.name, self.by)
    }
}

pub async fn page(State(app): State<App>, Query(parameters): Query<Parameters>, Query(view): Query<View>) -> Response {
    if !view.is_valid() {
        return not_found();
    }
    let selection = Selection::new(parameters);
    let selected = selection.clone();
    let name = view.stored_name().map(str::to_owned);
    let result = app
        .read(move |database| {
            let name = name.as_deref();
            let apps = database.apps()?;
            let range = selected.range(&apps);
            let total = database.event_total(&range, name)?;
            Ok((
                apps,
                total,
                database.event_total(&selected.previous(&range), name)?,
                database.event_daily(&range, name)?,
                total[0] == 0 && database.event_total(&selected.other_mode(&range), name)?[0] > 0,
            ))
        })
        .await;

    respond(result.map(
        |(apps, [count, players], previous, daily, other_mode_has_events)| EventPage {
            title: view.stored_name().unwrap_or(NO_NAME).to_owned(),
            is_from_sdk: view.name.starts_with(SDK_PREFIX),
            name: view.name,
            by: view.by,
            has_events: has_events(&apps, &selection.app),
            app_with_keys: app_with_keys(&apps, &selection.app),
            apps,
            is_test: selection.is_test,
            days: selection.days,
            totals: [
                total("Count", count, previous[0], selection.days),
                total("Players", players, previous[1], selection.days),
            ],
            rows: if daily.is_empty() {
                Vec::new()
            } else {
                rows(selection.first_day(), selection.today(), daily.into_iter())
            },
            app: selection.app,
            other_mode_has_events,
        },
    ))
}

struct ValueView {
    label: String,
    /// False for the rows that stand for something else.
    is_value: bool,
    count: String,
    /// In percent of all events.
    share: String,
    players: String,
}

#[derive(Template)]
#[template(path = "breakdown.html")]
struct BreakdownPart {
    name: String,
    app: String,
    is_test: bool,
    days: i64,
    /// Empty if there are no parameters.
    by: String,
    parameters: Vec<String>,
    number: Option<[(&'static str, String); 3]>,
    rows: Vec<ValueView>,
}

impl BreakdownPart {
    fn is_from_sdk(&self, parameter: &str) -> bool {
        parameter.starts_with(SDK_PREFIX)
    }
}

/// Reads the parameters of every event, so it can take seconds. The page does not wait for it.
pub async fn breakdown(
    State(app): State<App>,
    Query(parameters): Query<Parameters>,
    Query(view): Query<View>,
) -> Response {
    if !view.is_valid() {
        return not_found();
    }
    let selection = Selection::new(parameters);
    let selected = selection.clone();
    let name = view.stored_name().map(str::to_owned);
    let result = app
        .read(move |database| {
            let name = name.as_deref();
            let range = selected.range(&database.apps()?);
            let parameters = database.parameters(&range, name)?;
            let by = if view.by.is_empty() {
                // Those of the app say more about an event than those of the SDK.
                let own = parameters.iter().find(|key| !key.starts_with(SDK_PREFIX));
                own.or(parameters.first()).cloned().unwrap_or_default()
            } else {
                view.by
            };
            let breakdown = database.breakdown(&range, name, &by, VALUE_LIMIT)?;
            Ok((view.name, parameters, by, breakdown))
        })
        .await;

    respond(result.map(|(name, parameters, by, breakdown)| BreakdownPart {
        name,
        app: selection.app,
        is_test: selection.is_test,
        days: selection.days,
        by,
        parameters,
        number: breakdown.number.as_ref().map(summary),
        rows: values(breakdown),
    }))
}

fn values(breakdown: Breakdown) -> Vec<ValueView> {
    let listed: i64 = breakdown.values.iter().map(|value| value.count).sum();
    let all = (listed + breakdown.other_count) as f64;
    let share = |count: i64| format!("{:.1}", count as f64 / all * 100.0);
    let mut rows: Vec<_> = breakdown
        .values
        .into_iter()
        .map(|value| ValueView {
            is_value: value.value.as_ref().is_some_and(|text| !text.is_empty()),
            label: match value.value {
                Some(text) if text.is_empty() => "(empty)".into(),
                Some(text) => text,
                None => "(not set)".into(),
            },
            count: grouped(value.count),
            share: share(value.count),
            players: grouped(value.players),
        })
        .collect();
    if breakdown.other_values > 0 {
        rows.push(ValueView {
            label: format!("{} other values", grouped(breakdown.other_values)),
            is_value: false,
            count: grouped(breakdown.other_count),
            share: share(breakdown.other_count),
            // Not the sum: a player can have sent several of them.
            players: "–".into(),
        });
    }
    rows
}

fn summary(number: &NumberSummary) -> [(&'static str, String); 3] {
    // At most two digits after the point, and none if they are zeros.
    let format = |number: f64| ((number * 100.0).round() / 100.0).to_string();
    [
        ("Average value", format(number.average)),
        ("Lowest", format(number.least)),
        ("Highest", format(number.greatest)),
    ]
}

fn not_found() -> Response {
    (StatusCode::NOT_FOUND, "There is no such event").into_response()
}
