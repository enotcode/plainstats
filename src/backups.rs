//! Copies of the database next to it, made on a schedule or by hand, and how to go back to one.

use std::{
    fs,
    io::{self, Read, Write},
    path::{Path as FilePath, PathBuf},
    sync::MutexGuard,
    time::{Duration, Instant, UNIX_EPOCH},
};

use askama::Template;
use axum::{
    Form,
    extract::{Multipart, Path, Query, Request, State},
    http::{HeaderMap, HeaderValue, StatusCode, header},
    response::{IntoResponse, Redirect, Response},
};
use serde::Deserialize;
use time::{OffsetDateTime, PrimitiveDateTime, format_description::BorrowedFormatItem, macros::format_description};
use tokio::io::AsyncWriteExt;
use tower_http::services::ServeFile;

use crate::{
    App, apps, blocking_result,
    db::{self, Contents, DAY, Database},
    overview::grouped,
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
const TEMPORARY: &str = ".temporary";
/// How much of a backup is read before the space on the disk is checked again.
const RECEIVE_BYTES: u64 = 16 * 1024 * 1024;

/// Only one runs at a time.
#[derive(Clone, Copy, PartialEq)]
enum Task {
    BackUp,
    Check,
    Restore,
}

impl Task {
    fn description(self) -> &'static str {
        match self {
            Task::BackUp => "A backup is being made. This can take a while with a large database.",
            Task::Check => "A backup is being checked. This can take a while if it is large.",
            Task::Restore => "A backup is being restored. This can take a while if it is large.",
        }
    }
}

/// How the last check, restore or upload ended.
#[derive(Clone)]
struct Notice {
    is_error: bool,
    text: String,
}

