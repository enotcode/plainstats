use std::time::Duration;

use axum::{
    body::Bytes,
    extract::{FromRequest, Path, Request, State},
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
};
use tokio::time::timeout;

use crate::{App, blocking_result, event, limit};

/// Larger batches are rare, so only a few are received at once.
const LARGE_BYTES: u32 = 1024 * 1024;

/// What a small batch counts at least, because an open request takes memory too.
const LEAST_BYTES: u32 = 1024;

/// How long a device may take to send a batch. Otherwise, those that never finish would block the others.
const RECEIVE_LARGE_TIMEOUT: Duration = Duration::from_secs(120);
const RECEIVE_SMALL_TIMEOUT: Duration = Duration::from_secs(30);

/// Answers with the number of accepted events once they are stored: SDKs then delete their copy.
pub async fn events(State(app): State<App>, Path(namespace): Path<String>, request: Request) -> Response {
    // The ID of an app is unique. Its namespace may have changed since the version that sends this was released.
    if !event::is_valid_namespace(&namespace) {
        return (StatusCode::NOT_FOUND, format!("invalid namespace '{namespace}'")).into_response();
    }
    if let Some(limiter) = &app.ingest_limit {
        let address = limit::client_address(request.headers(), request.extensions());
        if let Err(wait) = limiter.take(address) {
            // The same status as when the server is busy: for 429, SDKs may drop the events.
            return try_later(limit::seconds(wait));
        }
    }
    let (place, receive_timeout) = match small_size(request.headers()) {
        Some(bytes) => {
            let places = app.small_batches.clone();
            (
                places.try_acquire_many_owned(bytes.max(LEAST_BYTES)),
                RECEIVE_SMALL_TIMEOUT,
            )
        }
        None => (app.large_batches.clone().try_acquire_owned(), RECEIVE_LARGE_TIMEOUT),
    };
    let Ok(place) = place else {
        return try_again();
    };
    let body = match timeout(receive_timeout, Bytes::from_request(request, &())).await {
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

/// In bytes, or `None` if the batch is large or its size is not known.
fn small_size(headers: &HeaderMap) -> Option<u32> {
    let length = headers.get(header::CONTENT_LENGTH)?.to_str().ok()?.parse().ok()?;
    (length <= LARGE_BYTES).then_some(length)
}

fn failed(error: &str) -> Response {
    eprintln!("Storing events failed: {error}");
    try_again()
}

/// SDKs keep the events and send them again.
fn try_again() -> Response {
    try_later("5".into())
}

fn try_later(seconds: String) -> Response {
    (
        StatusCode::SERVICE_UNAVAILABLE,
        [(header::RETRY_AFTER, seconds)],
        "try again later",
    )
        .into_response()
}
