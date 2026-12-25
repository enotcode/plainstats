//! Which events a page counts. All days are in UTC.

use serde::Deserialize;

use crate::{
    db::{DAY, Range, RegisteredApp},
    web::now,
};

pub const PERIODS: [i64; 4] = [7, 30, 90, 365];
const DEFAULT_PERIOD: i64 = 30;

/// As in the address of the page.
#[derive(Deserialize, Default)]
#[serde(default)]
pub struct Parameters {
    app: String,
    mode: String,
    days: String,
}

#[derive(Clone)]
pub struct Selection {
    /// Empty for all apps.
    pub app: String,
    /// Test events would distort the numbers, so the modes are never mixed.
    pub is_test: bool,
    /// Including today.
    pub days: i64,
    now: i64,
}

impl Selection {
    pub fn new(parameters: Parameters) -> Self {
        let days = parameters.days.parse().ok().filter(|days| PERIODS.contains(days));
        Self {
            app: parameters.app,
            is_test: parameters.mode == "test",
            days: days.unwrap_or(DEFAULT_PERIOD),
            now: now(),
        }
    }

    /// The same events, but in another number of days until today.
    pub fn with_days(&self, days: i64) -> Self {
        Self { days, ..self.clone() }
    }

    /// As days since 1970.
    pub fn today(&self) -> i64 {
        self.now / DAY
    }

    pub fn first_day(&self) -> i64 {
        self.today() - self.days + 1
    }

    pub fn range(&self, apps: &[RegisteredApp]) -> Range {
        Range {
            app_ids: if self.app.is_empty() {
                apps.iter().map(|app| app.id.clone()).collect()
            } else {
                vec![self.app.clone()]
            },
            is_test: self.is_test,
            from: self.first_day() * DAY,
            to: (self.today() + 1) * DAY,
        }
    }

    /// Today is not over yet, so the previous period ends at the same time of day.
    pub fn previous(&self, range: &Range) -> Range {
        Range {
            from: range.from - self.days * DAY,
            to: self.now - self.days * DAY,
            ..range.clone()
        }
    }

    pub fn other_mode(&self, range: &Range) -> Range {
        Range {
            is_test: !range.is_test,
            ..range.clone()
        }
    }
}

/// Such as "+12%" or "0%", or `None` if there was nothing before.
pub fn change(current: i64, previous: i64) -> Option<String> {
    let percent = ((current - previous) as f64 / previous as f64 * 100.0).round() as i64;
    (previous > 0).then(|| match percent {
        0 => "0%".into(),
        _ => format!("{percent:+}%"),
    })
}
