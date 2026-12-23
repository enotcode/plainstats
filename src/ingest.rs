use std::time::Duration;

use axum::{
    body::Bytes,
    extract::{FromRequest, Path, Request, State},
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
};
use tokio::time::timeout;

use crate::{App, blocking_result, event};

/// Larger batches are rare, so only a few are received at once.
const LARGE_BYTES: u64 = 1024 * 1024;

/// How long a device may take to send a batch. Otherwise, a few that never finish would block the others.
const RECEIVE_TIMEOUT: Duration = Duration::from_secs(120);

/// Answers with the number of accepted events once they are stored: SDKs then delete their copy.
pub async fn events(State(app): State<App>, Path(namespace): Path<String>, request: Request) -> Response {
    // The ID of an app is unique. Its namespace may have changed since the version that sends this was released.
    if !event::is_valid_namespace(&namespace) {
        return (StatusCode::NOT_FOUND, format!("invalid namespace '{namespace}'")).into_response();
    }
    let places = if is_large(request.headers()) {
        &app.large_batches
    } else {
        &app.small_batches
    };
    let place = match places.clone().try_acquire_owned() {
        Ok(place) => place,
        Err(_) => return try_again(),
    };
    let body = match timeout(RECEIVE_TIMEOUT, Bytes::from_request(request, &())).await {
        Ok(Ok(body)) => body,
        Ok(Err(error)) => return error.into_response(),
        Err(_) => return try_again(),
    };

    // Never closed.
    let turn = app.batches.clone().acquire_owned().await.expect("semaphore is open");
    let parsed = blocking_result(move || {
        let events = event::parse_batch(&body);
        Ok((events, place, turn))
    })
    .await;
    let (events, place, turn) = match parsed {
        Ok((Ok(events), place, turn)) => (events, place, turn),
        Ok((Err(error), _, _)) => return (StatusCode::UNPROCESSABLE_ENTITY, error).into_response(),
        Err(error) => return failed(&error),
    };
    let count = events.len();
    let result = app
        .write(move |database| {
            let _permits = (place, turn);
            if let Some(id) = database.unknown_app(&events)? {
                return Ok(Some(id));
            }
            database.insert(&events)?;
            Ok(None)
        })
        .await;
    match result {
        Ok(None) => count.to_string().into_response(),
        // Unlike TelemetryDeck, so a typo is noticed right away.
        Ok(Some(id)) => (StatusCode::NOT_FOUND, format!("unknown app '{id}'")).into_response(),
        Err(error) => failed(&error),
    }
}

/// Also if the size is not known.
fn is_large(headers: &HeaderMap) -> bool {
    let length = headers.get(header::CONTENT_LENGTH);
    let length = length.and_then(|length| length.to_str().ok()?.parse::<u64>().ok());
    length.is_none_or(|length| length > LARGE_BYTES)
}

fn failed(error: &str) -> Response {
    eprintln!("Storing events failed: {error}");
    try_again()
}

/// SDKs keep the events and send them again.
fn try_again() -> Response {
    (
        StatusCode::SERVICE_UNAVAILABLE,
        [(header::RETRY_AFTER, "5")],
        "try again later",
    )
        .into_response()
}
