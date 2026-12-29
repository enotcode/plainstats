//! How many users reached each step of an ordered sequence of events.

use askama::Template;
use axum::{
    extract::{Query, RawQuery, State},
    response::Response,
};
use form_urlencoded::Serializer;

use crate::{
    App,
    db::{RegisteredApp, Segment},
    event::{MAX_NAME_BYTES, is_valid_name},
    overview::grouped,
    selection::{PERIODS, Parameters, Selection},
    web::{app_name, respond},
};

const MAX_STEPS: usize = 5;

struct Step {
    name: String,
    users: String,
    width: f64,
    overall: String,
    previous: String,
}

fn percent(users: i64, base: i64) -> String {
    if base == 0 {
        return "–".into();
    }
    let value = format!("{:.1}%", 100.0 * users as f64 / base as f64);
    match value.as_str() {
        "0.0%" if users > 0 => "<0.1%".into(),
        "100.0%" if users < base => ">99.9%".into(),
        _ => value,
    }
}

#[derive(Template)]
#[template(path = "funnels.html")]
struct FunnelsPage {
    apps: Vec<RegisteredApp>,
    app: String,
    is_test: bool,
    days: i64,
    segment: Segment,
    names: Vec<String>,
    inputs: Vec<String>,
    invalid: bool,
    steps: Vec<Step>,
    query: String,
}

impl FunnelsPage {
    fn app_name(&self) -> &str {
        app_name(&self.apps, &self.app)
    }

    fn other_filters(&self) -> String {
        let mode = if self.is_test { "test" } else { "production" };
        format!("&mode={mode}&days={}{}", self.days, self.view())
    }

    fn view(&self) -> &str {
        &self.query
    }
}

pub async fn page(State(app): State<App>, Query(parameters): Query<Parameters>, RawQuery(query): RawQuery) -> Response {
    let selection = Selection::new(parameters);
    let selected = selection.clone();
    let mut inputs: Vec<_> = form_urlencoded::parse(query.as_deref().unwrap_or_default().as_bytes())
        .filter(|(key, _)| key == "step")
        .map(|(_, value)| value.trim().to_owned())
        .filter(|value| !value.is_empty())
        .take(MAX_STEPS + 1)
        .collect();
    let invalid = inputs.len() > MAX_STEPS
        || inputs
            .iter()
            .any(|name| !is_valid_name(name) || name.len() > MAX_NAME_BYTES);
    inputs.truncate(MAX_STEPS);
    let requested = if invalid { Vec::new() } else { inputs.clone() };
    let result = app
        .read_slowly(move |database| {
            let apps = database.apps()?;
            let range = selected.range(&apps);
            Ok((
                apps,
                database.event_names(&range, 1000)?,
                database.funnel(&range, &requested)?,
            ))
        })
        .await;

    respond(result.map(|(apps, names, counts)| {
        let mut query = Serializer::new(String::new());
        for name in &inputs {
            query.append_pair("step", name);
        }
        let query = if inputs.is_empty() {
            String::new()
        } else {
            format!("&{}", query.finish())
        };
        let steps = counts
            .iter()
            .enumerate()
            .map(|(index, &users)| Step {
                name: inputs[index].clone(),
                users: grouped(users),
                width: 100.0 * users as f64 / counts[0].max(1) as f64,
                overall: percent(users, counts[0]),
                previous: if index == 0 {
                    "–".into()
                } else {
                    percent(users, counts[index - 1])
                },
            })
            .collect();
        inputs.resize(MAX_STEPS, String::new());
        FunnelsPage {
            apps,
            app: selection.app,
            is_test: selection.is_test,
            days: selection.days,
            segment: selection.segment,
            names,
            inputs,
            invalid,
            steps,
            query,
        }
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rounding_does_not_hide_conversions_or_drop_offs() {
        assert_eq!(percent(0, 0), "–");
        assert_eq!(percent(0, 5000), "0.0%");
        assert_eq!(percent(1, 5000), "<0.1%");
        assert_eq!(percent(4999, 5000), ">99.9%");
        assert_eq!(percent(5000, 5000), "100.0%");
    }
}
