//! One event: how often it was sent per day, and the values of its parameters.

use askama::Template;
use axum::{
    extract::{Query, State},
    response::Response,
};
use serde::Deserialize;

use crate::{
    App,
    db::{Breakdown, NumberSummary, RegisteredApp, Segment, ValueCounts},
    event::is_valid_name,
    events::SDK_PREFIX,
    overview::{DayView, Total, grouped, rows, total},
    selection::{PERIODS, Parameters, Selection},
    web::{self, MAX_VALUE_LENGTH, NO_NAME, app_name, app_with_keys, has_events, respond, shorten},
};

/// How many values are listed. The others are summed up.
const VALUE_LIMIT: usize = 20;
/// The same if they are ordered by value: a gap in the middle would be misleading.
const ORDERED_VALUE_LIMIT: usize = 50;
/// How many parameters can be chosen. More are only possible if an app puts changing values into the names.
const PARAMETER_LIMIT: usize = 200;

#[derive(Deserialize, Default)]
#[serde(default)]
pub struct View {
    /// Empty for events without a name.
    name: String,
    /// The parameter to break the event down by.
    by: String,
    /// "value" to list numbers in their order, otherwise the most frequent values are first.
    order: String,
}

impl View {
    /// What is not valid cannot have been sent.
    fn is_valid(&self) -> bool {
        (self.name.is_empty() || is_valid_name(&self.name)) && (self.by.is_empty() || is_valid_name(&self.by))
    }

    fn by_value(&self) -> bool {
        self.order == "value"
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
    by_value: bool,
    apps: Vec<RegisteredApp>,
    app: String,
    is_test: bool,
    days: i64,
    segment: Segment,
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
        let order = if self.by_value { "value" } else { "" };
        format!("&name={}&by={}&order={order}", self.name, self.by)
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
            let (total, daily) = database.event_counts(&range, name)?;
            Ok((
                apps,
                total,
                database.event_counts(&selected.previous(&range), name)?.0,
                daily,
                total[0] == 0 && database.event_counts(&selected.other_mode(&range), name)?.0[0] > 0,
            ))
        })
        .await;

    respond(result.map(
        |(apps, [count, users], previous, daily, other_mode_has_events)| EventPage {
            title: view.stored_name().unwrap_or(NO_NAME).to_owned(),
            is_from_sdk: view.name.starts_with(SDK_PREFIX),
            by_value: view.by_value(),
            name: view.name,
            by: view.by,
            has_events: has_events(&apps, &selection.app),
            app_with_keys: app_with_keys(&apps, &selection.app),
            apps,
            is_test: selection.is_test,
            days: selection.days,
            segment: selection.segment.clone(),
            totals: [
                total("Count", count, previous[0], selection.days),
                total("Users", users, previous[1], selection.days),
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
    users: String,
}

#[derive(Template)]
#[template(path = "breakdown.html")]
struct BreakdownPart {
    name: String,
    app: String,
    is_test: bool,
    days: i64,
    segment: Segment,
    /// Empty if there are no parameters.
    by: String,
    parameters: Vec<String>,
    /// The order that was chosen. It only applies to numbers.
    by_value: bool,
    has_numbers: bool,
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
    let by_value = view.by_value();
    let result = app
        .read_slowly(move |database| {
            let name = name.as_deref();
            let range = selected.range(&database.apps()?);
            let parameters = database.parameters(&range, name, PARAMETER_LIMIT)?;
            let by = if view.by.is_empty() {
                // Those of the app say more about an event than those of the SDK.
                let own = parameters.iter().find(|key| !key.starts_with(SDK_PREFIX));
                own.or(parameters.first()).cloned().unwrap_or_default()
            } else {
                view.by
            };
            let breakdown = database.breakdown(&range, name, &by, ORDERED_VALUE_LIMIT)?;
            Ok((view.name, parameters, by, breakdown))
        })
        .await;

    respond(result.map(|(name, parameters, by, mut breakdown)| {
        let has_numbers = has_numbers(&breakdown);
        if by_value && has_numbers {
            // Events without the parameter are last.
            let order = |value: &ValueCounts| number(value).unwrap_or(f64::INFINITY);
            breakdown.values.sort_by(|a, b| order(a).total_cmp(&order(b)));
        } else {
            for value in breakdown.values.drain(VALUE_LIMIT.min(breakdown.values.len())..) {
                breakdown.other_values += 1;
                breakdown.other_count += value.count;
            }
        }
        BreakdownPart {
            name,
            app: selection.app,
            is_test: selection.is_test,
            days: selection.days,
            segment: selection.segment,
            by,
            parameters,
            by_value,
            has_numbers,
            number: breakdown.number.as_ref().map(summary),
            rows: values(breakdown),
        }
    }))
}

fn number(value: &ValueCounts) -> Option<f64> {
    let number: f64 = value.value.as_ref()?.parse().ok()?;
    number.is_finite().then_some(number)
}

/// Whether there are several values, and all of them are numbers.
fn has_numbers(breakdown: &Breakdown) -> bool {
    let is_set = |value: &&ValueCounts| value.value.as_ref().is_some_and(|text| !text.is_empty());
    let mut values = breakdown.values.iter().filter(is_set);
    values.clone().count() > 1 && values.all(|value| number(value).is_some())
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
                Some(text) => shorten(text, MAX_VALUE_LENGTH),
                None => "(not set)".into(),
            },
            count: grouped(value.count),
            share: share(value.count),
            users: grouped(value.users),
        })
        .collect();
    if breakdown.other_values > 0 {
        rows.push(ValueView {
            label: format!("{} other values", grouped(breakdown.other_values)),
            is_value: false,
            count: grouped(breakdown.other_count),
            share: share(breakdown.other_count),
            // Not the sum: a user can have sent several of them.
            users: "–".into(),
        });
    }
    rows
}

fn summary(number: &NumberSummary) -> [(&'static str, String); 3] {
    // At most two digits after the point, and none if they are zeros.
    let format = |number: f64| ((number * 100.0).round() / 100.0).to_string();
    [
        ("Average", format(number.average)),
        ("Lowest", format(number.least)),
        ("Highest", format(number.greatest)),
    ]
}

fn not_found() -> Response {
    web::not_found("There is no such event", "/events", "Show all events")
}
