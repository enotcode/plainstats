//! Tells Docker whether the server works. The image has no other program that could ask.

use std::{net::SocketAddr, time::Duration};

use axum::{
    extract::State,
    http::{StatusCode, header},
    response::{IntoResponse, Response},
};
use ureq::Agent;

use crate::{App, blocking, db};

/// Waits neither for slow pages nor for long changes: a busy server must not be taken for a broken one.
pub async fn show(State(app): State<App>) -> Response {
    let caching = [(header::CACHE_CONTROL, "no-store")];
    let config = app.config.clone();
    match blocking(move || db::read(&config.database, |database| database.setting("salt"))).await {
        Ok(_) => (caching, "ok").into_response(),
        Err(error) => {
            eprintln!("The database cannot be used: {error}");
            (StatusCode::SERVICE_UNAVAILABLE, caching, "the database cannot be used").into_response()
        }
    }
}

/// Asks the server that listens on this address.
pub fn check(address: &str) -> Result<(), String> {
    let agent: Agent = Agent::config_builder()
        .timeout_global(Some(Duration::from_secs(4)))
        // One that is set for the container cannot reach this address.
        .proxy(None)
        .build()
        .into();
    let url = format!("http://{}/health", reachable(address));
    agent.get(&url).call().map_err(|error| format!("{url}: {error}"))?;
    Ok(())
}

/// A server can listen on all addresses, but not be asked there.
fn reachable(address: &str) -> String {
    match address.parse::<SocketAddr>() {
        Ok(SocketAddr::V4(address)) if address.ip().is_unspecified() => format!("127.0.0.1:{}", address.port()),
        Ok(SocketAddr::V6(address)) if address.ip().is_unspecified() => format!("[::1]:{}", address.port()),
        _ => address.to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn asks_on_an_address_that_can_be_reached() {
        for (address, expected) in [
            ("0.0.0.0:8080", "127.0.0.1:8080"),
            ("[::]:8080", "[::1]:8080"),
            ("192.168.0.2:80", "192.168.0.2:80"),
            ("localhost:8080", "localhost:8080"),
        ] {
            assert_eq!(reachable(address), expected);
        }
    }
}
