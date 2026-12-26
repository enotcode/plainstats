//! What agents can ask for. The numbers are those of the pages, from the same queries.

use std::collections::HashMap;

use serde::Deserialize;
use serde_json::{Map, Value, json};
use time::{OffsetDateTime, format_description::well_known::Rfc3339};

use crate::{
    App,
    db::{Range, Segment, Snapshot},
    event::is_valid_name,
    events::is_from_sdk,
    overview::{self, iso_date},
    retention::{self, DAYS_LATER, Share},
    selection::{DEFAULT_PERIOD, PERIODS, Selection, change},
    web::shorten,
};

/// In characters. Longer texts are cut: they come from outside, and fill the memory of the agent.
const MAX_LENGTH: usize = 200;
const EVENT_LIMIT: usize = 200;
/// Of events that were only sent in the previous period.
const MISSING_EVENT_LIMIT: usize = 50;
const PARAMETER_LIMIT: usize = 200;
const VALUE_LIMIT: usize = 50;

const FAILED: &str = "Something went wrong, see the server log";

/// All tools together. Which of them a tool has is in its schema.
#[derive(Deserialize, Default)]
#[serde(default)]
struct Arguments {
    app: String,
    days: Option<i64>,
    mode: String,
    version: String,
    platform: String,
    device: String,
    /// `None` if it was not given, empty for events without a name.
    event: Option<String>,
    parameter: String,
}

/// In an order that stays the same, so clients can remember it.
pub fn list() -> Value {
    let filters = || {
        json!({
            "app": {"type": "string", "description": "ID of an app from list_apps. All apps together without it."},
            "days": {
                "type": "integer", "enum": PERIODS, "default": DEFAULT_PERIOD,
                "description": "Length of the period in days. It ends now and includes today.",
            },
            "mode": {
                "type": "string", "enum": ["production", "test"], "default": "production",
                "description": "Test events are those of developers. They are never mixed with production.",
            },
            "version": {"type": "string", "description": "Only this app version, exactly as in list_filters."},
            "platform": {"type": "string", "description": "Only this platform, exactly as in list_filters."},
            "device": {"type": "string", "description": "Only this device model, exactly as in list_filters."},
        })
    };
    let tool = |name: &str, title: &str, description: &str, properties: Value, required: &[&str]| {
        json!({
            "name": name,
            "title": title,
            "description": description,
            "inputSchema": {
                "type": "object",
                "properties": properties,
                "required": required,
                "additionalProperties": false,
            },
            "annotations": {"readOnlyHint": true, "openWorldHint": false},
        })
    };
    let mut of_event = filters();
    of_event["event"] = json!({
        "type": "string",
        "description": "Name of the event, exactly as in list_events. Empty for events without a name.",
    });
    of_event["parameter"] = json!({
        "type": "string",
        "description": "Name of the parameter. Without it, the parameters of the event are listed.",
    });
    json!([
        tool(
            "list_apps",
            "Apps",
            "Lists all apps with their IDs, and when the server received their last event.",
            json!({}),
            &[],
        ),
        tool(
            "get_overview",
            "Overview",
            "Users, sessions and new installs in the period, compared with the previous period of the same length, \
             and per day. Also weekly and monthly active users: those of the last 7 and 30 days, whatever the period is. \
             The previous period ends at the same time of day, so the change is fair although today is not over. \
             A user who comes back on another day counts once in the total. Days without events are left out.",
            filters(),
            &[],
        ),
        tool(
            "list_events",
            "Events",
            "How often each event was sent in the period and by how many users, the most frequent first, with the change \
             of the count from the previous period. Events that were only sent in the previous period are listed as \
             missing. Events from the SDK, not the app itself, have from_sdk. To see on which platforms, versions or \
             devices an event changed, call it again with a filter.",
            filters(),
            &[],
        ),
        tool(
            "break_down_event",
            "Event by parameter",
            "Counts one event by the values of one of its parameters, the most frequent first. Without a parameter, it \
             lists the parameters that recent events have. The value null stands for events without the parameter. \
             Also summarizes the number that events can have besides their parameters. With many events, this can take \
             a minute.",
            of_event,
            &["event"],
        ),
        tool(
            "get_retention",
            "Retention",
            "How many new users used the app again exactly 1, 7 and 30 days after the day they installed it. The totals \
             are about the days to come back in the period. The weeks are those of the install, with new_users of the \
             whole week. Users are only counted once their day to come back is over: users says how many that are. \
             The filters are about the install: to compare versions, call it once for each version.",
            filters(),
            &[],
        ),
        tool(
            "list_filters",
            "Versions, platforms and devices",
            "Lists the app versions, platforms and device models that can be used as filters, with the number of their \
             users in the period, the most common first. Those with too_long_to_filter are cut and cannot be used.",
            filters(),
            &[],
        ),
    ])
}

