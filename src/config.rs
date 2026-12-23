use std::env;

pub struct Config {
    pub address: String,
    pub database: String,
    pub password: String,
}

impl Config {
    pub fn from_env() -> Result<Self, String> {
        let get = |name: &str, default: &str| env::var(name).unwrap_or_else(|_| default.to_owned());
        let config = Self {
            address: get("PLAINSTATS_ADDRESS", "127.0.0.1:8080"),
            database: get("PLAINSTATS_DATABASE", "plainstats.db"),
            password: get("PLAINSTATS_PASSWORD", ""),
        };
        if config.password.is_empty() {
            return Err("set PLAINSTATS_PASSWORD to the password of the dashboard".into());
        }
        Ok(config)
    }
}
