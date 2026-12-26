//! How many new users come back to an app. All days are in UTC.

use askama::Template;
use axum::{
    extract::{Query, State},
    response::Response,
};

use crate::{
    App,
    db::{Cohort, DAY, Range, RegisteredApp, Segment, Snapshot},
    overview::grouped,
    selection::{PERIODS, Parameters, Selection},
    web::{app_name, app_with_keys, has_events, respond},
};

/// How many days after the install someone has to use the app again.
pub const DAYS_LATER: [i64; 3] = [1, 7, 30];
const LABELS: [&str; 3] = ["Next day", "After 7 days", "After 30 days"];
const LONGEST: i64 = DAYS_LATER[2];

type Cohorts = [(i64, Cohort<3>)];

/// Those who installed an app in the period, or early enough before it to come back in it.
pub fn cohorts(database: &Snapshot, selected: &Selection, range: &Range) -> rusqlite::Result<Vec<(i64, Cohort<3>)>> {
    // Only whole weeks are listed.
    let installs = Range {
        from: monday(selected.first_day() - LONGEST) * DAY,
        ..range.clone()
    };
    database.retention(&installs, DAYS_LATER)
}

/// Which part of some new users came back.
pub struct Share {
    /// Of those whose day to come back is over.
    pub users: i64,
    pub returned: i64,
}

impl Share {
    /// `None` if there is nobody to count.
    pub fn percent(&self) -> Option<String> {
        (self.users > 0).then(|| format!("{:.1}%", self.returned as f64 / self.users as f64 * 100.0))
    }

    /// Such as "12 of 40": a share of only a few users says little.
    fn counts(&self) -> String {
        format!("{} of {}", grouped(self.returned), grouped(self.users))
    }
}

pub struct Total {
    pub label: &'static str,
    pub share: Share,
    /// When these users installed the app, as days since 1970.
    pub first_day: i64,
    pub last_day: i64,
}

pub struct Week {
    /// Its Monday, as days since 1970.
    pub first_day: i64,
    pub users: i64,
    pub shares: [Share; 3],
}

#[derive(Template)]
#[template(path = "retention.html")]
struct RetentionPage {
    apps: Vec<RegisteredApp>,
    app: String,
    is_test: bool,
    days: i64,
    segment: Segment,
    totals: [Total; 3],
    /// The newest first, without those that have no new users.
    weeks: Vec<Week>,
    /// There are events in this period, but maybe no new installs.
    has_events_in_period: bool,
    /// One of the selected apps has events, but maybe not in this period.
    has_events: bool,
    app_with_keys: String,
    /// There are events in this period, but only in the other mode.
    other_mode_has_events: bool,
}

impl RetentionPage {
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
    let (first_day, today) = (selection.first_day(), selection.today());

    let selected = selection.clone();
    let result = app
        .read(move |database| {
            let apps = database.apps()?;
            let range = selected.range(&apps);
            let cohorts = cohorts(database, &selected, &range)?;
            let has_events = !cohorts.is_empty() || database.has_events(&range)?;
            let other_mode_has_events = !has_events && database.has_events(&selected.other_mode(&range))?;
            Ok((apps, cohorts, has_events, other_mode_has_events))
        })
        .await;

    respond(result.map(
        |(apps, cohorts, has_events_in_period, other_mode_has_events)| RetentionPage {
            has_events: has_events(&apps, &selection.app),
            app_with_keys: app_with_keys(&apps, &selection.app),
            apps,
            app: selection.app,
            is_test: selection.is_test,
            days: selection.days,
            segment: selection.segment,
            totals: totals(&cohorts, first_day, today),
            weeks: weeks(&cohorts, today),
            has_events_in_period,
            other_mode_has_events,
        },
    ))
}

/// The Monday of the week that a day is in, both as days since 1970, which began on a Thursday.
fn monday(day: i64) -> i64 {
    day - (day + 3).rem_euclid(7)
}

/// Of those who installed the app from the first to the last day. Those whose day to come back is not over yet are
/// left out: they would make the share too small.
fn share(cohorts: &Cohorts, index: usize, first_day: i64, last_day: i64, today: i64) -> Share {
    let last_day = last_day.min(today - 1 - DAYS_LATER[index]);
    let mut share = Share { users: 0, returned: 0 };
    for (day, cohort) in cohorts {
        if (first_day..=last_day).contains(day) {
            share.users += cohort.users;
            share.returned += cohort.returned[index];
        }
    }
    share
}

/// Of those whose day to come back was in the period. Otherwise, a period of 30 days could not have a share after 30 days.
pub fn totals(cohorts: &Cohorts, first_day: i64, today: i64) -> [Total; 3] {
    std::array::from_fn(|index| {
        let first_day = first_day - DAYS_LATER[index];
        let last_day = today - 1 - DAYS_LATER[index];
        Total {
            label: LABELS[index],
            share: share(cohorts, index, first_day, last_day, today),
            first_day,
            last_day,
        }
    })
}

pub fn weeks(cohorts: &Cohorts, today: i64) -> Vec<Week> {
    cohorts
        .chunk_by(|(day, _), (next, _)| monday(*day) == monday(*next))
        .rev()
        .map(|week| {
            let first_day = monday(week[0].0);
            let users = week.iter().map(|(_, cohort)| cohort.users).sum();
            Week {
                first_day,
                users,
                shares: std::array::from_fn(|index| share(week, index, first_day, first_day + 6, today)),
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn weeks_begin_on_monday() {
        // January 5, 1970 was a Monday.
        for (day, expected) in [(3, -3), (4, 4), (5, 4), (10, 4), (11, 11)] {
            assert_eq!(monday(day), expected, "{day}");
        }
    }

    #[test]
    fn only_days_that_are_over_count() {
        // Every day, 10 users install the app. All of them come back every time.
        let today = 1000;
        let cohorts: Vec<_> = (monday(today - 6 - 30)..=today)
            .map(|day| {
                let returned = DAYS_LATER.map(|later| if day + later <= today { 10 } else { 0 });
                (day, Cohort { users: 10, returned })
            })
            .collect();
        for total in totals(&cohorts, today - 6, today) {
            // The last 7 days without today.
            assert_eq!(total.share.counts(), "60 of 60", "{}", total.label);
        }
        for week in weeks(&cohorts, today) {
            for share in week.shares {
                assert_eq!(share.returned, share.users, "{}", week.first_day);
            }
        }
        // A Wednesday: only those from Monday had a whole next day.
        assert_eq!(monday(today), today - 2);
        let newest = &weeks(&cohorts, today)[0];
        assert_eq!(newest.users, 30);
        assert_eq!(newest.shares.each_ref().map(|share| share.users), [10, 0, 0]);
        assert_eq!(newest.shares[1].percent(), None);
    }
}
