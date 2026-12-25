//! Copies of the database next to it, made on a schedule or by hand.

use std::{
    fs, io,
    path::{Path as FilePath, PathBuf},
    sync::MutexGuard,
    time::{Duration, Instant},
};

use askama::Template;
use axum::{
    Form,
    extract::{Path, Query, Request, State},
    http::{HeaderValue, StatusCode, header},
    response::{IntoResponse, Redirect, Response},
};
use serde::Deserialize;
use time::{OffsetDateTime, PrimitiveDateTime, format_description::BorrowedFormatItem, macros::format_description};
use tower_http::services::ServeFile;

use crate::{
    App, blocking_result,
    db::{self, DAY},
    web::{self, now, respond},
};

/// In days, with 0 for never.
const SCHEDULES: [(i64, &str); 4] = [
    (1, "every day"),
    (7, "every week"),
    (30, "every 30 days"),
    (0, "only by hand"),
];
const DEFAULT_SCHEDULE: i64 = 1;
/// How many copies to keep.
const KEEP: [usize; 5] = [1, 3, 7, 14, 30];
const DEFAULT_KEEP: usize = 7;

const CHECK_EVERY: Duration = Duration::from_secs(60);
const RETRY_AFTER: Duration = Duration::from_secs(60 * 60);

const NAME_TIME: &[BorrowedFormatItem] = format_description!("[year]-[month]-[day]-[hour][minute][second]");
const UNFINISHED: &str = ".unfinished";

/// What is known until the server stops. Everything else is read from the directory.
#[derive(Default)]
pub struct Progress {
    is_running: bool,
    /// Why the last one failed, and when.
    failure: Option<(String, Instant)>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Settings {
    schedule: i64,
    keep: usize,
}

#[derive(Clone, Debug, PartialEq)]
struct Backup {
    /// Milliseconds since 1970.
    time: i64,
    is_manual: bool,
}

impl Backup {
    fn name(&self) -> String {
        let time = OffsetDateTime::from_unix_timestamp(self.time / 1000).unwrap_or(OffsetDateTime::UNIX_EPOCH);
        let time = time.format(NAME_TIME).unwrap_or_default();
        let kind = if self.is_manual { "-manual" } else { "" };
        format!("plainstats-{time}{kind}.db")
    }

    /// `None` for all files that are not backups. They are never listed, sent or deleted.
    fn from_name(name: &str) -> Option<Self> {
        let rest = name.strip_prefix("plainstats-")?.strip_suffix(".db")?;
        let (time, is_manual) = match rest.strip_suffix("-manual") {
            Some(time) => (time, true),
            None => (rest, false),
        };
        let time = PrimitiveDateTime::parse(time, NAME_TIME).ok()?;
        let backup = Self {
            time: time.assume_utc().unix_timestamp() * 1000,
            is_manual,
        };
        (backup.name() == name).then_some(backup)
    }
}

fn directory(database: &str) -> PathBuf {
    FilePath::new(database).with_file_name("backups")
}

/// The newest first, with their sizes in bytes.
fn list(directory: &FilePath) -> io::Result<Vec<(Backup, u64)>> {
    let files = match fs::read_dir(directory) {
        Ok(files) => files,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error),
    };
    let mut backups = Vec::new();
    for file in files {
        let file = file?;
        if let Some(backup) = file.file_name().to_str().and_then(Backup::from_name) {
            match file.metadata() {
                Ok(metadata) => backups.push((backup, metadata.len())),
                // Deleted in the meantime.
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                Err(error) => return Err(error),
            }
        }
    }
    backups.sort_by_key(|(backup, _)| std::cmp::Reverse(backup.time));
    Ok(backups)
}

/// Deletes what is left behind if the server was stopped during a backup. Must not run during one.
fn remove_unfinished(directory: &FilePath) -> io::Result<()> {
    let files = match fs::read_dir(directory) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        files => files?,
    };
    for file in files {
        let file = file?;
        let name = file.file_name();
        // SQLite writes a journal next to it.
        let name = name.to_str().map(|name| name.strip_suffix("-journal").unwrap_or(name));
        let name = name.and_then(|name| name.strip_suffix(UNFINISHED));
        if name.and_then(Backup::from_name).is_some() {
            fs::remove_file(file.path())?;
        }
    }
    Ok(())
}

/// Someone else may have deleted it already.
fn remove(directory: &FilePath, backup: &Backup) -> io::Result<()> {
    match fs::remove_file(directory.join(backup.name())) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        result => result,
    }
}

