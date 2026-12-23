//! Players, sessions and new installs per day. All days are in UTC.

use std::collections::HashMap;

use askama::Template;
use axum::{
    extract::{Query, State},
    response::Response,
};
use serde::Deserialize;
use time::{OffsetDateTime, macros::format_description};

use crate::{
    App,
    db::{Counts, DAY, Range, RegisteredApp},
    web::{app_name, app_with_keys, has_events, respond},
};

const PERIODS: [i64; 4] = [7, 30, 90, 365];
const DEFAULT_PERIOD: i64 = 30;

#[derive(Deserialize, Default)]
#[serde(default)]
pub struct Parameters {
    app: String,
    mode: String,
    days: String,
}

struct Total {
    label: &'static str,
    value: String,
    change: String,
}

struct DayView {
    /// For the chart, such as 2026-12-23.
    date: String,
    label: String,
    counts: [String; 3],
}

#[derive(Template)]
#[template(path = "overview.html")]
struct OverviewPage {
    apps: Vec<RegisteredApp>,
    app: String,
    is_test: bool,
    days: i64,
    totals: [Total; 3],
    /// The newest first. Empty if there are no events.
    rows: Vec<DayView>,
    /// One of the selected apps has events, but maybe not in this period.
    has_events: bool,
    app_with_keys: String,
    /// There are events in this period, but only in the other mode.
    other_mode_has_events: bool,
}

impl OverviewPage {
    fn app_name(&self) -> &str {
        app_name(&self.apps, &self.app)
    }

    /// The rest of a link that changes the app.
    fn other_filters(&self) -> String {
        let mode = if self.is_test { "test" } else { "production" };
        format!("&mode={mode}&days={}", self.days)
    }
}

pub async fn page(State(app): State<App>, Query(parameters): Query<Parameters>) -> Response {
    let days = parameters
        .days
        .parse()
        .ok()
        .filter(|days| PERIODS.contains(days))
        .unwrap_or(DEFAULT_PERIOD);
    // Test events would distort the numbers, so the modes are never mixed.
    let is_test = parameters.mode == "test";
    let now = (OffsetDateTime::now_utc().unix_timestamp_nanos() / 1_000_000) as i64;
    let today = now / DAY;
    let first_day = today - days + 1;

    let selected = parameters.app.clone();
    let result = app
        .query(move |database| {
            let apps = database.apps()?;
            let range = Range {
                app_ids: if selected.is_empty() {
                    apps.iter().map(|app| app.id.clone()).collect()
                } else {
                    vec![selected]
                },
                is_test,
                from: first_day * DAY,
                to: (today + 1) * DAY,
            };
            // Today is not over yet, so the previous period ends at the same time of day.
            let previous = Range {
                from: range.from - days * DAY,
                to: now - days * DAY,
                ..range.clone()
            };
            let other_mode = Range {
                is_test: !is_test,
                ..range.clone()
            };
            let totals = database.totals(&range)?;
            Ok((
                apps,
                totals,
                database.totals(&previous)?,
                database.daily(&range)?,
                totals.players == 0 && database.totals(&other_mode)?.players > 0,
            ))
        })
        .await;

    respond(
        result.map(|(apps, totals, previous, daily, other_mode_has_events)| OverviewPage {
            has_events: has_events(&apps, &parameters.app),
            app_with_keys: app_with_keys(&apps, &parameters.app),
            apps,
            app: parameters.app,
            is_test,
            days,
            totals: [
                total("Players", totals.players, previous.players, days),
                total("Sessions", totals.sessions, previous.sessions, days),
                total("New installs", totals.installs, previous.installs, days),
            ],
            rows: if daily.is_empty() {
                Vec::new()
            } else {
                rows(first_day, today, daily)
            },
            other_mode_has_events,
        }),
    )
}

fn total(label: &'static str, current: i64, previous: i64, days: i64) -> Total {
    let change = if previous == 0 {
        format!("none in the previous {days} days")
    } else {
        let percent = ((current - previous) as f64 / previous as f64 * 100.0).round() as i64;
        format!("{percent:+}% vs previous {days} days")
    };
    Total {
        label,
        value: grouped(current),
        change,
    }
}

fn rows(first_day: i64, today: i64, daily: Vec<(i64, Counts)>) -> Vec<DayView> {
    let daily: HashMap<i64, Counts> = daily.into_iter().collect();
    (first_day..=today)
        .rev()
        .filter_map(|day| {
            let date = OffsetDateTime::from_unix_timestamp(day * DAY / 1000).ok()?;
            let counts = daily.get(&day).copied().unwrap_or_default();
            Some(DayView {
                date: date.format(format_description!("[year]-[month]-[day]")).ok()?,
                label: date
                    .format(format_description!("[month repr:short] [day padding:none], [year]"))
                    .ok()?,
                counts: [counts.players, counts.sessions, counts.installs].map(grouped),
            })
        })
        .collect()
}

/// 1234567 as "1,234,567".
pub fn grouped(number: i64) -> String {
    let digits = number.to_string();
    let mut text = String::new();
    for (index, digit) in digits.chars().enumerate() {
        if index > 0 && (digits.len() - index).is_multiple_of(3) {
            text.push(',');
        }
        text.push(digit);
    }
    text
}
