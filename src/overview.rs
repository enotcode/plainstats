//! Users, sessions and new installs per day. All days are in UTC.

use std::collections::HashMap;

use askama::Template;
use axum::{
    extract::{Query, State},
    response::Response,
};
use time::{OffsetDateTime, macros::format_description};

use crate::{
    App,
    db::{Counts, DAY, Daily, RegisteredApp, Segment, Snapshot},
    selection::{PERIODS, Parameters, Selection, change},
    web::{app_name, app_with_keys, has_events, respond},
};

/// The days in which weekly and monthly active users are counted, whatever the period.
const WEEK: i64 = 7;
const MONTH: i64 = 30;

pub struct Total {
    pub label: &'static str,
    pub value: String,
    pub change: String,
}

pub struct DayView<const COLUMNS: usize> {
    /// For the chart, such as 2026-12-23.
    pub date: String,
    pub label: String,
    pub counts: [String; COLUMNS],
}

/// What the overview shows, for the page and for agents.
pub struct Numbers {
    pub apps: Vec<RegisteredApp>,
    pub totals: Counts,
    pub previous: Counts,
    /// Weekly and monthly active users, each now and before.
    pub active: [[i64; 2]; 2],
    /// Without the days that have no events.
    pub daily: Daily<Counts>,
    /// There are events in this period, but only in the other mode.
    pub other_mode_has_events: bool,
}

pub fn count(database: &Snapshot, selected: &Selection) -> rusqlite::Result<Numbers> {
    let apps = database.apps()?;
    let range = selected.range(&apps);
    let (totals, daily) = database.counts(&range)?;
    let previous = database.counts(&selected.previous(&range))?.0;
    let active = |days| -> rusqlite::Result<[i64; 2]> {
        if days == selected.days {
            return Ok([totals.users, previous.users]);
        }
        let selected = selected.with_days(days);
        let range = selected.range(&apps);
        Ok([database.users(&range)?, database.users(&selected.previous(&range))?])
    };
    let active = [active(WEEK)?, active(MONTH)?];
    let other_mode_has_events = totals.users == 0 && database.has_events(&selected.other_mode(&range))?;
    Ok(Numbers {
        apps,
        totals,
        previous,
        active,
        daily,
        other_mode_has_events,
    })
}

#[derive(Template)]
#[template(path = "overview.html")]
struct OverviewPage {
    apps: Vec<RegisteredApp>,
    app: String,
    is_test: bool,
    days: i64,
    segment: Segment,
    totals: [Total; 3],
    /// Weekly and monthly active users.
    active: [Total; 2],
    /// The newest first. Empty if there are no events.
    rows: Vec<DayView<3>>,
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

    /// The rest of a link that changes another filter.
    fn view(&self) -> &str {
        ""
    }
}

pub async fn page(State(app): State<App>, Query(parameters): Query<Parameters>) -> Response {
    let selection = Selection::new(parameters);
    let Selection { is_test, days, .. } = selection;
    let (first_day, today) = (selection.first_day(), selection.today());

    let selected = selection.clone();
    let result = app.read(move |database| count(database, &selected)).await;

    respond(result.map(
        |Numbers {
             apps,
             totals,
             previous,
             active,
             daily,
             other_mode_has_events,
         }| OverviewPage {
            has_events: has_events(&apps, &selection.app),
            app_with_keys: app_with_keys(&apps, &selection.app),
            apps,
            app: selection.app,
            is_test,
            days,
            segment: selection.segment,
            totals: [
                total("Users", totals.users, previous.users, days),
                total("Sessions", totals.sessions, previous.sessions, days),
                total("New installs", totals.installs, previous.installs, days),
            ],
            active: [
                total("Weekly active users", active[0][0], active[0][1], WEEK),
                total("Monthly active users", active[1][0], active[1][1], MONTH),
            ],
            rows: if daily.is_empty() {
                Vec::new()
            } else {
                {
                    let daily = daily.into_iter();
                    rows(
                        first_day,
                        today,
                        daily.map(|(day, counts)| (day, [counts.users, counts.sessions, counts.installs])),
                    )
                }
            },
            other_mode_has_events,
        },
    ))
}

pub fn total(label: &'static str, current: i64, previous: i64, days: i64) -> Total {
    Total {
        label,
        value: grouped(current),
        change: match change(current, previous) {
            Some(change) if change == "0%" => format!("no change from the previous {days} days"),
            Some(change) => format!("{change} vs previous {days} days"),
            None => format!("none in the previous {days} days"),
        },
    }
}

/// All days, the newest first, also those without events.
pub fn rows<const COLUMNS: usize>(
    first_day: i64,
    today: i64,
    daily: impl Iterator<Item = (i64, [i64; COLUMNS])>,
) -> Vec<DayView<COLUMNS>> {
    let daily: HashMap<_, _> = daily.collect();
    (first_day..=today)
        .rev()
        .map(|day| {
            let counts = daily.get(&day).copied().unwrap_or([0; COLUMNS]);
            DayView {
                date: iso_date(day),
                label: day_label(day),
                counts: counts.map(grouped),
            }
        })
        .collect()
}

/// Such as "2026-12-23", from days since 1970.
pub fn iso_date(day: i64) -> String {
    OffsetDateTime::from_unix_timestamp(day * DAY / 1000)
        .ok()
        .and_then(|date| date.format(format_description!("[year]-[month]-[day]")).ok())
        .unwrap_or_default()
}

/// Such as "Dec 23, 2026", from days since 1970.
pub fn day_label(day: i64) -> String {
    let format = format_description!("[month repr:short] [day padding:none], [year]");
    OffsetDateTime::from_unix_timestamp(day * DAY / 1000)
        .ok()
        .and_then(|date| date.format(format).ok())
        .unwrap_or_default()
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
