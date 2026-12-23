use axum::{
    body::Bytes,
    extract::{Path, State},
    http::{StatusCode, header},
    response::{IntoResponse, Response},
};

use crate::{App, event};

/// Answers with the number of accepted events once they are stored: SDKs then delete their copy.
pub async fn events(State(app): State<App>, Path(namespace): Path<String>, body: Bytes) -> Response {
    // The ID of an app is unique. Its namespace may have changed since the version that sends this was released.
    if !event::is_valid_namespace(&namespace) {
        return (StatusCode::NOT_FOUND, format!("invalid namespace '{namespace}'")).into_response();
    }
    let events = match event::parse_batch(&body) {
        Ok(events) => events,
        Err(error) => return (StatusCode::UNPROCESSABLE_ENTITY, error).into_response(),
    };
    let count = events.len();
    let result = app
        .write(move |database| {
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
        Err(error) => {
            eprintln!("Storing events failed: {error}");
            // SDKs keep the events and try again.
            (
                StatusCode::SERVICE_UNAVAILABLE,
                [(header::RETRY_AFTER, "5")],
                "try again later",
            )
                .into_response()
        }
    }
}
