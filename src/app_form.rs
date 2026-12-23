//! What can be entered about an app. The page asks for the same checks while somebody types.

use axum::{
    Json,
    extract::{Query, State},
    http::StatusCode,
    response::{IntoResponse, Response},
};
use serde::{Deserialize, Serialize};

use crate::{
    App,
    db::{AppDetails, RegisteredApp},
    event::is_valid_name,
    icons::StoreApp,
};

const MAX_NAME_CHARS: usize = 100;
const MAX_URL_CHARS: usize = 500;

/// One text for each field, or empty.
#[derive(Default, Serialize)]
pub struct Messages {
    pub namespace: &'static str,
    pub name: &'static str,
    pub store_url: &'static str,
}

impl Messages {
    fn is_empty(&self) -> bool {
        [self.namespace, self.name, self.store_url]
            .iter()
            .all(|text| text.is_empty())
    }
}

/// The details as they are stored, or what is wrong with them.
pub fn checked(form: &AppDetails) -> Result<AppDetails, Messages> {
    let details = AppDetails {
        namespace: form.namespace.trim().to_owned(),
        name: form.name.trim().to_owned(),
        store_url: with_scheme(form.store_url.trim()),
    };
    let errors = Messages {
        namespace: match details.namespace.as_str() {
            "" => "Enter a namespace, such as com.example.",
            "w" => "\u{201c}w\u{201d} is reserved. Choose a different namespace.",
            text if !is_valid_name(text) => "Use only letters, digits, dots, hyphens and underscores.",
            text if text.len() > MAX_NAME_CHARS => "Use at most 100 characters.",
            _ => "",
        },
        name: match details.name.chars().count() {
            0 => "Enter a name.",
            1..=MAX_NAME_CHARS => "",
            _ => "Use at most 100 characters.",
        },
        store_url: match details.store_url.as_str() {
            "" => "",
            text if !is_web_address(text) => "Enter a web address, such as https://example.com.",
            text if text.chars().count() > MAX_URL_CHARS => "Use at most 500 characters.",
            _ => "",
        },
    };
    if errors.is_empty() { Ok(details) } else { Err(errors) }
}

/// Addresses are often copied or typed without the scheme.
fn with_scheme(text: &str) -> String {
    let host = text.split(['/', '?', '#']).next().unwrap_or_default();
    let is_host = host.contains('.')
        && !host.starts_with('.')
        && host
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b".-".contains(&byte));
    if is_host {
        format!("https://{text}")
    } else {
        text.to_owned()
    }
}

/// Other schemes, such as javascript:, would be dangerous in a link.
fn is_web_address(text: &str) -> bool {
    let rest = text.strip_prefix("https://").or_else(|| text.strip_prefix("http://"));
    rest.is_some_and(|rest| !rest.is_empty() && !rest.starts_with(['/', '?', '#']))
        && !text.contains(char::is_whitespace)
}

/// What is allowed, but maybe not intended.
fn hints(form: &AppDetails, id: &str, apps: &[RegisteredApp]) -> Messages {
    let is_same = |app: &RegisteredApp| {
        app.id != id
            && app.namespace == form.namespace.trim()
            && app.name.to_lowercase() == form.name.trim().to_lowercase()
    };
    let store_url = with_scheme(form.store_url.trim());
    Messages {
        namespace: "",
        name: if apps.iter().any(is_same) {
            "There is already an app with this name in the namespace. You can still use it."
        } else {
            ""
        },
        store_url: if is_web_address(&store_url) && StoreApp::from_url(&store_url).is_none() {
            "The link will work, but there will be no icon: that needs the page of an app in the App Store or Google Play."
        } else {
            ""
        },
    }
}

#[derive(Deserialize, Default)]
#[serde(default)]
pub struct Existing {
    /// The app that is edited, or empty for a new one.
    id: String,
}

#[derive(Serialize)]
struct Answer {
    errors: Messages,
    hints: Messages,
    /// With its scheme.
    store_url: String,
}

pub async fn check(
    State(app): State<App>,
    Query(existing): Query<Existing>,
    Query(form): Query<AppDetails>,
) -> Response {
    match app.read(|database| database.apps()).await {
        Ok(apps) => Json(Answer {
            errors: checked(&form).err().unwrap_or_default(),
            hints: hints(&form, &existing.id, &apps),
            store_url: with_scheme(form.store_url.trim()),
        })
        .into_response(),
        Err(error) => {
            eprintln!("Checking the details failed: {error}");
            StatusCode::INTERNAL_SERVER_ERROR.into_response()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn addresses_get_a_scheme() {
        for (text, expected) in [
            ("apps.apple.com/us/app/id1", "https://apps.apple.com/us/app/id1"),
            (
                "play.google.com/store/apps/details?id=a:b",
                "https://play.google.com/store/apps/details?id=a:b",
            ),
            ("http://example.com", "http://example.com"),
            ("javascript:alert(1.5)", "javascript:alert(1.5)"),
            ("something", "something"),
            ("two words.com", "two words.com"),
            ("", ""),
        ] {
            assert_eq!(with_scheme(text), expected);
        }
    }
}