/// Deletes all but the newest ones, for each kind: manual ones do not replace those of the schedule.
fn remove_old(directory: &FilePath, keep: usize, now: i64) -> io::Result<()> {
    let mut backups = list(directory)?;
    // The clock was wrong when those from the future were made. They must not replace the others.
    backups.sort_by_key(|(backup, _)| backup.time > now);
    for is_manual in [true, false] {
        let same_kind = backups.iter().filter(|(backup, _)| backup.is_manual == is_manual);
        for (old, _) in same_kind.skip(keep) {
            remove(directory, old)?;
        }
    }
    Ok(())
}

/// Makes a backup, and deletes those that are too many.
fn create(database: &str, backup: &Backup, keep: usize) -> Result<(), String> {
    let directory = directory(database);
    let failed = |error: io::Error| format!("{}: {error}", directory.display());
    fs::create_dir_all(&directory).map_err(failed)?;
    remove_unfinished(&directory).map_err(failed)?;
    // Fewer may be kept than before. On a full disk, this makes room for the new one.
    remove_old(&directory, keep, backup.time).map_err(failed)?;

    let size = |path: &str| fs::metadata(path).map_or(0, |file| file.len());
    let needed = size(database) + size(&format!("{database}-wal"));
    let disk = rustix::fs::statvfs(&directory).map_err(|error| failed(error.into()))?;
    // As much again stays free: with a full disk, no events could be stored.
    if disk.f_bavail * disk.f_frsize < needed * 2 {
        return Err(format!(
            "there is not enough space on the disk. A backup needs {}, and the same again has to stay free. \
             Keep fewer backups or make the disk larger, then press the button.",
            format_size(needed)
        ));
    }
    let target = directory.join(backup.name());
    let target = target.to_str().ok_or("the path of the database is not valid text")?;
    db::back_up(database, target).map_err(|error| error.to_string())?;
    remove_old(&directory, keep, backup.time).map_err(failed)
}

/// When the next one is made, or `None` if there is no schedule.
fn next(settings: Settings, backups: &[(Backup, u64)], retry_in: Duration, now: i64) -> Option<i64> {
    if settings.schedule == 0 {
        return None;
    }
    // Without those from the future: the clock was wrong when they were made.
    let last = backups
        .iter()
        .find(|(backup, _)| !backup.is_manual && backup.time <= now);
    let next = last.map_or(now, |(backup, _)| backup.time + settings.schedule * DAY);
    Some(next.max(now + retry_in.as_millis() as i64))
}

fn progress(app: &App) -> MutexGuard<'_, Progress> {
    app.backups.lock().unwrap_or_else(|error| error.into_inner())
}

async fn settings(app: &App) -> Result<Settings, String> {
    let (schedule, keep) = app
        .read(|database| Ok((database.setting("backup_schedule")?, database.setting("backup_keep")?)))
        .await?;
    Ok(Settings {
        schedule: schedule.and_then(|days| days.parse().ok()).unwrap_or(DEFAULT_SCHEDULE),
        keep: keep.and_then(|keep| keep.parse().ok()).unwrap_or(DEFAULT_KEEP),
    })
}

async fn listed(app: &App) -> Result<Vec<(Backup, u64)>, String> {
    let directory = directory(&app.config.database);
    blocking_result(move || list(&directory).map_err(|error| format!("{}: {error}", directory.display()))).await
}

/// Only one at a time. Does nothing if one is being made.
async fn run(app: App, is_manual: bool) {
    {
        let mut progress = progress(&app);
        if progress.is_running {
            return;
        }
        progress.is_running = true;
    }
    let result = match settings(&app).await {
        Ok(settings) => {
            let config = app.config.clone();
            let backup = Backup { time: now(), is_manual };
            blocking_result(move || create(&config.database, &backup, settings.keep)).await
        }
        Err(error) => Err(error),
    };
    if let Err(error) = &result {
        eprintln!("The backup failed: {error}");
    }
    let mut progress = progress(&app);
    progress.is_running = false;
    progress.failure = result.err().map(|error| (error, Instant::now()));
}

/// Removes interrupted copies before the server accepts backup requests.
pub async fn clean_up(app: &App) {
    let place = directory(&app.config.database);
    if let Err(error) = blocking_result(move || remove_unfinished(&place).map_err(|error| error.to_string())).await {
        eprintln!("Deleting an unfinished backup failed: {error}");
    }
}