/// `None` if there is no such tool. An error is for the agent, so it can try again.
pub async fn call(app: &App, name: &str, arguments: &Value) -> Option<Result<Value, String>> {
    let tools = list();
    let tool = tools.as_array()?.iter().find(|tool| tool["name"] == name)?;
    Some(match parse(arguments, &tool["inputSchema"]["properties"]) {
        Ok(arguments) => run(app, name, arguments).await,
        Err(error) => Err(error),
    })
}

fn parse(arguments: &Value, known: &Value) -> Result<Arguments, String> {
    let mut given = match arguments {
        Value::Null => Map::new(),
        Value::Object(given) => given.clone(),
        _ => return Err("The arguments have to be an object".into()),
    };
    // Some agents fill in everything they do not need.
    given.retain(|_, value| !value.is_null());
    // Otherwise, an agent would take the numbers for those of a filter that does not exist.
    if let Some(key) = given.keys().find(|key| known.get(key).is_none()) {
        let known: Vec<_> = known.as_object().into_iter().flat_map(Map::keys).cloned().collect();
        let key = shorten(key.clone(), MAX_LENGTH);
        return Err(format!("Unknown argument {key:?}. Known are: {}", known.join(", ")));
    }
    let arguments: Arguments =
        serde_json::from_value(Value::Object(given)).map_err(|error| format!("Invalid arguments: {error}"))?;
    if arguments.days.is_some_and(|days| !PERIODS.contains(&days)) {
        return Err(format!("days has to be one of {PERIODS:?}"));
    }
    if !["", "production", "test"].contains(&arguments.mode.as_str()) {
        return Err("mode has to be production or test".into());
    }
    // Also those that were cut. They fit no event, so the numbers would be zeros.
    let is_too_long = |value: &&String| value.chars().count() > MAX_LENGTH;
    let filters = [&arguments.version, &arguments.platform, &arguments.device];
    if filters.iter().any(is_too_long) {
        return Err(format!(
            "Filters can have up to {MAX_LENGTH} characters. Longer values cannot be used"
        ));
    }
    let is_invalid = |name: &str| !name.is_empty() && !is_valid_name(name);
    if arguments.event.as_deref().is_some_and(is_invalid) || is_invalid(&arguments.parameter) {
        return Err("Names of events and parameters only have letters, digits, '.', '_' and '-'".into());
    }
    Ok(arguments)
}

async fn run(app: &App, name: &str, arguments: Arguments) -> Result<Value, String> {
    match name {
        "list_apps" => apps(app).await,
        "get_overview" => {
            count(app, arguments, |database, selection, _, _| {
                overview(database, selection)
            })
            .await
        }
        "list_events" => {
            count(app, arguments, |database, selection, range, _| {
                events(database, selection, range)
            })
            .await
        }
        "break_down_event" => {
            if arguments.event.is_none() {
                return Err("event is missing".into());
            }
            count(app, arguments, |database, _, range, arguments| {
                breakdown(database, range, arguments)
            })
            .await
        }
        "get_retention" => {
            count(app, arguments, |database, selection, range, _| {
                retention(database, selection, range)
            })
            .await
        }
        "list_filters" => count(app, arguments, |database, _, range, _| filters(database, range)).await,
        _ => Err("This tool does not exist".into()),
    }
}

