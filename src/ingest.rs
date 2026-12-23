use axum::{
    body::Bytes,
    extract::{Path, State},
    http::{StatusCode, header},
    response::{IntoResponse, Response},
};

use crate::{App, event};

/// Answers with the number of accepted events once they are stored: SDKs then delete their copy.
pub async fn events(State(app): State<App>, Path(namespace): Path<String>, body: Bytes) -> Response {
    if namespace != app.config.namespace {
        // Unlike TelemetryDeck, so a typo is noticed right away.
        return (StatusCode::NOT_FOUND, format!("unknown namespace '{namespace}'")).into_response();
    }
    let events = match event::parse_batch(&body) {
        Ok(events) => events,
        Err(error) => return (StatusCode::UNPROCESSABLE_ENTITY, error).into_response(),
    };
    let count = events.len();
    match app.query(move |database| database.insert(&events)).await {
        Ok(()) => count.to_string().into_response(),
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