/// Makes the backups that are due, as long as the server runs.
pub async fn keep_schedule(app: App) {
    let mut interval = tokio::time::interval(CHECK_EVERY);
    loop {
        interval.tick().await;
        let retry_in = progress(&app)
            .failure
            .as_ref()
            .map_or(Duration::ZERO, |(_, time)| RETRY_AFTER.saturating_sub(time.elapsed()));
        match (settings(&app).await, listed(&app).await) {
            (Ok(settings), Ok(backups)) => {
                if next(settings, &backups, retry_in, now()).is_some_and(|next| next <= now()) {
                    run(app.clone(), false).await;
                }
            }
            (Err(error), _) | (_, Err(error)) => eprintln!("Checking for backups failed: {error}"),
        }
    }
}

#[derive(Clone)]
struct BackupView {
    name: String,
    time: String,
    is_manual: bool,
    size: String,
}

#[derive(Template)]
#[template(path = "backups_list.html")]
struct ListPart {
    is_running: bool,
    error: String,
    /// Empty if there is no schedule.
    next: String,
    total: String,
    rows: Vec<BackupView>,
}

#[derive(Template)]
#[template(path = "backups.html")]
struct BackupsPage {
    settings: Settings,
    list: ListPart,
    /// The one to confirm the deletion of.
    deleting: Option<BackupView>,
}

impl BackupsPage {
    fn schedule(&self) -> &str {
        let selected = SCHEDULES.iter().find(|(days, _)| *days == self.settings.schedule);
        selected.map_or("", |(_, label)| label)
    }
}

async fn list_part(app: &App, settings: Settings) -> Result<ListPart, String> {
    let (is_running, failure) = {
        let progress = progress(app);
        (progress.is_running, progress.failure.clone())
    };
    let backups = listed(app).await?;
    let retry_in = failure
        .as_ref()
        .map_or(Duration::ZERO, |(_, time)| RETRY_AFTER.saturating_sub(time.elapsed()));
    let next = next(settings, &backups, retry_in, now());
    Ok(ListPart {
        is_running,
        error: failure.map(|(error, _)| error).unwrap_or_default(),
        next: match next {
            Some(next) if next <= now() => "within a minute".into(),
            Some(next) => format!("on {} UTC", format_time(next)),
            None => String::new(),
        },
        total: format_size(backups.iter().map(|(_, size)| size).sum()),
        rows: backups
            .into_iter()
            .map(|(backup, size)| BackupView {
                name: backup.name(),
                time: format_time(backup.time),
                is_manual: backup.is_manual,
                size: format_size(size),
            })
            .collect(),
    })
}

#[derive(Deserialize, Default)]
#[serde(default)]
pub struct Parameters {
    delete: String,
}

pub async fn page(State(app): State<App>, Query(parameters): Query<Parameters>) -> Response {
    let page = async {
        let settings = settings(&app).await?;
        let list = list_part(&app, settings).await?;
        let deleting = list.rows.iter().find(|row| row.name == parameters.delete).cloned();
        Ok(BackupsPage {
            settings,
            list,
            deleting,
        })
    };
    respond(page.await)
}

/// The part of the page that changes while a backup is made.
pub async fn list_only(State(app): State<App>) -> Response {
    let list = async { list_part(&app, settings(&app).await?).await };
    respond(list.await)
}

/// Does not wait for the backup: with a large database, it takes longer than browsers and proxies wait.
pub async fn create_now(State(app): State<App>) -> Response {
    let running = tokio::spawn(run(app, true));
    // A small one is ready when the page is shown.
    let _ = tokio::time::timeout(Duration::from_millis(500), running).await;
    Redirect::to("/backups").into_response()
}

/// Only what is changed.
#[derive(Deserialize)]
pub struct Changes {
    schedule: Option<i64>,
    keep: Option<usize>,
}

pub async fn update(State(app): State<App>, Form(changes): Form<Changes>) -> Response {
    let is_valid = changes
        .schedule
        .is_none_or(|days| SCHEDULES.iter().any(|(schedule, _)| *schedule == days))
        && changes.keep.is_none_or(|keep| KEEP.contains(&keep));
    if !is_valid {
        return (StatusCode::UNPROCESSABLE_ENTITY, "There is no such choice").into_response();
    }
    let result = app
        .write(move |database| {
            if let Some(schedule) = changes.schedule {
                database.save_setting("backup_schedule", &schedule.to_string())?;
            }
            if let Some(keep) = changes.keep {
                database.save_setting("backup_keep", &keep.to_string())?;
            }
            Ok(())
        })
        .await;
    match result {
        Ok(()) => Redirect::to("/backups").into_response(),
        Err(error) => {
            eprintln!("Changing the backups failed: {error}");
            StatusCode::INTERNAL_SERVER_ERROR.into_response()
        }
    }
}

