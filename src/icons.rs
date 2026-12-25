//! The icons of the apps, from their store pages. They are stored, so the browser does not ask the stores.

use std::{error::Error, sync::LazyLock, time::Duration};

use axum::{
    extract::{Path, State},
    http::{HeaderValue, header},
    response::{IntoResponse, Response},
};
use ureq::Agent;

use crate::{App, blocking_result, db::DAY, web::now};

const DEFAULT: &str = include_str!("../assets/app-icon.svg");

/// The page of an app in Google Play has more than a megabyte.
const MAX_PAGE_BYTES: u64 = 5 * 1024 * 1024;
const MAX_IMAGE_BYTES: u64 = 1024 * 1024;

/// Apps change their icons rarely.
const REFRESH_AFTER: i64 = 7 * DAY;
/// If there was none, maybe because the store could not be reached.
const RETRY_AFTER: i64 = DAY / 24;

static AGENT: LazyLock<Agent> = LazyLock::new(|| {
    Agent::config_builder()
        .https_only(true)
        .timeout_global(Some(Duration::from_secs(10)))
        .user_agent("plainstats")
        .build()
        .into()
});

/// An app in a store. Only made of checked parts, so the server cannot be sent to other addresses.
#[derive(Debug, PartialEq)]
pub enum StoreApp {
    AppStore { country: String, id: String },
    GooglePlay { package: String },
}

impl StoreApp {
    /// `None` for all other websites.
    pub fn from_url(url: &str) -> Option<Self> {
        let (scheme, rest) = url.split_once("://")?;
        if !["https", "http"].contains(&scheme) {
            return None;
        }
        let (address, query) = rest.split('#').next()?.split_once('?').unwrap_or((rest, ""));
        let mut parts = address.split(['/', '#']);
        match parts.next()? {
            "apps.apple.com" | "itunes.apple.com" => {
                let parts: Vec<_> = parts.collect();
                let id = parts.iter().rev().find_map(|part| part.strip_prefix("id"))?;
                let country = parts.first().filter(|part| part.len() == 2);
                let country = country.map_or("us", |country| *country);
                let is_valid = !id.is_empty()
                    && id.bytes().all(|byte| byte.is_ascii_digit())
                    && country.bytes().all(|byte| byte.is_ascii_alphabetic());
                is_valid.then(|| Self::AppStore {
                    country: country.to_owned(),
                    id: id.to_owned(),
                })
            }
            "play.google.com" => {
                let package = query.split('&').find_map(|part| part.strip_prefix("id="))?;
                let is_valid = !package.is_empty()
                    && package
                        .bytes()
                        .all(|byte| byte.is_ascii_alphanumeric() || b"._".contains(&byte));
                is_valid.then(|| Self::GooglePlay {
                    package: package.to_owned(),
                })
            }
            _ => None,
        }
    }

    fn fetch_icon(&self) -> Result<Vec<u8>, Box<dyn Error>> {
        let image = match self {
            Self::AppStore { country, id } => {
                let found = get(
                    &format!("https://itunes.apple.com/lookup?id={id}&country={country}"),
                    MAX_PAGE_BYTES,
                )?;
                app_store_image(&found)
            }
            Self::GooglePlay { package } => {
                let page = get(
                    &format!("https://play.google.com/store/apps/details?id={package}"),
                    MAX_PAGE_BYTES,
                )?;
                google_play_image(&String::from_utf8_lossy(&page))
            }
        };
        let image = get(&image.ok_or("the store shows no icon for it")?, MAX_IMAGE_BYTES)?;
        content_type(&image).ok_or("the icon is not an image")?;
        Ok(image)
    }
}

pub(crate) fn get(url: &str, limit: u64) -> Result<Vec<u8>, ureq::Error> {
    let mut response = AGENT.get(url).call()?;
    response.body_mut().with_config().limit(limit).read_to_vec()
}

fn app_store_image(found: &[u8]) -> Option<String> {
    let found: serde_json::Value = serde_json::from_slice(found).ok()?;
    let url = found["results"][0]["artworkUrl100"].as_str()?;
    let host = url.strip_prefix("https://")?.split('/').next()?;
    host.ends_with(".mzstatic.com")
        .then(|| url.replace("/100x100bb.", "/256x256bb."))
}

fn google_play_image(page: &str) -> Option<String> {
    let (_, rest) = page.split_once("<meta property=\"og:image\" content=\"")?;
    let url = rest.split_once('"')?.0;
    // The part after "=" is the size.
    let url = url.split_once('=').map_or(url, |(url, _)| url);
    url.starts_with("https://play-lh.googleusercontent.com/")
        .then(|| format!("{url}=s256"))
}

/// Only images that cannot have scripts.
fn content_type(image: &[u8]) -> Option<&'static str> {
    match image {
        [0x89, b'P', b'N', b'G', ..] => Some("image/png"),
        [0xff, 0xd8, 0xff, ..] => Some("image/jpeg"),
        [b'R', b'I', b'F', b'F', _, _, _, _, b'W', b'E', b'B', b'P', ..] => Some("image/webp"),
        _ => None,
    }
}

