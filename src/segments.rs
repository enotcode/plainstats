//! The menu that limits a page to a part of the users: those with a version, platform or device.

use askama::Template;
use axum::{
    extract::{Query, RawQuery, State},
    response::Response,
};
use form_urlencoded::Serializer;

use crate::{
    App,
    overview::grouped,
    selection::{Parameters, Selection},
    web::{respond, shorten},
};

/// Of each kind, those with the most users. More would hide the kinds below.
const OPTION_LIMIT: usize = 20;
const MAX_LABEL_LENGTH: usize = 60;

struct OptionView {
    label: String,
    users: String,
    link: String,
    is_chosen: bool,
}

struct Group {
    title: &'static str,
    any: &'static str,
    link_to_any: String,
    is_any: bool,
    options: Vec<OptionView>,
}

#[derive(Template)]
#[template(path = "segments.html")]
struct SegmentsPart {
    /// Without those that have nothing to choose.
    groups: Vec<Group>,
}

/// Reads all events of the period, so it is only loaded when the menu is opened.
pub async fn show(State(app): State<App>, Query(parameters): Query<Parameters>, RawQuery(query): RawQuery) -> Response {
    let selection = Selection::new(parameters);
    let selected = selection.clone();
    let result = app
        .read_slowly(move |database| database.segments(&selected.range(&database.apps()?), OPTION_LIMIT))
        .await;

    let query = query.unwrap_or_default();
    respond(result.map(|[versions, platforms, models]| {
        let segment = selection.segment;
        let group = |title, any, key: &str, chosen: Option<String>, values: Vec<(String, i64)>| Group {
            title,
            any,
            link_to_any: link(&query, key, ""),
            is_any: chosen.is_none(),
            options: values
                .into_iter()
                .map(|(value, users)| OptionView {
                    link: link(&query, key, &value),
                    is_chosen: chosen.as_ref() == Some(&value),
                    label: shorten(value, MAX_LABEL_LENGTH),
                    users: grouped(users),
                })
                .collect(),
        };
        let mut groups = vec![
            group("Platform", "any platform", "platform", segment.platform, platforms),
            group("App version", "any version", "version", segment.version, versions),
            group("Device", "any device", "model", segment.model, models),
        ];
        // What was chosen may have no events in this period, but can still be removed.
        groups.retain(|group| !group.options.is_empty() || !group.is_any);
        SegmentsPart { groups }
    }))
}

/// To the same page with another value, or without one if it is empty. Everything else the page shows is kept.
fn link(query: &str, key: &str, value: &str) -> String {
    let mut link = Serializer::new(String::new());
    for (other, kept) in form_urlencoded::parse(query.as_bytes()) {
        if other != key {
            link.append_pair(&other, &kept);
        }
    }
    if !value.is_empty() {
        link.append_pair(key, value);
    }
    format!("?{}", link.finish())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links_keep_the_other_filters() {
        let query = "app=A&from=sdk&version=1.0";
        assert_eq!(link(query, "version", "2 & 3"), "?app=A&from=sdk&version=2+%26+3");
        assert_eq!(link(query, "model", "Pixel"), "?app=A&from=sdk&version=1.0&model=Pixel");
        assert_eq!(link(query, "version", ""), "?app=A&from=sdk");
    }
}