pub async fn delete(State(app): State<App>, Path(name): Path<String>) -> Response {
    // Checked, so the path cannot lead to other files.
    let Some(backup) = Backup::from_name(&name) else {
        return not_found();
    };
    let directory = directory(&app.config.database);
    let result = blocking_result(move || remove(&directory, &backup).map_err(|error| error.to_string())).await;
    match result {
        Ok(()) => Redirect::to("/backups").into_response(),
        Err(error) => {
            eprintln!("Deleting the backup {name} failed: {error}");
            StatusCode::INTERNAL_SERVER_ERROR.into_response()
        }
    }
}

fn not_found() -> Response {
    web::not_found("This backup does not exist", "/backups", "Show all backups")
}

pub async fn download(State(app): State<App>, Path(name): Path<String>, request: Request) -> Response {
    // Checked, so the path cannot lead to other files.
    let Some(backup) = Backup::from_name(&name) else {
        return not_found();
    };
    let path = directory(&app.config.database).join(backup.name());
    let Ok(response) = ServeFile::new(path).try_call(request).await else {
        return not_found();
    };
    if response.status() == StatusCode::NOT_FOUND {
        return not_found();
    }
    let mut response = response.into_response();
    let headers = response.headers_mut();
    if let Ok(value) = HeaderValue::from_str(&format!("attachment; filename=\"{name}\"")) {
        headers.insert(header::CONTENT_DISPOSITION, value);
    }
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

/// In UTC.
fn format_time(time: i64) -> String {
    let format = format_description!("[month repr:short] [day padding:none], [year], [hour]:[minute]");
    OffsetDateTime::from_unix_timestamp(time / 1000)
        .ok()
        .and_then(|time| time.format(&format).ok())
        .unwrap_or_default()
}

fn format_size(bytes: u64) -> String {
    let kilobytes = bytes as f64 / 1000.0;
    match kilobytes {
        ..1000.0 => format!("{} KB", kilobytes.ceil()),
        ..1_000_000.0 => format!("{:.1} MB", kilobytes / 1000.0),
        _ => format!("{:.1} GB", kilobytes / 1_000_000.0),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const DAILY: Settings = Settings { schedule: 1, keep: 2 };

    fn backup(time: i64, is_manual: bool) -> Backup {
        Backup { time, is_manual }
    }

    #[test]
    fn names_are_recognized() {
        let time = 1_798_081_445_000;
        for (backup, name) in [
            (backup(time, false), "plainstats-2026-12-24-030405.db"),
            (backup(time, true), "plainstats-2026-12-24-030405-manual.db"),
        ] {
            assert_eq!(backup.name(), name);
            assert_eq!(Backup::from_name(name), Some(backup));
        }
        for name in [
            "plainstats.db",
            "plainstats-2026-12-24-030405.db.unfinished",
            "plainstats-2026-13-24-030405.db",
            "../plainstats-2026-12-24-030405.db",
            "plainstats-notes.db",
        ] {
            assert_eq!(Backup::from_name(name), None, "{name}");
        }
    }

    #[test]
    fn next_backup_follows_the_schedule() {
        let now = 100 * DAY;
        let list = |backups: &[Backup]| -> Vec<_> { backups.iter().map(|backup| (backup.clone(), 0)).collect() };
        assert_eq!(
            next(DAILY, &[], Duration::ZERO, now),
            Some(now),
            "the first one is made at once"
        );
        let backups = list(&[backup(now - 5, true), backup(now - 10, false), backup(now - DAY, false)]);
        assert_eq!(
            next(DAILY, &backups, Duration::ZERO, now),
            Some(now - 10 + DAY),
            "manual ones do not count"
        );
        assert_eq!(next(DAILY, &[], RETRY_AFTER, now), Some(now + 60 * 60 * 1000));
        let wrong_clock = list(&[backup(now + 90 * DAY, false), backup(now - DAY, false)]);
        assert_eq!(
            next(DAILY, &wrong_clock, Duration::ZERO, now),
            Some(now),
            "it does not stop"
        );
        let never = Settings { schedule: 0, ..DAILY };
        assert_eq!(next(never, &backups, Duration::ZERO, now), None);
    }

    /// A directory for a database and its backups.
    fn new_place(name: &str) -> (PathBuf, String) {
        let place = std::env::temp_dir().join(format!("plainstats-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&place);
        fs::create_dir_all(place.join("backups")).unwrap();
        let database = place.join("plainstats.db").to_str().unwrap().to_owned();
        (place, database)
    }

    fn write(place: &FilePath, backups: &[Backup]) {
        for backup in backups {
            fs::write(place.join("backups").join(backup.name()), "").unwrap();
        }
    }

    fn left(place: &FilePath) -> Vec<Backup> {
        let left = list(&place.join("backups")).unwrap();
        left.into_iter().map(|(backup, _)| backup).collect()
    }

    #[tokio::test]
    async fn startup_cleanup_finishes_before_a_manual_backup() {
        let (place, database) = new_place("startup-cleanup");
        let old = backup(DAY, true).name();
        let unfinished = place.join("backups").join(format!("{old}{UNFINISHED}"));
        let journal = place.join("backups").join(format!("{old}{UNFINISHED}-journal"));
        fs::write(&unfinished, "interrupted").unwrap();
        fs::write(&journal, "journal").unwrap();
        let app = App::new(crate::Config {
            address: String::new(),
            database,
            user: "me".into(),
            password: "secret".into(),
            rate_limit: 0,
        })
        .unwrap();

        clean_up(&app).await;
        assert!(!unfinished.exists());
        assert!(!journal.exists());
        run(app.clone(), true).await;
        assert!(progress(&app).failure.is_none());
        assert_eq!(left(&place).len(), 1);
        drop(app);
        fs::remove_dir_all(place).unwrap();
    }

    #[test]
    fn full_disk_does_not_keep_too_many() {
        let (place, database) = new_place("full");
        // Takes no space, but no disk is large enough for its backup.
        fs::File::create(&database).unwrap().set_len(1 << 42).unwrap();
        let day = |day: i64| backup(day * DAY, false);
        write(&place, &[day(1), day(2), day(3), day(4), backup(DAY, true)]);
        let result = create(&database, &day(5), 2);
        let left = left(&place);
        fs::remove_dir_all(&place).unwrap();
        assert!(result.unwrap_err().contains("not enough space"));
        assert_eq!(left, [day(4), day(3), backup(DAY, true)]);
    }

    #[test]
    fn backups_from_the_future_do_not_replace_new_ones() {
        let (place, database) = new_place("future");
        let _open = db::Database::open(&database).unwrap();
        let day = |day: i64| backup(day * DAY, false);
        write(&place, &[day(4), day(900), day(901)]);
        create(&database, &day(5), 3).unwrap();
        let first = left(&place);
        create(&database, &day(6), 1).unwrap();
        let second = left(&place);
        fs::remove_dir_all(&place).unwrap();
        assert_eq!(first, [day(901), day(5), day(4)]);
        assert_eq!(second, [day(6)]);
    }

    #[test]
    fn only_old_backups_of_the_same_kind_are_deleted() {
        let (place, database) = new_place("old");
        let _open = db::Database::open(&database).unwrap();
        fs::write(place.join("backups/notes.db"), "mine").unwrap();
        for suffix in [UNFINISHED, ".unfinished-journal"] {
            fs::write(place.join("backups").join(backup(DAY, false).name() + suffix), "").unwrap();
        }

        create(&database, &backup(DAY, true), 2).unwrap();
        for day in 1..=4 {
            create(&database, &backup(day * DAY, false), 2).unwrap();
        }
        let left = left(&place);
        let files = fs::read_dir(place.join("backups")).unwrap().count();
        fs::remove_dir_all(&place).unwrap();
        assert_eq!(
            left,
            [backup(4 * DAY, false), backup(3 * DAY, false), backup(DAY, true)]
        );
        assert_eq!(files, 4, "other files are kept, unfinished backups are not");
    }

    #[test]
    fn sizes_are_readable() {
        for (bytes, expected) in [
            (1, "1 KB"),
            (131_072, "132 KB"),
            (2_500_000, "2.5 MB"),
            (3_501_000_000, "3.5 GB"),
        ] {
            assert_eq!(format_size(bytes), expected);
        }
    }
}
