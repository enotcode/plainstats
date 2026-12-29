//! Lightweight self-hosted analytics that accepts events from TelemetryDeck SDKs.

pub mod app_form;
pub mod appearance;
pub mod apps;
pub mod assets;
pub mod backups;
pub mod config;
pub mod db;
pub mod errors;
pub mod event;
pub mod event_page;
pub mod events;
pub mod funnels;
pub mod health;
pub mod highlights;
pub mod icons;
pub mod ingest;
pub mod limit;
pub mod login;
pub mod mcp;
pub mod notifications;
pub mod overview;
pub mod remember;
pub mod retention;
pub mod segments;
pub mod selection;
pub mod updates;
pub mod volume;
pub mod web;

use std::{
    sync::{Arc, Mutex},
    time::Duration,
};

use axum::{
    Router,
    extract::DefaultBodyLimit,
    http::{Method, header},
    middleware,
    response::Redirect,
    routing::{get, post},
};
use tower_http::cors::{Any, CorsLayer};

pub use config::Config;
use db::{Database, Snapshot};
use limit::Limiter;
use tokio::sync::Semaphore;

/// A usual batch is around 200 KB. After a long time without a connection, the Kotlin SDK sends up to
/// 10,000 events at once, which are around 25 MB.
const MAX_BODY_BYTES: usize = 32 * 1024 * 1024;

/// How many batches are read into the memory at the same time if they are large. The others are sent again later.
const MAX_LARGE_BATCHES: usize = 4;

/// How many bytes all small batches together may have that are received or wait at the same time.
/// Not their number: a few slow devices would block all others.
const MAX_SMALL_BATCH_BYTES: usize = 64 * 1024 * 1024;

/// How many batches are parsed and stored at the same time. The others wait.
const MAX_BATCHES: usize = 2;

/// How many pages can read the database at the same time. The others wait.
const MAX_READERS: usize = 4;

/// How many of them can be slow, so there is always room for the other pages.
const MAX_SLOW_READERS: usize = 2;

/// How many wrong passwords, or tokens of agents, one address may try at once, and how long until it may try one more.
const MAX_WRONG_PASSWORDS: u32 = 10;
const WRONG_PASSWORD_INTERVAL: Duration = Duration::from_secs(60);

#[derive(Clone)]
pub struct App {
    config: Arc<Config>,
    database: Arc<Mutex<Database>>,
    readers: Arc<Semaphore>,
    slow_readers: Arc<Semaphore>,
    large_batches: Arc<Semaphore>,
    /// With a permit for each byte.
    small_batches: Arc<Semaphore>,
    batches: Arc<Semaphore>,
    /// Batches of events per address, or `None` without a limit.
    ingest_limit: Option<Arc<Limiter>>,
    login_limit: Arc<Limiter>,
    /// On its own, so an agent with an old token does not keep its owner from logging in.
    mcp_limit: Arc<Limiter>,
    /// Until the page has shown it.
    new_mcp_token: Arc<Mutex<Option<mcp::settings::NewToken>>>,
    /// Held while an icon is fetched.
    icons: Arc<tokio::sync::Mutex<()>>,
    notifications: Arc<tokio::sync::Mutex<()>>,
    notification_drafts: Arc<Mutex<notifications::Drafts>>,
    backups: Arc<Mutex<backups::Progress>>,
}

impl App {
    /// Opens the database, or creates it.
    pub fn new(config: Config) -> rusqlite::Result<Self> {
        let database = Database::open(&config.database)?;
        let ingest_limit = (config.rate_limit > 0).then(|| {
            let interval = Duration::from_secs(60) / config.rate_limit;
            Arc::new(Limiter::new(config.rate_limit, interval))
        });
        Ok(Self {
            config: Arc::new(config),
            database: Arc::new(Mutex::new(database)),
            readers: Arc::new(Semaphore::new(MAX_READERS)),
            slow_readers: Arc::new(Semaphore::new(MAX_SLOW_READERS)),
            large_batches: Arc::new(Semaphore::new(MAX_LARGE_BATCHES)),
            small_batches: Arc::new(Semaphore::new(MAX_SMALL_BATCH_BYTES)),
            batches: Arc::new(Semaphore::new(MAX_BATCHES)),
            ingest_limit,
            login_limit: Arc::new(Limiter::new(MAX_WRONG_PASSWORDS, WRONG_PASSWORD_INTERVAL)),
            mcp_limit: Arc::new(Limiter::new(MAX_WRONG_PASSWORDS, WRONG_PASSWORD_INTERVAL)),
            new_mcp_token: Arc::default(),
            icons: Arc::default(),
            notifications: Arc::default(),
            notification_drafts: Arc::default(),
            backups: Arc::default(),
        })
    }

