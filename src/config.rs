use std::{collections::HashMap, env};

pub struct Config {
    pub address: String,
    pub database: String,
    pub user: String,
    pub password: String,
    /// How many batches of events one address may send per minute, or 0 for any number.
    pub rate_limit: u32,
    /// Whether to ask GitHub every day if there is a new version.
    pub update_check: bool,
    pub notifications: bool,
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
        let rate_limit = get("PLAINSTATS_RATE_LIMIT", "600")
            .parse()
            .map_err(|_| "PLAINSTATS_RATE_LIMIT must be a whole number, or 0 for no limit")?;
        let update_check = get("PLAINSTATS_UPDATE_CHECK", "true")
            .parse()
            .map_err(|_| "PLAINSTATS_UPDATE_CHECK must be true or false")?;
        let config = Self {
            address: get("PLAINSTATS_ADDRESS", "127.0.0.1:8080"),
            database: get("PLAINSTATS_DATABASE", "plainstats.db"),
            user: get("PLAINSTATS_USER", "admin"),
            password: get("PLAINSTATS_PASSWORD", ""),
            rate_limit,
            update_check,
            notifications: get("PLAINSTATS_NOTIFICATIONS", "false")
                .parse()
                .map_err(|_| "PLAINSTATS_NOTIFICATIONS must be true or false")?,
        };
        if config.user.is_empty() || config.password.is_empty() {
            return Err("set PLAINSTATS_USER and PLAINSTATS_PASSWORD in the file .env, see .env.example".into());
        }
        Ok(config)
    }
}
