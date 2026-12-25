//! Looks for a newer version, so the pages can say that there is one. It is never installed by itself.

use std::{
    sync::{PoisonError, RwLock},
    time::Duration,
};

use crate::{blocking_result, icons};

/// The branch main has the latest release.
const MANIFEST: &str = concat!(env!("CARGO_PKG_REPOSITORY"), "/raw/main/Cargo.toml");
const MAX_MANIFEST_BYTES: u64 = 64 * 1024;

const CHECK_EVERY: Duration = Duration::from_secs(24 * 60 * 60);
const RETRY_AFTER: Duration = Duration::from_secs(60 * 60);

/// The same for the whole program, as every page shows it.
static AVAILABLE: RwLock<Option<Version>> = RwLock::new(None);

type Version = [u32; 3];

/// Such as "0.3.0", or `None` if no newer version is known.
pub fn available() -> Option<String> {
    let version = *AVAILABLE.read().unwrap_or_else(PoisonError::into_inner);
    version.map(|[major, minor, patch]| format!("{major}.{minor}.{patch}"))
}

/// Checks every day, as long as the server runs.
pub async fn keep_checking() {
    let mut failed = false;
    loop {
        let result = blocking_result(|| {
            let manifest = icons::get(MANIFEST, MAX_MANIFEST_BYTES).map_err(|error| error.to_string())?;
            compare(&String::from_utf8_lossy(&manifest))
        })
        .await;
        // Once is enough: some servers have no access to the internet.
        if let (Err(error), false) = (&result, failed) {
            eprintln!("Checking for a new version failed, trying again every hour: {error}");
        }
        failed = result.is_err();
        tokio::time::sleep(if failed { RETRY_AFTER } else { CHECK_EVERY }).await;
    }
}

/// Remembers the version of this Cargo.toml if it is newer than the running one.
pub fn compare(manifest: &str) -> Result<(), String> {
    let latest = manifest
        .lines()
        .find_map(|line| line.strip_prefix("version = \"")?.strip_suffix('"'))
        .and_then(parse)
        .ok_or("the answer has no version")?;
    let is_newer = parse(env!("CARGO_PKG_VERSION")).is_some_and(|current| latest > current);
    *AVAILABLE.write().unwrap_or_else(PoisonError::into_inner) = is_newer.then_some(latest);
    Ok(())
}

/// Only plain versions, so nothing else can get into the pages.
fn parse(version: &str) -> Option<Version> {
    let parts: Vec<u32> = version
        .split('.')
        .map(|part| part.parse().ok())
        .collect::<Option<_>>()?;
    parts.try_into().ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versions_are_compared_as_numbers() {
        assert!(parse("0.10.0") > parse("0.9.12"));
        assert!(parse("1.0.0") > parse("0.99.99"));
        for invalid in ["", "1", "1.2", "1.2.3.4", "1.2.3-beta", "<b>.1.2"] {
            assert_eq!(parse(invalid), None, "{invalid}");
        }
    }
}
