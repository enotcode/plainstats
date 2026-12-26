//! The section of the settings where the token for agents is created and revoked.

use askama::Template;
use axum::{
    Form,
    extract::{Query, State},
    http::HeaderMap,
    response::{IntoResponse, Redirect, Response},
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;

use crate::{
    App,
    db::{DAY, MCP_TOKEN},
    overview::day_label,
    web::{base_url, now, respond},
};

const PAGE: &str = "/settings/mcp";

/// Shows what a text is if it is found somewhere, also to programs that search for secrets.
const PREFIX: &str = "plainstats_";

/// What is stored of the token.
#[derive(Serialize, Deserialize)]
struct Token {
    hash: String,
    /// In milliseconds since 1970.
    created_at: i64,
}

#[derive(Template)]
#[template(path = "mcp.html")]
struct Page {
    /// When the token was created, or `None` if there is none.
    created: Option<String>,
    /// Only shown once, by the page that follows the form.
    new_token: Option<String>,
    address: String,
}

impl Page {
    fn command(&self, token: &str) -> String {
        format!(
            "claude mcp add --scope user --transport http plainstats {} --header \"Authorization: Bearer {token}\"",
            self.address
        )
    }
}

/// A token that was just created.
pub struct NewToken {
    /// Only the answer to the form has it, so no other login can see the token.
    key: String,
    token: String,
}

#[derive(Deserialize)]
pub struct Parameters {
    /// The key of the new token to show.
    new: Option<String>,
}

#[derive(Deserialize)]
pub struct Change {
    action: String,
}

async fn load(app: &App) -> Result<Option<Token>, String> {
    let saved = app.read(|database| database.setting(MCP_TOKEN)).await?;
    saved
        .map(|text| serde_json::from_str(&text).map_err(|error| format!("invalid setting {MCP_TOKEN}: {error}")))
        .transpose()
}

pub async fn is_valid(app: &App, token: &str) -> Result<bool, String> {
    let saved = load(app).await?;
    Ok(saved.is_some_and(|saved| saved.hash.as_bytes().ct_eq(hash(token).as_bytes()).into()))
}

/// The token is random and long, so nobody can find it by trying to hash others.
fn hash(token: &str) -> String {
    hex::encode(Sha256::digest(token))
}

pub async fn page(State(app): State<App>, Query(parameters): Query<Parameters>, headers: HeaderMap) -> Response {
    let saved = load(&app).await;
    respond(saved.map(|saved| {
        Page {
            new_token: new_token(&app)
                .take_if(|new| parameters.new.as_ref() == Some(&new.key))
                .map(|new| new.token)
                // It could have been replaced or revoked in the meantime.
                .filter(|token| saved.as_ref().is_some_and(|saved| saved.hash == hash(token))),
            created: saved.map(|token| day_label(token.created_at / DAY)),
            address: format!("{}/mcp", base_url(&headers)),
        }
    }))
}

fn new_token(app: &App) -> std::sync::MutexGuard<'_, Option<NewToken>> {
    app.new_mcp_token.lock().unwrap_or_else(|error| error.into_inner())
}

fn random<const LENGTH: usize>() -> String {
    let mut bytes = [0; LENGTH];
    getrandom::fill(&mut bytes).expect("the system provides random numbers");
    hex::encode(bytes)
}

/// Always answers with a redirect, so loading the page again does not create another token.
pub async fn update(State(app): State<App>, Form(change): Form<Change>) -> Response {
    let mut page = PAGE.to_owned();
    let result = match change.action.as_str() {
        "create" => {
            let token = format!("{PREFIX}{}", random::<32>());
            let saved = serde_json::json!(Token {
                hash: hash(&token),
                created_at: now(),
            });
            let result = app
                .write(move |database| database.save_setting(MCP_TOKEN, &saved.to_string()))
                .await;
            if result.is_ok() {
                let key = random::<16>();
                page = format!("{PAGE}?new={key}");
                *new_token(&app) = Some(NewToken { key, token });
            }
            result
        }
        "revoke" => {
            *new_token(&app) = None;
            app.write(|database| database.delete_setting(MCP_TOKEN)).await
        }
        _ => Ok(()),
    };
    match result {
        Ok(()) => Redirect::to(&page).into_response(),
        Err(error) => respond::<Page>(Err(error)),
    }
}
