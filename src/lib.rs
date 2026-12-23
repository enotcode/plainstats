//! Lightweight self-hosted analytics that accepts events from TelemetryDeck SDKs.

pub mod apps;
pub mod config;
pub mod db;
pub mod event;
pub mod ingest;
pub mod login;
pub mod overview;
pub mod web;

use std::sync::{Arc, Mutex};

use axum::{
    Router,
    extract::DefaultBodyLimit,
    http::{Method, header},
    middleware,
    routing::{get, post},
};
use tower_http::cors::{Any, CorsLayer};

pub use config::Config;
use db::Database;

/// SDKs send up to 100 events of at most 1 MB each, but a usual batch is around 200 KB.
const MAX_BODY_BYTES: usize = 10 * 1024 * 1024;

#[derive(Clone)]
pub struct App {
    config: Arc<Config>,
    database: Arc<Mutex<Database>>,
}

impl App {
    pub fn new(config: Config, database: Database) -> Self {
        Self {
            config: Arc::new(config),
            database: Arc::new(Mutex::new(database)),
        }
    }

    /// Runs a query on a thread where blocking is allowed.
    async fn query<T: Send + 'static>(
        &self,
        run: impl FnOnce(&mut Database) -> rusqlite::Result<T> + Send + 'static,
    ) -> Result<T, String> {
        let database = self.database.clone();
        tokio::task::spawn_blocking(move || {
            // A panic during an earlier query rolls its transaction back, so the connection is usable.
            let mut database = database.lock().unwrap_or_else(|error| error.into_inner());
            run(&mut database)
        })
        .await
        .map_err(|error| error.to_string())?
        .map_err(|error| error.to_string())
    }
}

pub fn router(app: App) -> Router {
    // Games that run in a browser send events from their own origin.
    let cors = CorsLayer::new()
        .allow_origin(Any)
        .allow_methods([Method::POST])
        .allow_headers([header::CONTENT_TYPE]);
    let ingest = Router::new()
        .route("/v3/{namespace}/", post(ingest::events))
        .route("/v3/{namespace}", post(ingest::events))
        .layer(DefaultBodyLimit::max(MAX_BODY_BYTES))
        .layer(cors);

    let dashboard = Router::new()
        .route("/", get(overview::page))
        .route("/live", get(web::live))
        .route("/rows", get(web::rows))
        .route("/apps", get(apps::list).post(apps::create))
        .route("/apps/{id}", get(apps::show).post(apps::update))
        .route("/apps/{id}/delete", post(apps::delete))
        .layer(middleware::from_fn_with_state(app.clone(), login::protect))
        .route("/login", get(login::show).post(login::log_in))
        .route("/logout", post(login::log_out))
        // The login needs them too, and they are not secret.
        .route("/assets/app.css", get(web::css))
        .route("/assets/htmx.js", get(web::htmx))
        .route("/assets/uplot.js", get(web::uplot))
        .route("/assets/apps.js", get(web::apps_js))
        .route("/assets/filters.js", get(web::filters_js))
        .route("/assets/overview.js", get(web::overview_js))
        .route("/assets/theme.js", get(web::theme_js))
        .route("/assets/favicon.svg", get(web::favicon))
        .layer(middleware::from_fn(web::guard));

    ingest.merge(dashboard).with_state(app)
}
