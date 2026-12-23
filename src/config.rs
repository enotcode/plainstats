use std::{collections::HashMap, env};

pub struct Config {
    pub address: String,
    pub database: String,
    pub user: String,
    pub password: String,
}

/// Set in the Docker image.
pub fn requires_volume() -> bool {
    env::var("PLAINSTATS_REQUIRE_VOLUME").is_ok_and(|value| value == "true")
}

impl Config {
    /// Reads environment variables, and the file .env for those that are not set.
    pub fn load() -> Result<Self, String> {
        let file: HashMap<String, String> = match dotenvy::dotenv_iter() {
            Ok(lines) => lines.collect::<Result<_, _>>(),
            Err(error) if error.not_found() => Ok(HashMap::new()),
            Err(error) => Err(error),
        }
        .map_err(|error| format!("reading .env failed: {error}"))?;
        let get = |name: &str, default: &str| {
            env::var(name)
                .ok()
                .or_else(|| file.get(name).cloned())
                .unwrap_or_else(|| default.to_owned())
        };
        let config = Self {
            address: get("PLAINSTATS_ADDRESS", "127.0.0.1:8080"),
            database: get("PLAINSTATS_DATABASE", "plainstats.db"),
            user: get("PLAINSTATS_USER", "admin"),
            password: get("PLAINSTATS_PASSWORD", ""),
        };
        if config.user.is_empty() || config.password.is_empty() {
            return Err("set PLAINSTATS_USER and PLAINSTATS_PASSWORD in the file .env, see .env.example".into());
        }
        Ok(config)
    }
}
