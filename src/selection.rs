//! Which events a page counts. All days are in UTC.

use form_urlencoded::Serializer;
use serde::Deserialize;

use crate::{
    db::{DAY, Range, RegisteredApp, Segment},
    web::now,
};

pub const PERIODS: [i64; 4] = [7, 30, 90, 365];
pub const DEFAULT_PERIOD: i64 = 30;

/// As in the address of the page.
#[derive(Deserialize, Default)]
#[serde(default)]
pub struct Parameters {
    app: String,
    mode: String,
    days: String,
    version: String,
    platform: String,
    model: String,
}

#[derive(Clone)]
pub struct Selection {
    /// Empty for all apps.
    pub app: String,
    /// Test events would distort the numbers, so the modes are never mixed.
    pub is_test: bool,
    /// Including today.
    pub days: i64,
    pub segment: Segment,
    now: i64,
}

impl Segment {
    pub fn is_everyone(&self) -> bool {
        self.pairs().next().is_none()
    }

    /// The rest of a link that keeps it.
    pub fn query(&self) -> String {
        let query = Serializer::new(String::new()).extend_pairs(self.pairs()).finish();
        if query.is_empty() { query } else { format!("&{query}") }
    }

    /// Such as "version 1.2 · iOS".
    pub fn label(&self) -> String {
        let values: Vec<_> = self
            .pairs()
            .map(|(key, value)| match key {
                // A number alone could be anything.
                "version" => format!("version {value}"),
                _ => value.to_owned(),
            })
            .collect();
        if values.is_empty() {
            "all users".into()
        } else {
            values.join(" · ")
        }
    }

    pub(crate) fn pairs(&self) -> impl Iterator<Item = (&'static str, &str)> {
        [
            ("version", &self.version),
            ("platform", &self.platform),
            ("model", &self.model),
        ]
        .into_iter()
        .filter_map(|(key, value)| Some((key, value.as_deref()?)))
    }
}

impl Selection {
    pub fn new(parameters: Parameters) -> Self {
        let days = parameters.days.parse().ok().filter(|days| PERIODS.contains(days));
        let segment = Segment {
            version: chosen(parameters.version),
            platform: chosen(parameters.platform),
            model: chosen(parameters.model),
        };
        let is_test = parameters.mode == "test";
        Self::until_now(parameters.app, is_test, days.unwrap_or(DEFAULT_PERIOD), segment)
    }

    pub fn until_now(app: String, is_test: bool, days: i64, segment: Segment) -> Self {
        Self {
            app,
            is_test,
            days,
            segment,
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
                apps.iter()
                    .filter(|app| app.id == self.app)
                    .map(|app| app.id.clone())
                    .collect()
            },
            is_test: self.is_test,
            from: self.first_day() * DAY,
            to: (self.today() + 1) * DAY,
            segment: self.segment.clone(),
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

fn chosen(value: String) -> Option<String> {
    Some(value).filter(|value| !value.is_empty())
}

/// Such as "+12%" or "0%", or `None` if there was nothing before.
pub fn change(current: i64, previous: i64) -> Option<String> {
    let percent = ((current - previous) as f64 / previous as f64 * 100.0).round() as i64;
    (previous > 0).then(|| match percent {
        0 => "0%".into(),
        _ => format!("{percent:+}%"),
    })
}