    /// Reads from the database, while others can write to it.
    async fn read<T: Send + 'static>(
        &self,
        run: impl FnOnce(&Snapshot) -> rusqlite::Result<T> + Send + 'static,
    ) -> Result<T, String> {
        let permit = self.readers.clone().acquire_owned().await;
        let permit = permit.map_err(|error| error.to_string())?;
        let config = self.config.clone();
        blocking(move || {
            // Held until the query ends, even if the browser does not wait for it.
            let _permit = permit;
            db::read(&config.database, run)
        })
        .await
    }

    /// The same for queries that can take seconds. If the browser leaves the page while they wait, they never start.
    async fn read_slowly<T: Send + 'static>(
        &self,
        run: impl FnOnce(&Snapshot) -> rusqlite::Result<T> + Send + 'static,
    ) -> Result<T, String> {
        let permit = self.slow_readers.clone().acquire_owned().await;
        let permit = permit.map_err(|error| error.to_string())?;
        self.read(move |database| {
            let _permit = permit;
            run(database)
        })
        .await
    }

    /// Changes the database, one after the other.
    async fn write<T: Send + 'static>(
        &self,
        run: impl FnOnce(&mut Database) -> rusqlite::Result<T> + Send + 'static,
    ) -> Result<T, String> {
        let database = self.database.clone();
        blocking(move || {
            // A panic during an earlier query rolls its transaction back, so the connection is usable.
            let mut database = database.lock().unwrap_or_else(|error| error.into_inner());
            run(&mut database)
        })
        .await
    }
}

/// Runs a query on a thread where blocking is allowed.
async fn blocking<T: Send + 'static>(run: impl FnOnce() -> rusqlite::Result<T> + Send + 'static) -> Result<T, String> {
    blocking_result(|| run().map_err(|error| error.to_string())).await
}

async fn blocking_result<T: Send + 'static>(
    run: impl FnOnce() -> Result<T, String> + Send + 'static,
) -> Result<T, String> {
    tokio::task::spawn_blocking(run)
        .await
        .map_err(|error| error.to_string())?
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

    let agents = Router::new().route(
        "/mcp",
        post(mcp::handle)
            .layer(DefaultBodyLimit::max(mcp::MAX_BODY_BYTES))
            .layer(middleware::from_fn_with_state(app.clone(), mcp::protect)),
    );

    let filtered = Router::new()
        .route("/", get(overview::page))
        .route("/events", get(events::page))
        .route("/event", get(event_page::page))
        .route("/funnels", get(funnels::page))
        .route("/errors", get(errors::page))
        .route("/retention", get(retention::page))
        .route("/live", get(web::live))
        // Not for addresses that do not exist.
        .route_layer(middleware::from_fn_with_state(app.clone(), remember::filters));

    let filtered = if app.config.notifications {
        filtered.route("/notifications", get(notifications::page).post(notifications::update))
    } else {
        filtered
    };
    let dashboard = filtered
        .route("/breakdown", get(event_page::breakdown))
        .route("/errors/list", get(errors::list))
        .route("/highlights", get(highlights::show))
        .route("/segments", get(segments::show))
        .route("/rows", get(web::rows))
        .route("/apps", get(apps::list).post(apps::create))
        .route("/apps/check", get(app_form::check))
        .route("/apps/{id}", get(apps::show).post(apps::update))
        .route("/apps/{id}/icon", get(icons::icon))
        .route("/apps/{id}/delete", post(apps::delete))
        // The first section. The others have their own addresses too, so links to them keep working.
        .route("/settings", get(async || Redirect::to("/backups")))
        .route("/settings/mcp", get(mcp::settings::page).post(mcp::settings::update))
        .route("/appearance", get(appearance::page).post(appearance::update))
        .route("/backups", get(backups::page).post(backups::create_now))
        .route("/backups/list", get(backups::list_only))
        .route("/backups/settings", post(backups::update))
        .route(
            "/backups/upload",
            // Limited by the space on the disk.
            post(backups::upload).layer(DefaultBodyLimit::disable()),
        )
        .route("/backups/{name}", get(backups::download))
        .route("/backups/{name}/check", post(backups::check))
        .route("/backups/{name}/restore", post(backups::restore))
        .route("/backups/{name}/delete", post(backups::delete))
        .fallback(web::no_such_page)
        .layer(middleware::from_fn_with_state(app.clone(), login::protect))
        .route("/appearance/color", get(appearance::color))
        .route("/health", get(health::show))
        .route("/login", get(login::show).post(login::log_in))
        .route("/logout", post(login::log_out))
        // The login needs them too, and they are not secret.
        .route("/assets/{name}", get(assets::asset))
        .layer(middleware::from_fn(web::guard));

    ingest.merge(agents).merge(dashboard).with_state(app)
}

#[cfg(test)]
mod tests {
    use std::{sync::mpsc, time::Duration};

    use super::*;