fn failed(error: String) -> String {
    eprintln!("Answering an agent failed: {error}");
    FAILED.into()
}

async fn apps(app: &App) -> Result<Value, String> {
    let apps = app.read(|database| database.apps()).await.map_err(failed)?;
    let apps: Vec<_> = apps
        .into_iter()
        .map(|app| {
            let last_event = app.last_event.and_then(|time| {
                let time = OffsetDateTime::from_unix_timestamp(time / 1000).ok()?;
                time.format(&Rfc3339).ok()
            });
            json!({"id": app.id, "name": app.name, "namespace": app.namespace, "last_event": last_event})
        })
        .collect();
    Ok(json!({"apps": apps}))
}

/// Runs the queries of a tool. Agents ask a lot at once, so they always leave room for the pages.
async fn count(
    app: &App,
    mut arguments: Arguments,
    run: impl FnOnce(&Snapshot, &Selection, &Range, &Arguments) -> rusqlite::Result<Value> + Send + 'static,
) -> Result<Value, String> {
    let chosen = |value: &mut String| Some(std::mem::take(value)).filter(|value| !value.is_empty());
    let segment = Segment {
        version: chosen(&mut arguments.version),
        platform: chosen(&mut arguments.platform),
        model: chosen(&mut arguments.device),
    };
    let days = arguments.days.unwrap_or(DEFAULT_PERIOD);
    let id = std::mem::take(&mut arguments.app);
    let selection = Selection::until_now(id, arguments.mode == "test", days, segment);
    let period = json!({
        "days": days,
        "from": iso_date(selection.first_day()),
        "to": iso_date(selection.today()),
    });
    let result = app
        .read_slowly(move |database| {
            let apps = database.apps()?;
            // Zeros would look as if nobody used the app.
            if !selection.app.is_empty() && !apps.iter().any(|app| app.id == selection.app) {
                return Ok(None);
            }
            run(database, &selection, &selection.range(&apps), &arguments).map(Some)
        })
        .await
        .map_err(failed)?;
    let mut result = result.ok_or("There is no app with this ID. Get the IDs from list_apps")?;
    result["period"] = period;
    Ok(result)
}

/// The change is as on the pages, or null if there was nothing before.
fn compared(current: i64, previous: i64) -> Value {
    json!({"current": current, "previous": previous, "change": change(current, previous)})
}

fn overview(database: &Snapshot, selection: &Selection) -> rusqlite::Result<Value> {
    let numbers = overview::count(database, selection)?;
    let (totals, previous, active) = (numbers.totals, numbers.previous, numbers.active);
    // Each name only once: a year has many days.
    let days: Vec<_> = numbers
        .daily
        .into_iter()
        .map(|(day, counts)| json!([iso_date(day), counts.users, counts.sessions, counts.installs]))
        .collect();
    let mut result = json!({
        "users": compared(totals.users, previous.users),
        "sessions": compared(totals.sessions, previous.sessions),
        "new_installs": compared(totals.installs, previous.installs),
        "weekly_active_users": compared(active[0][0], active[0][1]),
        "monthly_active_users": compared(active[1][0], active[1][1]),
        "per_day": {"columns": ["date", "users", "sessions", "new_installs"], "rows": days},
    });
    if numbers.other_mode_has_events {
        let other = if selection.is_test { "production" } else { "test" };
        result["note"] = json!(format!(
            "There are no events in this mode, but some in the mode {other}"
        ));
    }
    Ok(result)
}

