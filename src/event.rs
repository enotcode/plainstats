//! The TelemetryDeck ingest API v3 format: https://docs.telemetrydeck.com/ingest/v3/

use serde_json::{Map, Value};
use time::{OffsetDateTime, format_description::well_known::Rfc3339};

const MAX_EVENT_BYTES: usize = 1_000_000;

#[derive(Debug)]
pub struct Event {
    pub app_id: String,
    pub user: String,
    pub session: Option<String>,
    pub name: Option<String>,
    /// Milliseconds since 1970, by the clock of the device.
    pub received_at: i64,
    pub is_test: bool,
    pub value: Option<f64>,
    /// All other fields.
    pub parameters: Map<String, Value>,
    /// The event as it was sent, with sorted keys. Used to recognize duplicates.
    pub source: String,
}

/// Letters, digits, '.', '_' and '-'.
pub fn is_valid_name(text: &str) -> bool {
    !text.is_empty()
        && text
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"._-".contains(&byte))
}

/// The path /v3/w/ is a different API in the TelemetryDeck protocol.
pub fn is_valid_namespace(text: &str) -> bool {
    is_valid_name(text) && text != "w"
}

/// Parses a batch. As in the original API, a single invalid event rejects all of them.
pub fn parse_batch(body: &[u8]) -> Result<Vec<Event>, String> {
    let events: Vec<Value> = serde_json::from_slice(body).map_err(|error| format!("expected a JSON array: {error}"))?;
    events
        .into_iter()
        .enumerate()
        .map(|(index, event)| parse(event).map_err(|error| format!("event {index}: {error}")))
        .collect()
}

fn parse(event: Value) -> Result<Event, String> {
    let source = event.to_string();
    if source.len() > MAX_EVENT_BYTES {
        return Err(format!("larger than {MAX_EVENT_BYTES} bytes"));
    }
    let Value::Object(mut fields) = event else {
        return Err("not a JSON object".into());
    };
    if let Some(key) = fields.keys().find(|key| !is_valid_name(key)) {
        return Err(format!("invalid key {key:?}"));
    }

    let app_id = required(&mut fields, "appID")?.to_uppercase();
    let user = required(&mut fields, "clientUser")?;
    let received_at = OffsetDateTime::parse(&required(&mut fields, "receivedAt")?, &Rfc3339)
        .map_err(|_| "receivedAt is not an ISO 8601 date with a time zone")?;
    let name = optional(&mut fields, "type")?;
    if name.as_deref().is_some_and(|name| !is_valid_name(name)) {
        return Err("invalid type".into());
    }
    Ok(Event {
        app_id,
        user,
        session: optional(&mut fields, "sessionID")?,
        name,
        received_at: (received_at.unix_timestamp_nanos() / 1_000_000) as i64,
        is_test: match fields.remove("isTestMode") {
            Some(Value::String(text)) => text == "true",
            Some(Value::Bool(value)) => value,
            _ => false,
        },
        value: fields.remove("floatValue").and_then(|value| value.as_f64()),
        parameters: fields,
        source,
    })
}

fn required(fields: &mut Map<String, Value>, key: &str) -> Result<String, String> {
    optional(fields, key)?.ok_or_else(|| format!("{key} is missing"))
}

fn optional(fields: &mut Map<String, Value>, key: &str) -> Result<Option<String>, String> {
    match fields.remove(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(text)) => Ok(Some(text)),
        Some(_) => Err(format!("{key} is not a string")),
    }
}