    #[tokio::test]
    async fn small_batches_are_rejected_when_capacity_is_full() {
        use axum::{
            body::Body,
            http::{Request, StatusCode, header},
        };
        use tower::ServiceExt;

        let path = std::env::temp_dir().join(format!("plainstats-batches-{}.db", std::process::id()));
        let app = App::new(Config {
            address: String::new(),
            database: path.to_str().unwrap().into(),
            user: "me".into(),
            password: "secret".into(),
            rate_limit: 0,
            notifications: false,
            update_check: false,
        })
        .unwrap();
        let all = MAX_SMALL_BATCH_BYTES as u32;
        let permits = app.small_batches.acquire_many(all).await.unwrap();
        let request = || {
            Request::post("/v3/com.example/")
                .header(header::CONTENT_LENGTH, "2")
                .body(Body::from("[]"))
                .unwrap()
        };
        let response = router(app.clone()).oneshot(request()).await.unwrap();
        assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(response.headers()[header::RETRY_AFTER], "5");
        drop(permits);
        let response = router(app.clone()).oneshot(request()).await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        drop(app);
        for suffix in ["", "-wal", "-shm"] {
            let _ = std::fs::remove_file(format!("{}{suffix}", path.display()));
        }
    }

    #[tokio::test]
    async fn slow_queries_leave_room_for_other_pages() {
        let path = std::env::temp_dir().join(format!("plainstats-room-{}.db", std::process::id()));
        let path = path.to_str().unwrap().to_owned();
        let app = App::new(Config {
            address: String::new(),
            database: path.clone(),
            user: "me".into(),
            password: "secret".into(),
            rate_limit: 0,
            notifications: false,
            update_check: false,
        })
        .unwrap();

        let (started, mut is_started) = tokio::sync::mpsc::unbounded_channel();
        let mut finish = Vec::new();
        let mut tasks = Vec::new();
        // As if someone switches the period again and again.
        for _ in 0..MAX_READERS * 2 {
            let (sender, is_finished) = mpsc::channel::<()>();
            finish.push(sender);
            let (app, started) = (app.clone(), started.clone());
            tasks.push(tokio::spawn(async move {
                app.read_slowly(move |_| {
                    started.send(()).unwrap();
                    let _ = is_finished.recv();
                    Ok(())
                })
                .await
            }));
        }
        for _ in 0..MAX_SLOW_READERS {
            is_started.recv().await.unwrap();
        }
        let other = app.read(|database| Ok(database.apps()?.len()));
        let other = tokio::time::timeout(Duration::from_secs(10), other).await;

        // The browser has left all these pages.
        tasks.iter().for_each(|task| task.abort());
        for task in tasks {
            let _ = task.await;
        }
        drop(finish);
        let next = tokio::time::timeout(Duration::from_secs(10), app.read_slowly(|_| Ok(()))).await;
        let has_started_more = is_started.try_recv().is_ok();
        drop(app);
        for suffix in ["", "-wal", "-shm"] {
            let _ = std::fs::remove_file(format!("{path}{suffix}"));
        }
        assert_eq!(other, Ok(Ok(0)), "other pages do not wait");
        assert_eq!(next, Ok(Ok(())), "their places are free again");
        assert!(!has_started_more, "those that waited never start");
    }

    #[tokio::test]
    async fn slow_page_blocks_nobody() {
        let path = std::env::temp_dir().join(format!("plainstats-slow-{}.db", std::process::id()));
        let path = path.to_str().unwrap().to_owned();
        let app = App::new(Config {
            address: String::new(),
            database: path.clone(),
            user: "me".into(),
            password: "secret".into(),
            rate_limit: 0,
            notifications: false,
            update_check: false,
        })
        .unwrap();

        let (started, is_started) = tokio::sync::oneshot::channel();
        let (finish, is_finished) = mpsc::channel::<()>();
        let slow = app.clone();
        let slow = tokio::spawn(async move {
            slow.read(move |database| {
                let before = database.apps()?.len();
                started.send(()).unwrap();
                let _ = is_finished.recv();
                Ok((before, database.apps()?.len()))
            })
            .await
        });
        is_started.await.unwrap();

        let others = async {
            app.write(|database| database.add_app("ABC", &db::AppDetails::default()))
                .await
                .unwrap();
            app.read(|database| Ok(database.apps()?.len())).await.unwrap()
        };
        let others = tokio::time::timeout(Duration::from_secs(10), others).await;
        drop(finish);
        let slow = slow.await.unwrap().unwrap();
        drop(app);
        for suffix in ["", "-wal", "-shm"] {
            let _ = std::fs::remove_file(format!("{path}{suffix}"));
        }
        assert_eq!(others, Ok(1), "a new page sees the app");
        assert_eq!(slow, (0, 0), "the slow one does not change while it is read");
    }
}
