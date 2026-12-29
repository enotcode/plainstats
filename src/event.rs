//! The TelemetryDeck ingest API v3 format: https://docs.telemetrydeck.com/ingest/v3/

use std::{collections::HashMap, fmt};

use serde::{
    Deserializer,
    de::{Error, SeqAccess, Visitor},
};
use serde_json::{Map, Value, value::RawValue};
use sha2::{Digest, Sha256};
use time::{OffsetDateTime, format_description::well_known::Rfc3339};

const MAX_EVENT_BYTES: usize = 1_000_000;
/// Of events and parameters. Pages show many of them at once.
pub(crate) const MAX_NAME_BYTES: usize = 1000;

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
    /// All other fields, as a JSON object.
    pub parameters: String,
    /// The same for an event that is sent again.
    pub fingerprint: [u8; 32],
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
    let mut invalid = None;
    let mut json = serde_json::Deserializer::from_slice(body);
    let events = json
        .deserialize_seq(Batch { invalid: &mut invalid })
        .and_then(|events| json.end().map(|()| events));
    events.map_err(|error| invalid.unwrap_or_else(|| format!("expected a JSON array: {error}")))
}

/// Parses one event after the other. All at once, a small body could take a hundred times its size in memory.
struct Batch<'a> {
    invalid: &'a mut Option<String>,
}

impl<'de> Visitor<'de> for Batch<'_> {
    type Value = Vec<Event>;

    fn expecting(&self, formatter: &mut fmt::Formatter) -> fmt::Result {
        formatter.write_str("an array of events")
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut sequence: A) -> Result<Vec<Event>, A::Error> {
        let mut events = Vec::new();
        // Two equal events in one batch are not a mistake: a game can send them in the same millisecond.
        let mut repetitions: HashMap<[u8; 32], u32> = HashMap::new();
        while let Some(text) = sequence.next_element::<&RawValue>()? {
            match parse(text.get(), &mut repetitions) {
                Ok(event) => events.push(event),
                Err(error) => {
                    *self.invalid = Some(format!("event {}: {error}", events.len()));
                    return Err(A::Error::custom("invalid event"));
                }
            }
        }
        Ok(events)
    }
}

fn parse(text: &str, repetitions: &mut HashMap<[u8; 32], u32>) -> Result<Event, String> {
    if text.len() > MAX_EVENT_BYTES {
        return Err(format!("larger than {MAX_EVENT_BYTES} bytes"));
    }
    let event: Value = serde_json::from_str(text).map_err(|error| error.to_string())?;
    // With sorted keys.
    let source = event.to_string();
    let Value::Object(mut fields) = event else {
        return Err("not a JSON object".into());
    };
    if let Some(key) = fields.keys().find(|key| !is_valid_name(key)) {
        return Err(format!("invalid key {key:?}"));
    }
    if fields.keys().any(|key| key.len() > MAX_NAME_BYTES) {
        return Err(format!("a key is longer than {MAX_NAME_BYTES} bytes"));
    }

    let app_id = required(&mut fields, "appID")?.to_uppercase();
    let user = required(&mut fields, "clientUser")?;
    let received_at = OffsetDateTime::parse(&required(&mut fields, "receivedAt")?, &Rfc3339)
        .map_err(|_| "receivedAt is not an ISO 8601 date with a time zone")?;
    let name = optional(&mut fields, "type")?;
    if name.as_deref().is_some_and(|name| !is_valid_name(name)) {
        return Err("invalid type".into());
    }
    if name.as_ref().is_some_and(|name| name.len() > MAX_NAME_BYTES) {
        return Err(format!("type is longer than {MAX_NAME_BYTES} bytes"));
    }

    let repetition = repetitions.entry(Sha256::digest(&source).into()).or_default();
    let fingerprint = Sha256::new()
        .chain_update(repetition.to_le_bytes())
        .chain_update(&source)
        .finalize();
    *repetition += 1;
    Ok(Event {
        fingerprint: fingerprint.into(),
        app_id,
        user,
        session: optional(&mut fields, "sessionID")?,
        name,
        received_at: (received_at.unix_timestamp_nanos() / 1_000_000) as i64,
        is_test: match fields.remove("isTestMode") {
            Some(Value::String(text)) if text == "true" => true,
            Some(Value::String(text)) if text == "false" => false,
            Some(Value::Bool(value)) => value,
            None | Some(Value::Null) => false,
            _ => return Err("isTestMode must be true or false".into()),
        },
        value: fields.remove("floatValue").and_then(|value| value.as_f64()),
        parameters: Value::Object(fields).to_string(),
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