/// Fetches the icon if it is not known yet. The page does not wait for that, only the image.
pub async fn icon(State(app): State<App>, Path(id): Path<String>) -> Response {
    match stored_or_fetched(&app, &id).await {
        Ok(Some(image)) if content_type(&image).is_some() => {
            let content_type = content_type(&image).unwrap_or_default();
            respond(content_type, "private, max-age=86400", image)
        }
        Ok(_) => respond("image/svg+xml", "private, max-age=300", DEFAULT),
        Err(error) => {
            eprintln!("Reading the icon failed: {error}");
            respond("image/svg+xml", "no-store", DEFAULT)
        }
    }
}

fn respond(content_type: &'static str, caching: &'static str, image: impl IntoResponse) -> Response {
    let mut response = image.into_response();
    let headers = response.headers_mut();
    headers.insert(header::CONTENT_TYPE, HeaderValue::from_static(content_type));
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static(caching));
    response
}

async fn stored_or_fetched(app: &App, id: &str) -> Result<Option<Vec<u8>>, String> {
    let stored = || {
        let id = id.to_owned();
        app.read(move |database| database.icon(&id))
    };
    let is_fresh =
        |checked_at: i64, has_image: bool| now() - checked_at < if has_image { REFRESH_AFTER } else { RETRY_AFTER };
    let Some(icon) = stored().await? else {
        return Ok(None);
    };
    if is_fresh(icon.checked_at, icon.image.is_some()) {
        return Ok(icon.image);
    }
    let Some(store_app) = StoreApp::from_url(&icon.store_url) else {
        return Ok(None);
    };

    // One after the other, and not twice if several pages want the same one.
    let _turn = app.icons.lock().await;
    let Some(icon) = stored().await? else {
        return Ok(None);
    };
    if is_fresh(icon.checked_at, icon.image.is_some()) {
        return Ok(icon.image);
    }
    let fetched = blocking_result(move || store_app.fetch_icon().map_err(|error| error.to_string())).await;
    if let Err(error) = &fetched {
        eprintln!("No icon from {}: {error}", icon.store_url);
    }
    let fetched = fetched.ok();
    let (id, image) = (id.to_owned(), fetched.clone());
    app.write(move |database| database.save_icon(&id, &icon.store_url, image.as_deref(), now()))
        .await?;
    Ok(fetched.or(icon.image))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recognizes_apps_in_stores() {
        let app_store = |country: &str, id: &str| {
            Some(StoreApp::AppStore {
                country: country.into(),
                id: id.into(),
            })
        };
        let google_play = |package: &str| {
            Some(StoreApp::GooglePlay {
                package: package.into(),
            })
        };
        for (url, expected) in [
            (
                "https://apps.apple.com/de/app/last-frog/id123?l=en",
                app_store("de", "123"),
            ),
            ("https://apps.apple.com/app/id123", app_store("us", "123")),
            (
                "https://itunes.apple.com/us/app/idle-game/id9#top",
                app_store("us", "9"),
            ),
            (
                "https://play.google.com/store/apps/details?hl=en&id=com.example.a_b",
                google_play("com.example.a_b"),
            ),
            ("https://play.google.com/store/apps/details?id=a%26b", None),
            ("https://play.google.com/store/apps/details", None),
            ("https://apps.apple.com/us/app/name", None),
            ("https://apps.apple.com/us/app/id12x", None),
            ("https://apps.apple.com.example/us/app/id1", None),
            ("https://apps.apple.com@example.org/us/app/id1", None),
            ("https://store.example/id1", None),
            ("", None),
        ] {
            assert_eq!(StoreApp::from_url(url), expected, "{url}");
        }
    }

    #[test]
    fn finds_the_image_in_what_the_stores_answer() {
        let answer = |url: &str| serde_json::json!({"results": [{"artworkUrl100": url}]}).to_string();
        assert_eq!(
            app_store_image(answer("https://is1-ssl.mzstatic.com/a.png/100x100bb.jpg").as_bytes()).as_deref(),
            Some("https://is1-ssl.mzstatic.com/a.png/256x256bb.jpg")
        );
        assert_eq!(
            app_store_image(answer("https://example.org/100x100bb.jpg").as_bytes()),
            None
        );
        assert_eq!(app_store_image(br#"{"resultCount":0,"results":[]}"#), None);

        let page = |url: &str| format!("<head><meta property=\"og:image\" content=\"{url}\"></head>");
        assert_eq!(
            google_play_image(&page("https://play-lh.googleusercontent.com/abc=s0-br30")).as_deref(),
            Some("https://play-lh.googleusercontent.com/abc=s256")
        );
        assert_eq!(google_play_image(&page("https://example.org/abc")), None);
        assert_eq!(google_play_image("<head></head>"), None);
    }
}
