use std::env;

use crate::event::is_valid_name;

pub struct Config {
    pub address: String,
    pub database: String,
    pub namespace: String,
    pub password: String,
}

impl Config {
    pub fn from_env() -> Result<Self, String> {
        let get = |name: &str, default: &str| env::var(name).unwrap_or_else(|_| default.to_owned());
        let config = Self {
            address: get("PLAINSTATS_ADDRESS", "127.0.0.1:8080"),
            database: get("PLAINSTATS_DATABASE", "plainstats.db"),
            namespace: get("PLAINSTATS_NAMESPACE", "default"),
            password: get("PLAINSTATS_PASSWORD", ""),
        };
        if config.password.is_empty() {
            return Err("set PLAINSTATS_PASSWORD to the password of the dashboard".into());
        }
        // The path /v3/w/ is a different API in the TelemetryDeck protocol.
        if !is_valid_name(&config.namespace) || config.namespace == "w" {
            return Err(
                "PLAINSTATS_NAMESPACE may only contain letters, digits, '.', '_' and '-', and must not be 'w'".into(),
            );
        }
        Ok(config)
    }
}