fn events(database: &Snapshot, selection: &Selection, range: &Range) -> rusqlite::Result<Value> {
    let events = database.events(range)?;
    let mut previous: HashMap<_, _> = database
        .events(&selection.previous(range))?
        .into_iter()
        .map(|event| (event.name, event.count))
        .collect();
    let hidden = events.len().saturating_sub(EVENT_LIMIT);
    // Not cut, as agents need the exact names for the breakdown. The server only accepts short ones.
    let name = Option::<String>::unwrap_or_default;
    let mut rows = Vec::new();
    for event in events {
        let before = previous.remove(&event.name).unwrap_or_default();
        if rows.len() < EVENT_LIMIT {
            rows.push(json!({
                "from_sdk": is_from_sdk(&event),
                "count": compared(event.count, before),
                "users": event.users,
                "name": name(event.name),
            }));
        }
    }
    let mut missing: Vec<_> = previous.into_iter().collect();
    missing.sort_unstable_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    missing.truncate(MISSING_EVENT_LIMIT);
    let missing: Vec<_> = missing
        .into_iter()
        .map(|(event, count)| json!({"name": name(event), "previous": count}))
        .collect();
    Ok(json!({"events": rows, "less_frequent_events_left_out": hidden, "missing": missing}))
}

fn breakdown(database: &Snapshot, range: &Range, arguments: &Arguments) -> rusqlite::Result<Value> {
    let event = arguments.event.as_deref().filter(|name| !name.is_empty());
    if arguments.parameter.is_empty() {
        let names = database.parameters(range, event, PARAMETER_LIMIT)?;
        return Ok(json!({"parameters": names}));
    }
    let breakdown = database.breakdown(range, event, &arguments.parameter, VALUE_LIMIT)?;
    let listed: i64 = breakdown.values.iter().map(|value| value.count).sum();
    let all = listed + breakdown.other_count;
    let values: Vec<_> = breakdown
        .values
        .into_iter()
        .map(|value| {
            json!({
                "value": value.value.map(|text| shorten(text, MAX_LENGTH)),
                "count": value.count,
                "share": format!("{:.1}%", value.count as f64 / all as f64 * 100.0),
                "users": value.users,
            })
        })
        .collect();
    let number = breakdown
        .number
        .map(|number| json!({"average": number.average, "lowest": number.least, "highest": number.greatest}));
    Ok(json!({
        "count": all,
        "values": values,
        "other_values": {"values": breakdown.other_values, "count": breakdown.other_count},
        "number": number,
    }))
}

fn retention(database: &Snapshot, selection: &Selection, range: &Range) -> rusqlite::Result<Value> {
    let cohorts = retention::cohorts(database, selection, range)?;
    let today = selection.today();
    let came_back = |days: i64, share: &Share| {
        json!({
            "days_later": days,
            "users": share.users,
            "returned": share.returned,
            "share": share.percent(),
        })
    };
    let totals = retention::totals(&cohorts, selection.first_day(), today);
    let totals: Vec<_> = DAYS_LATER
        .iter()
        .zip(&totals)
        .map(|(days, total)| {
            let mut row = came_back(*days, &total.share);
            row["installed_from"] = json!(iso_date(total.first_day));
            row["installed_to"] = json!(iso_date(total.last_day));
            row
        })
        .collect();
    let weeks: Vec<_> = retention::weeks(&cohorts, today)
        .into_iter()
        .map(|week| {
            let shares = DAYS_LATER.iter().zip(&week.shares);
            json!({
                "week_from": iso_date(week.first_day),
                "new_users": week.users,
                "came_back": shares.map(|(days, share)| came_back(*days, share)).collect::<Vec<_>>(),
            })
        })
        .collect();
    Ok(json!({"totals": totals, "weeks": weeks}))
}

fn filters(database: &Snapshot, range: &Range) -> rusqlite::Result<Value> {
    let [versions, platforms, devices] = database.segments(range, VALUE_LIMIT)?.map(|values| {
        let values = values.into_iter();
        values
            .map(|(value, users)| {
                let is_cut = value.chars().nth(MAX_LENGTH).is_some();
                let mut row = json!({"value": shorten(value, MAX_LENGTH), "users": users});
                if is_cut {
                    row["too_long_to_filter"] = json!(true);
                }
                row
            })
            .collect::<Vec<_>>()
    });
    Ok(json!({"versions": versions, "platforms": platforms, "devices": devices}))
}
