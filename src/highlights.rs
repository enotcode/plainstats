//! What most users of the overview have in common: their versions, systems, devices and events.

use std::cmp::Reverse;

use askama::Template;
use axum::{
    extract::{Query, State},
    response::Response,
};

use crate::{
    App,
    db::{EventCounts, Segment},
    events::is_from_sdk,
    overview::grouped,
    selection::{Parameters, Selection},
    web::{MAX_VALUE_LENGTH, NO_NAME, respond, shorten},
};

/// How many values each block lists.
const ROW_LIMIT: usize = 5;

struct RowView {
    label: String,
    /// The name of the event to link to, which is empty for events without a name.
    event: Option<String>,
    users: String,
    /// In percent of all users.
    share: String,
}

struct Block {
    title: &'static str,
    column: &'static str,
    rows: Vec<RowView>,
}

#[derive(Template)]
#[template(path = "highlights.html")]
struct HighlightsPart {
    app: String,
    is_test: bool,
    days: i64,
    segment: Segment,
    /// Without those that have nothing to list.
    blocks: Vec<Block>,
}

/// Counts every event three times, so it can take seconds. The overview does not wait for it.
pub async fn show(State(app): State<App>, Query(parameters): Query<Parameters>) -> Response {
    let selection = Selection::new(parameters);
    let selected = selection.clone();
    let result = app
        .read_slowly(move |database| {
            let range = selected.range(&database.apps()?);
            Ok((
                database.counts(&range)?.0.users,
                database.top_values(&range, ROW_LIMIT)?,
                database.events(&range)?,
            ))
        })
        .await;

    respond(result.map(|(all, top, events)| {
        let row = |label: String, event: Option<String>, users: i64| RowView {
            label: shorten(label, MAX_VALUE_LENGTH),
            event,
            users: grouped(users),
            share: format!("{:.1}", users as f64 / all.max(1) as f64 * 100.0),
        };
        let values = |title, column, values: Vec<(String, i64)>| Block {
            title,
            column,
            rows: values
                .into_iter()
                .map(|(value, users)| row(value, None, users))
                .collect(),
        };
        let mut blocks = vec![
            values("App versions", "Version", top.versions),
            values("Platforms", "System", top.systems),
            values("Devices", "Model", top.models),
            Block {
                title: "Popular events",
                column: "Event",
                rows: popular(events)
                    .into_iter()
                    .map(|event| {
                        let label = event.name.clone().unwrap_or_else(|| NO_NAME.into());
                        row(label, Some(event.name.unwrap_or_default()), event.users)
                    })
                    .collect(),
            },
        ];
        blocks.retain(|block| !block.rows.is_empty());
        HighlightsPart {
            app: selection.app,
            is_test: selection.is_test,
            days: selection.days,
            segment: selection.segment,
            blocks,
        }
    }))
}

/// Those that most users sent. Nearly every user sends those of the SDK, so they are only listed if there are no others.
fn popular(events: Vec<EventCounts>) -> Vec<EventCounts> {
    let (sdk, own): (Vec<_>, Vec<_>) = events.into_iter().partition(is_from_sdk);
    let mut events = if own.is_empty() { sdk } else { own };
    events.sort_by_key(|event| Reverse((event.users, event.count)));
    events.truncate(ROW_LIMIT);
    events
}