/// What is known until the server stops. Everything else is read from the directory.
#[derive(Default)]
pub struct Progress {
    running: Option<Task>,
    /// Why the last backup failed, and when.
    failure: Option<(String, Instant)>,
    notice: Option<Notice>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Settings {
    schedule: i64,
    keep: usize,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Kind {
    Scheduled,
    Manual,
    /// Added from another computer. Never deleted automatically, because it can be older than all others.
    Uploaded,
}

impl Kind {
    /// At the end of the name.
    fn suffix(self) -> &'static str {
        match self {
            Kind::Scheduled => "",
            Kind::Manual => "-manual",
            Kind::Uploaded => "-uploaded",
        }
    }

    fn label(self) -> &'static str {
        match self {
            Kind::Scheduled => "",
            Kind::Manual => "by hand",
            Kind::Uploaded => "uploaded",
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
struct Backup {
    /// Milliseconds since 1970.
    time: i64,
    kind: Kind,
}

impl Backup {
    fn name(&self) -> String {
        let time = OffsetDateTime::from_unix_timestamp(self.time / 1000).unwrap_or(OffsetDateTime::UNIX_EPOCH);
        let time = time.format(NAME_TIME).unwrap_or_default();
        format!("plainstats-{time}{}.db", self.kind.suffix())
    }

    /// `None` for all files that are not backups. They are never listed, sent or deleted.
    fn from_name(name: &str) -> Option<Self> {
        let rest = name.strip_prefix("plainstats-")?.strip_suffix(".db")?;
        let (time, kind) = [Kind::Manual, Kind::Uploaded]
            .into_iter()
            .find_map(|kind| Some((rest.strip_suffix(kind.suffix())?, kind)))
            .unwrap_or((rest, Kind::Scheduled));
        let time = PrimitiveDateTime::parse(time, NAME_TIME).ok()?;
        let backup = Self {
            time: time.assume_utc().unix_timestamp() * 1000,
            kind,
        };
        (backup.name() == name).then_some(backup)
    }
}

/// A file next to the backups that is deleted when it is no longer needed.
pub struct Temporary {
    path: String,
    /// Keeps startup cleanup from removing a file used by another process.
    _lock: fs::File,
}

impl Temporary {
    fn new(database: &str) -> Result<Self, String> {
        let directory = directory(database);
        fs::create_dir_all(&directory).map_err(|error| format!("{}: {error}", directory.display()))?;
        let lock = temporary_lock(&directory).map_err(|error| error.to_string())?;
        lock.lock_shared().map_err(|error| error.to_string())?;
        let mut bytes = [0; 8];
        getrandom::fill(&mut bytes).map_err(|error| error.to_string())?;
        let path = directory.join(hex::encode(bytes) + TEMPORARY);
        let path = path.to_str().ok_or("the path of the database is not valid text")?;
        Ok(Self {
            path: path.into(),
            _lock: lock,
        })
    }

    pub fn path(&self) -> &str {
        &self.path
    }
}

impl Drop for Temporary {
    fn drop(&mut self) {
        // With what SQLite writes next to it.
        for suffix in ["", "-journal", "-wal", "-shm"] {
            let _ = fs::remove_file(format!("{}{suffix}", self.path));
        }
    }
}

fn directory(database: &str) -> PathBuf {
    let path = fs::canonicalize(database).unwrap_or_else(|_| FilePath::new(database).to_path_buf());
    let mut name = path.file_name().unwrap_or_default().to_os_string();
    name.push(".backups");
    path.with_file_name(name)
}

/// The lock file stays in place so every process locks the same file.
fn temporary_lock(directory: &FilePath) -> io::Result<fs::File> {
    fs::create_dir_all(directory)?;
    fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .open(directory.join(".temporary.lock"))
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

/// Sort the page by completion time for local copies. Uploaded copies keep their original date.
fn sort_for_display(directory: &FilePath, backups: &mut [(Backup, u64)], now: i64) {
    backups.sort_by_cached_key(|(backup, _)| {
        let named = i128::from(backup.time) * 1_000_000;
        let modified = (backup.kind != Kind::Uploaded)
            .then(|| {
                fs::metadata(directory.join(backup.name()))
                    .ok()?
                    .modified()
                    .ok()?
                    .duration_since(UNIX_EPOCH)
                    .ok()
            })
            .flatten()
            .filter(|time| time.as_millis() <= now.saturating_add(2000).max(0) as u128);
        std::cmp::Reverse(modified.map_or(named, |time| time.as_nanos() as i128))
    });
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

/// Deletes what is left of uploads and restores that were interrupted. Must not run during one.
fn remove_temporary(directory: &FilePath) -> io::Result<()> {
    let files = match fs::read_dir(directory) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        files => files?,
    };
    for file in files {
        let file = file?;
        let name = file.file_name();
        let random = name.to_str().and_then(|name| name.split_once(TEMPORARY));
        if random.is_some_and(|(random, _)| random.len() == 16 && random.bytes().all(|byte| byte.is_ascii_hexdigit())) {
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
/// Uploaded ones are kept.
fn remove_old(directory: &FilePath, keep: usize, now: i64) -> io::Result<()> {
    let backups = list(directory)?;
    // A collision can shift the name forward. For such a file, the modification time
    // preserves when it was made, even after its shifted name is no longer in the future.
    let mut backups: Vec<_> = backups
        .into_iter()
        .map(|(backup, _)| {
            let modified = fs::metadata(directory.join(backup.name()))
                .and_then(|metadata| metadata.modified())
                .ok()
                .and_then(|time| time.duration_since(UNIX_EPOCH).ok());
            // A copy may finish several seconds after its name was chosen. Use completion
            // time even then. Allow for filesystems that round timestamps up to a second.
            let modified = modified.filter(|time| time.as_millis() <= now.saturating_add(2000).max(0) as u128);
            let future = backup.time > now && modified.is_none();
            let order = modified.map_or(i128::from(backup.time) * 1_000_000, |time| time.as_nanos() as i128);
            (backup, (future, std::cmp::Reverse(order)))
        })
        .collect();
    backups.sort_by_key(|(_, order)| *order);
    for kind in [Kind::Manual, Kind::Scheduled] {
        let same_kind: Vec<_> = backups.iter().filter(|(backup, _)| backup.kind == kind).collect();
        let cutoff = keep
            .checked_sub(1)
            .and_then(|index| same_kind.get(index))
            .map(|(_, order)| *order);
        for (old, order) in same_kind.iter().skip(keep) {
            // A coarse filesystem timestamp can leave copies tied. Keep all of them.
            if cutoff.is_none_or(|cutoff| *order != cutoff) {
                remove(directory, old)?;
            }
        }
    }
    Ok(())
}

/// In bytes, with the changes that SQLite keeps next to a database.
fn size(path: &str) -> u64 {
    let size = |path: &str| fs::metadata(path).map_or(0, |file| file.len());
    size(path) + size(&format!("{path}-wal"))
}

/// In bytes.
fn free_space(directory: &FilePath) -> Result<u64, String> {
    let disk = rustix::fs::statvfs(directory)
        .map_err(|error| format!("{}: {}", directory.display(), io::Error::from(error)))?;
    Ok(disk.f_bavail * disk.f_frsize)
}

/// Moves a finished file to the backups. Never replaces one: if there is one of the same second,
/// it gets the next.
fn keep_file(directory: &FilePath, file: &Temporary, time: i64, kind: Kind) -> Result<Backup, String> {
    let mut backup = Backup { time, kind };
    loop {
        match fs::hard_link(file.path(), directory.join(backup.name())) {
            Ok(()) => break,
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => backup.time += 1000,
            Err(error) => return Err(error.to_string()),
        }
    }
    Ok(backup)
}

/// Writes a backup to the output, for example to store it on another computer.
pub fn export(database: &str, output: &mut impl Write) -> Result<(), String> {
    let file = Temporary::new(database)?;
    if free_space(&directory(database))? < size(database) * 2 {
        return Err("there is not enough space on the disk to make a backup".into());
    }
    db::back_up(database, file.path()).map_err(|error| error.to_string())?;
    let mut saved = fs::File::open(file.path()).map_err(|error| error.to_string())?;
    io::copy(&mut saved, output)
        .and_then(|_| output.flush())
        .map_err(|error| format!("writing the backup failed: {error}"))
}

/// Stores a backup from the input until it was used.
pub fn receive(database: &str, input: &mut impl Read) -> Result<Temporary, String> {
    let file = Temporary::new(database)?;
    let mut target = fs::File::create(file.path()).map_err(|error| error.to_string())?;
    let mut received = 0;
    loop {
        let part = io::copy(&mut input.by_ref().take(RECEIVE_BYTES), &mut target)
            .map_err(|error| format!("reading the backup failed: {error}"))?;
        if part == 0 {
            return Ok(file);
        }
        received += part;
        // Its size is not known before. With a full disk, a running server could not store events.
        if free_space(&directory(database))? < received {
            return Err("there is not enough space on the disk for this backup".into());
        }
    }
}

/// Coordinates notification changes with restores in other processes.
pub fn lock_notifications(database: &str) -> Result<fs::File, String> {
    let database = fs::canonicalize(database).map_err(|error| error.to_string())?;
    let mut path = database.into_os_string();
    path.push(".notifications.lock");
    let file = fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .open(path)
        .map_err(|error| error.to_string())?;
    file.lock().map_err(|error| error.to_string())?;
    Ok(file)
}

/// What a restore needs, made without blocking anyone.
struct Restore {
    /// Held from before the current copy is made until replacement completes.
    _lock: fs::File,
    /// The path of the database.
    database: String,
    /// The backup, ready to replace the database.
    prepared: Temporary,
    /// A copy of the current database.
    current: Temporary,
    directory: PathBuf,
}

impl Restore {
    /// Checks the backup first. Changes nothing.
    fn prepare(database: &str, source: &str) -> Result<Self, String> {
        db::check(source)?;
        let directory = directory(database);
        fs::create_dir_all(&directory).map_err(|error| error.to_string())?;
        // Resolve symlinks so every path to the database uses the same restore lock.
        let canonical = fs::canonicalize(database).map_err(|error| error.to_string())?;
        let lock_directory = self::directory(canonical.to_str().ok_or("the path of the database is not valid text")?);
        fs::create_dir_all(&lock_directory).map_err(|error| error.to_string())?;
        // Keep the lock file in place so every process locks the same inode.
        let lock = fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(false)
            .open(lock_directory.join(".restore.lock"))
            .map_err(|error| error.to_string())?;
        lock.try_lock()
            .map_err(|error| format!("another restore may be running: {error}"))?;
        let prepared = Temporary::new(database)?;
        // The prepared copy, the same again while it replaces the database, and the backup of the database.
        let needed = size(source) * 2 + size(database);
        if free_space(&directory)? < needed {
            return Err(format!(
                "there is not enough space on the disk. Restoring it needs {} for a while.",
                format_size(needed)
            ));
        }
        db::prepare_restore(source, prepared.path()).map_err(|error| error.to_string())?;
        let current = Temporary::new(database)?;
        db::back_up(database, current.path())
            .map_err(|error| format!("the current database could not be saved first: {error}"))?;
        Ok(Self {
            _lock: lock,
            database: database.to_owned(),
            prepared,
            current,
            directory,
        })
    }

    /// Replaces the database. Returns the backup of what was there before, with everything that was stored since the
    /// first step. Others that want to write have to wait, also in other processes: what they store is either in this
    /// backup or in the restored database.
    fn finish(self, database: &mut Database) -> Result<Backup, String> {
        let _notifications = lock_notifications(&self.database)?;
        // Older backups are not deleted now: the restored one could be among them.
        let mut saved = Backup {
            time: now(),
            kind: Kind::Manual,
        };
        database.replace_with(self.prepared.path(), || {
            db::catch_up(&self.database, self.current.path(), self.prepared.path())
                .map_err(|error| format!("the current database could not be saved first: {error}"))?;
            saved = keep_file(&self.directory, &self.current, saved.time, saved.kind)?;
            Ok(())
        })?;
        Ok(saved)
    }
}

/// Replaces the database with a backup, also while the server runs. Returns a message about it.
pub fn restore_file(database: &str, source: &str) -> Result<String, String> {
    let failed = |error: String| format!("nothing was restored: {error}");
    // Otherwise, a wrong path would leave an empty database behind.
    db::contents(source).map_err(failed)?;
    // On a new server, there may be no database yet.
    let mut current = Database::open(database).map_err(|error| failed(format!("{database}: {error}")))?;
    let restore = Restore::prepare(database, source).map_err(failed)?;
    let saved = restore.finish(&mut current).map_err(failed)?;
    Ok(format!("The backup was restored. {}", saved_text(&saved)))
}

fn saved_text(saved: &Backup) -> String {
    format!(
        "What was there before is saved as the backup of {} UTC, made by hand.",
        format_time(saved.time)
    )
}

/// For example "2 apps and 1,234 events, the last one from Dec 24, 2026, 3:04 UTC".
pub fn describe(contents: &Contents) -> String {
    let count = |number: i64, name: &str| {
        let plural = if number == 1 { "" } else { "s" };
        format!("{} {name}{plural}", grouped(number))
    };
    let last = contents.last_event.map_or(String::new(), |time| {
        format!(", the last one from {} UTC", format_time(time))
    });
    format!(
        "{} and {}{last}",
        count(contents.apps, "app"),
        count(contents.events, "event")
    )
}

/// Makes a backup, and deletes those that are too many.
fn create(database: &str, backup: &Backup, keep: usize) -> Result<(), String> {
    let started = Instant::now();
    let directory = directory(database);
    let failed = |error: io::Error| format!("{}: {error}", directory.display());
    fs::create_dir_all(&directory).map_err(failed)?;
    remove_unfinished(&directory).map_err(failed)?;
    // Fewer may be kept than before. On a full disk, this makes room for the new one.
    remove_old(&directory, keep, backup.time).map_err(failed)?;

    let needed = size(database);
    // As much again stays free: with a full disk, no events could be stored.
    if free_space(&directory)? < needed * 2 {
        return Err(format!(
            "there is not enough space on the disk. A backup needs {}, and the same again has to stay free. \
             Keep fewer backups or make the disk larger, then press the button.",
            format_size(needed)
        ));
    }
    let target = Temporary::new(database)?;
    db::back_up(database, target.path()).map_err(|error| error.to_string())?;
    keep_file(&directory, &target, backup.time, backup.kind)?;
    let elapsed = i64::try_from(started.elapsed().as_millis()).unwrap_or(i64::MAX);
    remove_old(&directory, keep, backup.time.saturating_add(elapsed)).map_err(failed)
}

/// When the next one is made, or `None` if there is no schedule.
fn next(settings: Settings, backups: &[(Backup, u64)], retry_in: Duration, now: i64) -> Option<i64> {
    if settings.schedule == 0 {
        return None;
    }
    // Without those from the future: the clock was wrong when they were made.
    let last = backups
        .iter()
        .find(|(backup, _)| backup.kind == Kind::Scheduled && backup.time <= now);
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

/// Returns false if something else is running.
fn start(app: &App, task: Task) -> bool {
    let mut progress = progress(app);
    if progress.running.is_some() {
        return false;
    }
    progress.running = Some(task);
    true
}

/// The same for what someone has asked for. They are told if it does not start.
fn start_by_hand(app: &App, task: Task) -> bool {
    let is_started = start(app, task);
    let mut progress = progress(app);
    if is_started {
        progress.notice = None;
    } else if progress.running != Some(task) {
        // After a double click, the first one runs and shows its own result.
        let action = match task {
            Task::BackUp => "No backup was made",
            Task::Check => "The backup was not checked",
            Task::Restore => "The backup was not restored",
        };
        progress.notice = Some(Notice {
            is_error: true,
            text: format!("{action}, because something else was still running. Try again when it is finished."),
        });
    }
    is_started
}

/// Does nothing if something else is running.
async fn run(app: App, is_manual: bool) {
    let is_started = if is_manual {
        start_by_hand(&app, Task::BackUp)
    } else {
        start(&app, Task::BackUp)
    };
    if !is_started {
        return;
    }
    let result = match settings(&app).await {
        Ok(settings) => {
            let config = app.config.clone();
            let kind = if is_manual { Kind::Manual } else { Kind::Scheduled };
            let backup = Backup { time: now(), kind };
            blocking_result(move || create(&config.database, &backup, settings.keep)).await
        }
        Err(error) => Err(error),
    };
    if let Err(error) = &result {
        eprintln!("The backup failed: {error}");
    }
    let mut progress = progress(&app);
    progress.running = None;
    progress.failure = result.err().map(|error| (error, Instant::now()));
}

/// Shows how something ended until the next time.
fn finish(app: &App, result: Result<String, String>) {
    let mut progress = progress(app);
    progress.running = None;
    progress.notice = Some(notice(result));
}

fn notice(result: Result<String, String>) -> Notice {
    let is_error = result.is_err();
    let text = result.unwrap_or_else(|error| {
        eprintln!("{error}");
        error
    });
    Notice { is_error, text }
}

/// Does nothing if something else is running.
async fn run_check(app: App, backup: Backup) {
    if !start_by_hand(&app, Task::Check) {
        return;
    }
    let time = format_time(backup.time);
    let path = directory(&app.config.database).join(backup.name());
    let result = blocking_result(move || db::check(&path.to_string_lossy())).await;
    finish(
        &app,
        result
            .map(|contents| format!("The backup of {time} UTC is fine. It has {}.", describe(&contents)))
            .map_err(|error| format!("The backup of {time} UTC cannot be used: {error}")),
    );
}

/// Does nothing if something else is running.
async fn run_restore(app: App, backup: Backup) {
    if !start_by_hand(&app, Task::Restore) {
        return;
    }
    let config = app.config.clone();
    let path = directory(&config.database).join(backup.name());
    let result = async {
        let restore = blocking_result(move || Restore::prepare(&config.database, &path.to_string_lossy())).await?;
        // A pending delivery must not write old credentials into the restored database.
        let _notifications = app.notifications.lock().await;
        // New events wait only for this part.
        let saved = app.write(move |database| Ok(restore.finish(database))).await??;
        let time = format_time(backup.time);
        // The backup may be from a time when those of a deleted app were not all deleted yet.
        tokio::spawn(apps::delete_events(app.clone()));
        Ok(format!("The backup of {time} UTC was restored. {}", saved_text(&saved)))
    };
    let result = result.await.map_err(|error: String| {
        let time = format_time(backup.time);
        format!("The backup of {time} UTC was not restored, nothing has changed: {error}")
    });
    finish(&app, result);
}

/// Removes interrupted copies after active operations release their temporary files.
pub async fn clean_up(app: &App) {
    let place = directory(&app.config.database);
    if let Err(error) = blocking_result(move || {
        let lock = temporary_lock(&place).map_err(|error| error.to_string())?;
        lock.lock().map_err(|error| error.to_string())?;
        remove_unfinished(&place)
            .and_then(|()| remove_temporary(&place))
            .and_then(|()| db::clean_backup_temporary(&place))
            .map_err(|error| error.to_string())
    })
    .await
    {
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
    /// Empty for those of the schedule.
    kind: &'static str,
    size: String,
}

#[derive(Template)]
#[template(path = "backups_list.html")]
struct ListPart {
    running: Option<Task>,
    error: String,
    notice: Option<Notice>,
    /// Empty if there is no schedule.
    next: String,
    database_size: String,
    /// The part of it that holds nothing. Empty if that is hardly anything.
    empty_size: String,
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
    /// The one to confirm the restore of, and what is in it or why it cannot be used.
    restoring: Option<(BackupView, Result<String, String>)>,
}

impl BackupsPage {
    fn schedule(&self) -> &str {
        let selected = SCHEDULES.iter().find(|(days, _)| *days == self.settings.schedule);
        selected.map_or("", |(_, label)| label)
    }
}

async fn list_part(app: &App, settings: Settings) -> Result<ListPart, String> {
    let (running, failure, notice) = {
        let progress = progress(app);
        (progress.running, progress.failure.clone(), progress.notice.clone())
    };
    let mut backups = listed(app).await?;
    let retry_in = failure
        .as_ref()
        .map_or(Duration::ZERO, |(_, time)| RETRY_AFTER.saturating_sub(time.elapsed()));
    let next = next(settings, &backups, retry_in, now());
    let directory = directory(&app.config.database);
    let backups = blocking_result(move || {
        sort_for_display(&directory, &mut backups, now());
        Ok::<_, String>(backups)
    })
    .await?;
    let empty = app.read(|database| database.empty_bytes()).await?;
    let path = app.config.database.clone();
    let database_size = blocking_result(move || Ok::<_, String>(size(&path))).await?;
    Ok(ListPart {
        running,
        notice,
        error: failure.map(|(error, _)| error).unwrap_or_default(),
        next: match next {
            Some(next) if next <= now() => "within a minute".into(),
            Some(next) => format!("on {} UTC", format_time(next)),
            None => String::new(),
        },
        database_size: format_size(database_size),
        empty_size: if empty < 1_000_000 {
            String::new()
        } else {
            format_size(empty)
        },
        total: format_size(backups.iter().map(|(_, size)| size).sum()),
        rows: backups
            .into_iter()
            .map(|(backup, size)| BackupView {
                name: backup.name(),
                time: format_time(backup.time),
                kind: backup.kind.label(),
                size: format_size(size),
            })
            .collect(),
    })
}

#[derive(Deserialize, Default)]
#[serde(default)]
pub struct Parameters {
    delete: String,
    restore: String,
}

pub async fn page(State(app): State<App>, Query(parameters): Query<Parameters>) -> Response {
    let page = async {
        let settings = settings(&app).await?;
        let list = list_part(&app, settings).await?;
        let deleting = list.rows.iter().find(|row| row.name == parameters.delete).cloned();
        let restoring = match list.rows.iter().find(|row| row.name == parameters.restore).cloned() {
            Some(row) => {
                let path = directory(&app.config.database).join(&row.name);
                let contents = blocking_result(move || db::contents(&path.to_string_lossy())).await;
                Some((row, contents.map(|contents| describe(&contents))))
            }
            None => None,
        };
        Ok(BackupsPage {
            settings,
            list,
            deleting,
            restoring,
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
    in_background(run(app, true)).await
}

async fn in_background(task: impl Future<Output = ()> + Send + 'static) -> Response {
    // A small one is ready when the page is shown.
    let _ = tokio::time::timeout(Duration::from_millis(500), tokio::spawn(task)).await;
    Redirect::to("/backups").into_response()
}

/// `None` if there is no backup with this name.
fn existing(app: &App, name: &str) -> Option<Backup> {
    // Checked, so the path cannot lead to other files.
    let backup = Backup::from_name(name)?;
    directory(&app.config.database).join(name).exists().then_some(backup)
}

pub async fn check(State(app): State<App>, Path(name): Path<String>) -> Response {
    match existing(&app, &name) {
        Some(backup) => in_background(run_check(app, backup)).await,
        None => not_found(),
    }
}

pub async fn restore(State(app): State<App>, Path(name): Path<String>) -> Response {
    match existing(&app, &name) {
        Some(backup) => in_background(run_restore(app, backup)).await,
        None => not_found(),
    }
}

/// Adds a backup from another computer to the others, and asks whether to restore it.
pub async fn upload(State(app): State<App>, headers: HeaderMap, form: Multipart) -> Response {
    match store_upload(&app, &headers, form).await {
        Ok(backup) => Redirect::to(&format!("/backups?restore={}", backup.name())).into_response(),
        Err(error) => {
            progress(&app).notice = Some(notice(Err(format!("The file was not added: {error}"))));
            Redirect::to("/backups").into_response()
        }
    }
}

async fn store_upload(app: &App, headers: &HeaderMap, mut form: Multipart) -> Result<Backup, String> {
    let file = Temporary::new(&app.config.database)?;
    let directory = directory(&app.config.database);
    let length = headers
        .get(header::CONTENT_LENGTH)
        .and_then(|length| length.to_str().ok());
    let length: u64 = length
        .and_then(|length| length.parse().ok())
        .ok_or("the browser did not send its size")?;
    // As for new backups.
    if free_space(&directory)? / 2 < length {
        return Err(format!(
            "there is not enough space on the disk. It needs {}, and the same again has to stay free.",
            format_size(length)
        ));
    }
    let mut field = loop {
        let field = form.next_field().await.map_err(|error| error.to_string())?;
        let field = field.ok_or("choose a file first")?;
        if field.name() == Some("file") {
            break field;
        }
    };
    // Of the backup, if the file still has the name it was downloaded with.
    let time = field.file_name().and_then(Backup::from_name).map(|backup| backup.time);
    let mut target = tokio::fs::File::create(file.path())
        .await
        .map_err(|error| error.to_string())?;
    while let Some(part) = field.chunk().await.map_err(|error| error.to_string())? {
        target.write_all(&part).await.map_err(|error| error.to_string())?;
    }
    target.sync_all().await.map_err(|error| error.to_string())?;
    drop(target);
    // Damage is looked for before it is restored: with a large file, that takes longer than browsers wait.
    blocking_result(move || {
        db::contents(file.path())?;
        keep_file(&directory, &file, time.unwrap_or_else(now), Kind::Uploaded)
    })
    .await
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
    use rusqlite::Connection;

    use super::*;

    const DAILY: Settings = Settings { schedule: 1, keep: 2 };

    fn backup(time: i64, is_manual: bool) -> Backup {
        let kind = if is_manual { Kind::Manual } else { Kind::Scheduled };
        Backup { time, kind }
    }

    fn new_app(database: String) -> App {
        App::new(crate::Config {
            address: String::new(),
            database,
            user: "me".into(),
            password: "secret".into(),
            rate_limit: 0,
            notifications: false,
            update_check: false,
        })
        .unwrap()
    }

    #[test]
    fn overlapping_restores_are_rejected_until_the_first_finishes() {
        let (place, path) = new_place("restore-lock");
        let source = place.join("source.db").to_str().unwrap().to_owned();
        let mut database = Database::open(&path).unwrap();
        db::back_up(&path, &source).unwrap();
        let first = Restore::prepare(&path, &source).unwrap();
        assert!(Restore::prepare(&path, &source).is_err());
        first.finish(&mut database).unwrap();
        let next = Restore::prepare(&path, &source).unwrap();
        drop(next);
        assert!(Restore::prepare(&path, &source).is_ok());
        drop(database);
        fs::remove_dir_all(place).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn restore_lock_is_shared_across_processes_and_symlinks() {
        use std::process::Command;
        let (place, path) = new_place("restore-symlink-lock");
        let source = place.join("source.db").to_str().unwrap().to_owned();
        let alias_dir = place.join("alias");
        fs::create_dir_all(&alias_dir).unwrap();
        let alias = alias_dir.join("database.db");
        let mut database = Database::open(&path).unwrap();
        db::back_up(&path, &source).unwrap();
        std::os::unix::fs::symlink(&path, &alias).unwrap();
        let first = Restore::prepare(&path, &source).unwrap();
        let child = |expect_blocked: bool| {
            Command::new(std::env::current_exe().unwrap())
                .args(["--exact", "backups::tests::restore_lock_child", "--nocapture"])
                .env("PLAINSTATS_TEST_RESTORE_PATH", &alias)
                .env("PLAINSTATS_TEST_RESTORE_SOURCE", &source)
                .env(
                    "PLAINSTATS_TEST_RESTORE_BLOCKED",
                    if expect_blocked { "yes" } else { "no" },
                )
                .output()
                .unwrap()
        };
        let blocked = child(true);
        assert!(blocked.status.success(), "{}", String::from_utf8_lossy(&blocked.stdout));
        first.finish(&mut database).unwrap();
        let allowed = child(false);
        assert!(allowed.status.success(), "{}", String::from_utf8_lossy(&allowed.stdout));
        drop(database);
        fs::remove_dir_all(place).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn restore_lock_child() {
        let Some(path) = std::env::var_os("PLAINSTATS_TEST_RESTORE_PATH") else {
            return;
        };
        let source = std::env::var("PLAINSTATS_TEST_RESTORE_SOURCE").unwrap();
        let blocked = std::env::var("PLAINSTATS_TEST_RESTORE_BLOCKED").unwrap() == "yes";
        let result = Restore::prepare(path.to_str().unwrap(), &source);
        if blocked {
            assert!(
                result
                    .err()
                    .is_some_and(|error| error.contains("another restore may be running"))
            );
        } else {
            assert!(result.is_ok());
        }
    }

    #[test]
    fn restoring_keeps_what_was_stored_in_the_meantime() {
        let (place, path) = new_place("meantime");
        let source = place.join("source.db").to_str().unwrap().to_owned();
        let mut database = Database::open(&path).unwrap();
        let details = db::AppDetails::default;
        let insert = |database: &mut Database, app: &str, name: &str| {
            let event = serde_json::json!([{
                "appID": app, "clientUser": "u", "sessionID": "s", "type": name,
                "receivedAt": "2026-12-23T04:05:06.789Z", "isTestMode": "false",
            }]);
            let events = crate::event::parse_batch(event.to_string().as_bytes()).unwrap();
            database.insert(&events).unwrap();
        };
        database.add_app("KEPT", &details()).unwrap();
        database.add_app("DELETED", &details()).unwrap();
        db::back_up(&path, &source).unwrap();
        insert(&mut database, "KEPT", "Before");
        insert(&mut database, "DELETED", "Before");
        database.add_session(b"ended", 0, 100).unwrap();

        let restore = Restore::prepare(&path, &source).unwrap();
        insert(&mut database, "KEPT", "Meantime");
        database.delete_app("DELETED", "").unwrap();
        database.add_app("ADDED", &details()).unwrap();
        database.delete_session(b"ended").unwrap();
        database.add_session(b"new", 0, 100).unwrap();
        let saved = restore.finish(&mut database).unwrap();

        let saved = place.join("plainstats.db.backups").join(saved.name());
        let saved = db::check(saved.to_str().unwrap()).unwrap();
        assert_eq!(
            (saved.apps, saved.events),
            (2, 2),
            "KEPT and ADDED, with both events of KEPT"
        );
        assert_eq!(db::contents(&path).unwrap().events, 0);
        assert!(database.has_session(b"new", 0).unwrap());
        assert!(!database.has_session(b"ended", 0).unwrap());
        assert_eq!(list(&place.join("plainstats.db.backups")).unwrap().len(), 1);
        drop(database);
        fs::remove_dir_all(place).unwrap();
    }

    #[tokio::test]
    async fn a_restore_that_cannot_start_is_reported() {
        let (place, database) = new_place("busy");
        let app = new_app(database);
        assert!(start(&app, Task::BackUp));
        run_restore(app.clone(), backup(DAY, true)).await;
        let text = progress(&app).notice.clone().unwrap().text;
        assert!(text.contains("was not restored"), "{text}");
        assert!(progress(&app).running == Some(Task::BackUp));
        drop(app);
        fs::remove_dir_all(place).unwrap();
    }

    #[test]
    fn uploaded_backups_are_not_deleted_automatically() {
        let (place, _) = new_place("uploaded");
        let uploaded = Backup {
            time: DAY,
            kind: Kind::Uploaded,
        };
        assert_eq!(Backup::from_name(&uploaded.name()), Some(uploaded.clone()));
        write(
            &place,
            &[uploaded.clone(), backup(2 * DAY, true), backup(3 * DAY, true)],
        );
        remove_old(&place.join("plainstats.db.backups"), 1, 4 * DAY).unwrap();
        let left = left(&place);
        fs::remove_dir_all(&place).unwrap();
        assert_eq!(left, [backup(3 * DAY, true), uploaded]);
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
        fs::create_dir_all(place.join("plainstats.db.backups")).unwrap();
        let database = place.join("plainstats.db").to_str().unwrap().to_owned();
        (place, database)
    }

    #[test]
    fn databases_in_one_directory_keep_separate_backups() {
        let (place, first) = new_place("separate-databases");
        let second = place.join("other.db").to_str().unwrap().to_owned();
        let first_db = Database::open(&first).unwrap();
        let second_db = Database::open(&second).unwrap();
        create(&first, &backup(now(), true), 1).unwrap();
        create(&second, &backup(now(), true), 1).unwrap();
        assert_ne!(directory(&first), directory(&second));
        assert_eq!(list(&directory(&first)).unwrap().len(), 1);
        assert_eq!(list(&directory(&second)).unwrap().len(), 1);
        drop((first_db, second_db));
        fs::remove_dir_all(place).unwrap();
    }

    #[test]
    fn legacy_backups_are_not_removed_by_new_backup_retention() {
        let (place, database) = new_place("legacy-preserved");
        let legacy = place.join("backups");
        fs::create_dir(&legacy).unwrap();
        let old = legacy.join(backup(DAY, false).name());
        fs::write(&old, "another database").unwrap();
        let db = Database::open(&database).unwrap();
        create(&database, &backup(now(), false), 1).unwrap();
        assert_eq!(fs::read(&old).unwrap(), b"another database");
        drop(db);
        fs::remove_dir_all(place).unwrap();
    }

    fn write(place: &FilePath, backups: &[Backup]) {
        for backup in backups {
            fs::write(place.join("plainstats.db.backups").join(backup.name()), "").unwrap();
        }
    }

    fn left(place: &FilePath) -> Vec<Backup> {
        let left = list(&place.join("plainstats.db.backups")).unwrap();
        left.into_iter().map(|(backup, _)| backup).collect()
    }

    #[tokio::test]
    async fn startup_cleanup_waits_for_active_temporary_files() {
        let (place, database) = new_place("cleanup-active");
        let app = new_app(database.clone());
        let temporary = Temporary::new(&database).unwrap();
        fs::write(temporary.path(), "in progress").unwrap();
        let path = temporary.path().to_owned();
        let other = app.clone();
        let cleanup = tokio::spawn(async move { clean_up(&other).await });
        tokio::time::sleep(Duration::from_millis(150)).await;
        assert!(fs::exists(&path).unwrap(), "active temporary file was deleted");
        drop(temporary);
        tokio::time::timeout(Duration::from_secs(5), cleanup)
            .await
            .unwrap()
            .unwrap();
        drop(app);
        fs::remove_dir_all(place).unwrap();
    }

    #[tokio::test]
    async fn startup_cleanup_finishes_before_a_manual_backup() {
        let (place, database) = new_place("startup-cleanup");
        let old = backup(DAY, true).name();
        let unfinished = place.join("plainstats.db.backups").join(format!("{old}{UNFINISHED}"));
        let journal = place
            .join("plainstats.db.backups")
            .join(format!("{old}{UNFINISHED}-journal"));
        fs::write(&unfinished, "interrupted").unwrap();
        fs::write(&journal, "journal").unwrap();
        let app = new_app(database);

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
    fn backups_in_the_same_second_keep_both_contents() {
        let (place, database) = new_place("same-second");
        let mut db = Database::open(&database).unwrap();
        let first = backup(DAY, true);
        db.add_app("first", &db::AppDetails::default()).unwrap();
        create(&database, &first, 10).unwrap();
        db.add_app("second", &db::AppDetails::default()).unwrap();
        create(&database, &first, 10).unwrap();
        let copies = left(&place);
        assert_eq!(copies.len(), 2);
        let counts: Vec<_> = copies
            .iter()
            .map(|copy| {
                db::contents(place.join("plainstats.db.backups").join(copy.name()).to_str().unwrap())
                    .unwrap()
                    .apps
            })
            .collect();
        assert_eq!(counts, [2, 1]);
        drop(db);
        fs::remove_dir_all(place).unwrap();
    }

    #[test]
    fn concurrent_finished_backups_never_replace_one_another() {
        let (place, database) = new_place("concurrent-keep");
        let files: Vec<_> = (0..8)
            .map(|i| {
                let file = Temporary::new(&database).unwrap();
                fs::write(file.path(), i.to_string()).unwrap();
                file
            })
            .collect();
        let directory = place.join("plainstats.db.backups");
        std::thread::scope(|scope| {
            for file in &files {
                let directory = &directory;
                scope.spawn(move || {
                    keep_file(directory, file, DAY, Kind::Manual).unwrap();
                });
            }
        });
        let mut contents: Vec<_> = list(&directory)
            .unwrap()
            .iter()
            .map(|(backup, _)| fs::read_to_string(directory.join(backup.name())).unwrap())
            .collect();
        contents.sort();
        assert_eq!(contents, (0..8).map(|i| i.to_string()).collect::<Vec<_>>());
        drop(files);
        fs::remove_dir_all(place).unwrap();
    }

    #[test]
    fn a_reused_backup_name_can_finish_in_the_next_second() {
        let (place, _) = new_place("second-boundary");
        let directory = place.join("plainstats.db.backups");
        // Two earlier copies have shifted names. The original name is free again.
        let newest = backup(DAY, true);
        let oldest = backup(DAY + 1000, true);
        let older = backup(DAY + 2000, true);
        for (copy, offset) in [(&oldest, 800), (&older, 900), (&newest, 1100)] {
            fs::File::create(directory.join(copy.name()))
                .unwrap()
                .set_modified(UNIX_EPOCH + Duration::from_millis(DAY as u64 + offset))
                .unwrap();
        }
        remove_old(&directory, 2, DAY + 1200).unwrap();
        assert_eq!(left(&place), [older, newest.clone()]);
        remove_old(&directory, 1, DAY + 10_000).unwrap();
        assert_eq!(left(&place), [newest]);
        fs::remove_dir_all(place).unwrap();
    }

    #[test]
    fn backup_list_orders_reused_names_by_completion_time() {
        let (place, _) = new_place("display-order");
        let directory = place.join("plainstats.db.backups");
        let newest = backup(DAY, true);
        let older = backup(DAY + 1000, true);
        for (copy, offset) in [(&older, 900), (&newest, 1100)] {
            fs::File::create(directory.join(copy.name()))
                .unwrap()
                .set_modified(UNIX_EPOCH + Duration::from_millis(DAY as u64 + offset))
                .unwrap();
        }
        let mut copies = list(&directory).unwrap();
        sort_for_display(&directory, &mut copies, DAY + 1200);
        assert_eq!(
            copies.into_iter().map(|(copy, _)| copy).collect::<Vec<_>>(),
            [newest, older]
        );
        fs::remove_dir_all(place).unwrap();
    }

    #[test]
    fn repeated_backups_in_one_second_keep_the_newest_contents() {
        let (place, database) = new_place("same-second-retention");
        let mut db = Database::open(&database).unwrap();
        let same = backup(now(), true);
        for number in 1..=4 {
            db.add_app(&number.to_string(), &db::AppDetails::default()).unwrap();
            create(&database, &same, 2).unwrap();
        }
        let copies = left(&place);
        assert_eq!(copies.len(), 2);
        let mut counts: Vec<_> = copies
            .iter()
            .map(|copy| {
                db::contents(place.join("plainstats.db.backups").join(copy.name()).to_str().unwrap())
                    .unwrap()
                    .apps
            })
            .collect();
        counts.sort();
        assert_eq!(counts, [3, 4]);
        // A later cleanup must still keep the newest, even after all shifted names are in the past.
        remove_old(&place.join("plainstats.db.backups"), 1, same.time + 10_000).unwrap();
        let left = left(&place);
        assert_eq!(left.len(), 1);
        let saved = place.join("plainstats.db.backups").join(left[0].name());
        assert_eq!(db::contents(saved.to_str().unwrap()).unwrap().apps, 4);
        drop(db);
        fs::remove_dir_all(place).unwrap();
    }

    #[test]
    fn retention_keeps_tied_copies_when_the_filesystem_cannot_order_them() {
        let (place, database) = new_place("same-modification-time");
        let db = Database::open(&database).unwrap();
        let same = backup(now(), true);
        create(&database, &same, 2).unwrap();
        create(&database, &same, 2).unwrap();
        let copies = left(&place);
        let modified = UNIX_EPOCH + Duration::from_millis(same.time as u64);
        for copy in &copies {
            fs::File::open(place.join("plainstats.db.backups").join(copy.name()))
                .unwrap()
                .set_times(fs::FileTimes::new().set_modified(modified))
                .unwrap();
        }
        remove_old(&place.join("plainstats.db.backups"), 1, same.time + 10_000).unwrap();
        assert_eq!(left(&place).len(), 2, "neither copy can be safely identified as older");
        drop(db);
        fs::remove_dir_all(place).unwrap();
    }

    #[test]
    fn failed_backup_keeps_the_newest_copy_made_in_the_same_second() {
        let (place, database) = new_place("same-second-failure");
        let mut db = Database::open(&database).unwrap();
        let same = backup(now(), true);
        db.add_app("first", &db::AppDetails::default()).unwrap();
        create(&database, &same, 2).unwrap();
        db.add_app("second", &db::AppDetails::default()).unwrap();
        create(&database, &same, 2).unwrap();
        let before = left(&place);
        assert_eq!(before.len(), 2);
        drop(db);
        // The next backup cannot be made, after retention is reduced to one.
        fs::remove_file(&database).unwrap();
        assert!(create(&database, &same, 1).is_err());
        let after = left(&place);
        assert_eq!(after, [before[0].clone()], "the newest copy must survive");
        let saved = place.join("plainstats.db.backups").join(after[0].name());
        assert_eq!(db::contents(saved.to_str().unwrap()).unwrap().apps, 2);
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
        fs::write(place.join("plainstats.db.backups/notes.db"), "mine").unwrap();
        for suffix in [UNFINISHED, ".unfinished-journal"] {
            fs::write(
                place
                    .join("plainstats.db.backups")
                    .join(backup(DAY, false).name() + suffix),
                "",
            )
            .unwrap();
        }

        create(&database, &backup(DAY, true), 2).unwrap();
        for day in 1..=4 {
            create(&database, &backup(day * DAY, false), 2).unwrap();
        }
        let left = left(&place);
        let files = fs::read_dir(place.join("plainstats.db.backups"))
            .unwrap()
            .filter(|file| {
                ![".temporary.lock", ".plainstats-backup.lock"]
                    .contains(&file.as_ref().unwrap().file_name().to_string_lossy().as_ref())
            })
            .count();
        fs::remove_dir_all(&place).unwrap();
        assert_eq!(
            left,
            [backup(4 * DAY, false), backup(3 * DAY, false), backup(DAY, true)]
        );
        assert_eq!(files, 4, "other files are kept, unfinished backups are not");
    }

    #[tokio::test]
    async fn empty_space_of_the_database_is_shown() {
        let (place, database) = new_place("empty-space");
        let app = new_app(database.clone());
        let part = async || list_part(&app, DAILY).await.unwrap();
        assert_eq!(part().await.empty_size, "");

        // What deleting a lot leaves behind.
        Connection::open(&database)
            .unwrap()
            .execute_batch("CREATE TABLE large AS SELECT zeroblob(3000000) AS data; DROP TABLE large;")
            .unwrap();
        let after = part().await;
        assert_eq!(after.empty_size, "3.0 MB");
        assert!(after.render().unwrap().contains("Of that, 3.0 MB is empty"));
        drop(app);
        fs::remove_dir_all(place).unwrap();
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
