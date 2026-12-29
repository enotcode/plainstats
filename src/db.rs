use std::{
    cmp::Reverse,
    collections::{BTreeMap, HashMap, HashSet, hash_map::Entry},
    error::Error,
    fs,
    hash::{BuildHasher, RandomState},
    path::Path,
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use rusqlite::{
    Connection, OpenFlags, OptionalExtension, Row, Transaction, TransactionBehavior,
    backup::{Backup, StepResult},
    params,
    types::ValueRef,
};
use serde::Deserialize;
use sha2::{Digest, Sha256};

use crate::{event::Event, icons::StoreApp};

/// Sent by SDKs when they run on a device for the first time.
const NEW_INSTALL: &str = "TelemetryDeck.Acquisition.newInstallDetected";
/// Sent by SDKs when an app reports an error.
pub const ERROR: &str = "TelemetryDeck.Error.occurred";

/// In milliseconds.
pub const DAY: i64 = 24 * 60 * 60 * 1000;

/// The setting with the hash of the token for agents.
pub const MCP_TOKEN: &str = "mcp_token";

const MAX_KEPT_WAL_BYTES: i64 = 64 * 1024 * 1024;

/// How long to wait for another process that is writing before a restore gives up.
const RESTORE_PATIENCE: Duration = Duration::from_secs(10);

/// How many events of a deleted app are deleted at once. Everything that is stored waits for them.
const DELETED_AT_ONCE: i64 = 1000;

/// A parameter of an event in SQL. The index only helps queries that have exactly the same text.
macro_rules! parameter {
    ($name:literal) => {
        concat!("CAST(json_extract(parameters, '$.\"", $name, "\"') AS TEXT)")
    };
}
const VERSION: &str = parameter!("TelemetryDeck.AppInfo.version");
const PLATFORM: &str = parameter!("TelemetryDeck.Device.platform");
const SYSTEM: &str = parameter!("TelemetryDeck.Device.systemMajorVersion");
const MODEL: &str = parameter!("TelemetryDeck.Device.modelName");
const ERROR_ID: &str = parameter!("TelemetryDeck.Error.id");
const ERROR_CATEGORY: &str = parameter!("TelemetryDeck.Error.category");
const ERROR_MESSAGE: &str = parameter!("TelemetryDeck.Error.message");

const SCHEMA: &str = "
    CREATE TABLE IF NOT EXISTS settings (
        key TEXT PRIMARY KEY,
        value TEXT NOT NULL
    ) STRICT;
    CREATE TABLE IF NOT EXISTS sessions (
        hash BLOB PRIMARY KEY,
        expires_at INTEGER NOT NULL
    ) STRICT;
    CREATE TABLE IF NOT EXISTS apps (
        id TEXT PRIMARY KEY,
        namespace TEXT NOT NULL,
        name TEXT NOT NULL,
        store_url TEXT NOT NULL
    ) STRICT;
    CREATE TABLE IF NOT EXISTS icons (
        app_id TEXT PRIMARY KEY,
        -- The page it was fetched for.
        store_url TEXT NOT NULL,
        -- Empty if there was none.
        image BLOB,
        checked_at INTEGER NOT NULL
    ) STRICT;
    CREATE TABLE IF NOT EXISTS events (
        id INTEGER PRIMARY KEY,
        fingerprint BLOB NOT NULL UNIQUE,
        app_id TEXT NOT NULL,
        user TEXT NOT NULL,
        session TEXT,
        name TEXT,
        received_at INTEGER NOT NULL,
        stored_at INTEGER NOT NULL,
        is_test INTEGER NOT NULL,
        value REAL,
        parameters TEXT NOT NULL
    ) STRICT;
    CREATE TABLE IF NOT EXISTS event_sequence (id INTEGER NOT NULL) STRICT;
    INSERT INTO event_sequence (id)
        SELECT ifnull((SELECT max(id) FROM events), 0) WHERE NOT EXISTS (SELECT 1 FROM event_sequence);
    CREATE TRIGGER IF NOT EXISTS event_sequence_after_insert AFTER INSERT ON events BEGIN
        UPDATE event_sequence SET id = max(id, NEW.id);
    END;
    -- SQLite appends the ID, so the latest events of an app are next to each other.
    CREATE INDEX IF NOT EXISTS events_for_live ON events (app_id, is_test);
    DROP INDEX IF EXISTS events_by_app;
    -- Deleted apps that still have events: with many of them, that takes a while.
    CREATE TABLE IF NOT EXISTS deleted_apps (id TEXT PRIMARY KEY) STRICT;
    -- Older versions accepted events without knowing their apps.
    INSERT INTO apps (id, namespace, name, store_url)
        SELECT DISTINCT app_id, 'default', app_id, '' FROM events
        WHERE NOT EXISTS (SELECT 1 FROM apps) AND app_id NOT IN (SELECT id FROM deleted_apps);
";

/// The connection that writes. Its queries have to be short: everything that is stored waits for them.
pub struct Database {
    connection: Connection,
}

/// A view of the database that does not change while it is used, and does not block writing.
pub struct Snapshot<'connection> {
    transaction: Transaction<'connection>,
}

/// What a copy of the database has in it.
#[derive(Clone, Debug, PartialEq)]
pub struct Contents {
    pub apps: i64,
    pub events: i64,
    /// When the last event arrived, in milliseconds since 1970.
    pub last_event: Option<i64>,
}

/// What can be changed about an app.
#[derive(Deserialize, Default)]
#[serde(default)]
pub struct AppDetails {
    pub namespace: String,
    pub name: String,
    /// May be empty.
    pub store_url: String,
}

/// What is known about the icon of an app.
pub struct Icon {
    pub store_url: String,
    pub image: Option<Vec<u8>>,
    /// Milliseconds since 1970, or 0 if the store was not asked yet.
    pub checked_at: i64,
}

#[derive(Clone)]
pub struct RegisteredApp {
    pub id: String,
    pub namespace: String,
    pub name: String,
    pub store_url: String,
    /// When the last event arrived, in milliseconds since 1970. Not by the clock of the device, which may be wrong.
    pub last_event: Option<i64>,
}

pub struct StoredEvent {
    pub app: String,
    pub user: String,
    pub session: Option<String>,
    pub name: Option<String>,
    pub received_at: i64,
    pub is_test: bool,
    pub value: Option<f64>,
    pub parameters: String,
}

/// Which events to show. `None` means all.
#[derive(Clone, Default)]
pub struct Filter {
    pub app_id: Option<String>,
    pub is_test: Option<bool>,
    /// The inner `None` stands for events without a name.
    pub name: Option<Option<String>>,
}

/// Which events to count.
#[derive(Clone)]
pub struct Range {
    pub app_ids: Vec<String>,
    pub is_test: bool,
    /// Milliseconds since 1970, `to` is not included.
    pub from: i64,
    pub to: i64,
    pub segment: Segment,
}

/// Which users to count, by what their events have. `None` means all.
#[derive(Clone, Default)]
pub struct Segment {
    /// Of the app.
    pub version: Option<String>,
    pub platform: Option<String>,
    /// Of the device.
    pub model: Option<String>,
}

#[derive(Clone, Copy, Default, serde::Serialize, serde::Deserialize)]
pub struct Counts {
    pub users: i64,
    pub sessions: i64,
    pub installs: i64,
}

/// By day in UTC, as days since 1970.
pub type Daily<T> = Vec<(i64, T)>;

/// Those who used an app for the first time on the same day.
#[derive(Clone, Copy)]
pub struct Cohort<const COUNT: usize> {
    pub users: i64,
    /// How many of them used the app again, for each of the requested numbers of days later.
    pub returned: [i64; COUNT],
}

/// How often events with the same name were sent.
pub struct EventCounts {
    pub name: Option<String>,
    pub count: i64,
    pub users: i64,
}

/// The events with the same value of a parameter.
pub struct ValueCounts {
    /// `None` if the events do not have the parameter.
    pub value: Option<String>,
    pub count: i64,
    pub users: i64,
}

/// The errors with the same ID.
pub struct ErrorCounts {
    /// `None` if they have no ID.
    pub id: Option<String>,
    /// Of the latest one, or of the latest with a message if there is one.
    pub category: Option<String>,
    pub message: Option<String>,
    pub count: i64,
    pub users: i64,
    /// Of the app, each with the number of its users, the most common first.
    pub versions: Vec<(String, i64)>,
}

/// The values that most users have, each with the number of its users.
#[derive(Default)]
pub struct TopValues {
    /// Of the app.
    pub versions: Vec<(String, i64)>,
    /// Platforms with the major version of the system, if it is known.
    pub systems: Vec<(String, i64)>,
    /// Of the devices.
    pub models: Vec<(String, i64)>,
}

/// The number that an event can have besides its parameters.
pub struct NumberSummary {
    pub average: f64,
    pub least: f64,
    pub greatest: f64,
}

pub struct Breakdown {
    /// The most frequent first.
    pub values: Vec<ValueCounts>,
    /// How many less frequent values were left out, and their events.
    pub other_values: i64,
    pub other_count: i64,
    pub number: Option<NumberSummary>,
}

impl RegisteredApp {
    /// Whether the app may have an icon in a store.
    pub fn is_in_store(&self) -> bool {
        StoreApp::from_url(&self.store_url).is_some()
    }

    /// Changes with the store page, so browsers do not show the icon of the old one.
    pub fn icon_version(&self) -> String {
        hex::encode(&Sha256::digest(&self.store_url)[..4])
    }
}

impl Database {
    pub fn open(path: &str) -> rusqlite::Result<Self> {
        let connection = Connection::open(path)?;
        connection.pragma_update(None, "journal_mode", "WAL")?;
        // Events are confirmed to the SDK after the commit, so a commit has to survive a power cut.
        connection.pragma_update(None, "synchronous", "FULL")?;
        // A restore writes the whole database there. Otherwise, the file would stay that large.
        connection.pragma_update(None, "journal_size_limit", MAX_KEPT_WAL_BYTES)?;
        // Nothing else shows why the server does not answer yet.
        let update = lacks_indexes(&connection)?.then(Instant::now);
        if update.is_some() {
            eprintln!(
                "Updating the database {path} for this version. With many events, this can take minutes: do not stop it"
            );
        }
        connection.execute_batch(SCHEMA)?;
        // Has everything that the overview counts, so SQLite does not read the much larger table.
        // The old index is deleted last: this can take a while, and may be interrupted.
        connection.execute_batch(&format!(
            "CREATE INDEX IF NOT EXISTS events_for_overview ON events
                (app_id, is_test, received_at, name, user, session, {VERSION}, {PLATFORM}, {SYSTEM}, {MODEL});
             DROP INDEX IF EXISTS events_for_counts;"
        ))?;
        if let Some(started) = update {
            eprintln!("The database is updated, after {} seconds", started.elapsed().as_secs());
        }

        let mut bytes = [0; 32];
        getrandom::fill(&mut bytes).expect("the system provides random numbers");
        connection.execute(
            "INSERT INTO settings (key, value) VALUES ('salt', ?1) ON CONFLICT (key) DO NOTHING",
            [hex::encode(bytes)],
        )?;
        Ok(Self { connection })
    }

    /// Stores all events or none. Events that are already stored are skipped.
    pub fn insert(&mut self, events: &[Event]) -> rusqlite::Result<()> {
        self.insert_batch(events, false).map(|_| ())
    }

    /// Validates apps while holding the same write transaction used to store the batch.
    pub fn insert_checked(&mut self, events: &[Event]) -> rusqlite::Result<Option<String>> {
        self.insert_batch(events, true)
    }

    fn insert_batch(&mut self, events: &[Event], check_apps: bool) -> rusqlite::Result<Option<String>> {
        let stored_at = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |time| time.as_millis() as i64);
        let transaction = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        if check_apps {
            let ids: HashSet<&str> = events.iter().map(|event| event.app_id.as_str()).collect();
            let mut find = transaction.prepare_cached("SELECT EXISTS (SELECT 1 FROM apps WHERE id = ?1)")?;
            for id in ids {
                if !find.query_row([id], |row| row.get::<_, bool>(0))? {
                    return Ok(Some(id.to_owned()));
                }
            }
        }
        {
            // Not remembered: another process may have restored a backup, which has its own salt.
            let salt: String = transaction
                .prepare_cached("SELECT value FROM settings WHERE key = 'salt'")?
                .query_row([], |row| row.get(0))?;
            let mut insert = transaction.prepare_cached(
                "INSERT INTO events (id, fingerprint, app_id, user, session, name, received_at, stored_at, is_test, value, parameters)
                 VALUES ((SELECT id + 1 FROM event_sequence), ?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10) ON CONFLICT (fingerprint) DO NOTHING",
            )?;
            for event in events {
                // Hashed again, so the database cannot be matched against identifiers from elsewhere.
                let user = Sha256::new().chain_update(&event.user).chain_update(&salt).finalize();
                insert.execute(params![
                    &event.fingerprint[..],
                    event.app_id,
                    hex::encode(user),
                    event.session,
                    event.name,
                    event.received_at,
                    stored_at,
                    event.is_test,
                    event.value,
                    event.parameters,
                ])?;
            }
        }
        transaction.commit()?;
        Ok(None)
    }

    pub fn save_setting(&mut self, key: &str, value: &str) -> rusqlite::Result<()> {
        self.connection.execute(
            "INSERT INTO settings (key, value) VALUES (?1, ?2) ON CONFLICT (key) DO UPDATE SET value = excluded.value",
            [key, value],
        )?;
        Ok(())
    }

    pub fn delete_setting(&mut self, key: &str) -> rusqlite::Result<()> {
        self.connection.execute("DELETE FROM settings WHERE key = ?1", [key])?;
        Ok(())
    }

    pub fn has_session(&self, hash: &[u8], now: i64) -> rusqlite::Result<bool> {
        self.connection
            .prepare_cached("SELECT EXISTS (SELECT 1 FROM sessions WHERE hash = ?1 AND expires_at > ?2)")?
            .query_row(params![hash, now], |row| row.get(0))
    }

    /// Also forgets the sessions that have expired.
    pub fn add_session(&mut self, hash: &[u8], now: i64, expires_at: i64) -> rusqlite::Result<()> {
        self.connection
            .execute("DELETE FROM sessions WHERE expires_at <= ?1", [now])?;
        self.connection.execute(
            "INSERT INTO sessions (hash, expires_at) VALUES (?1, ?2)",
            params![hash, expires_at],
        )?;
        Ok(())
    }

    pub fn delete_session(&mut self, hash: &[u8]) -> rusqlite::Result<()> {
        self.connection
            .execute("DELETE FROM sessions WHERE hash = ?1", [hash])?;
        Ok(())
    }

    pub fn add_app(&mut self, id: &str, details: &AppDetails) -> rusqlite::Result<()> {
        self.connection.execute(
            "INSERT INTO apps (id, namespace, name, store_url) VALUES (?1, ?2, ?3, ?4)",
            [id, &details.namespace, &details.name, &details.store_url],
        )?;
        Ok(())
    }

    /// Returns false if there is no such app.
    pub fn update_app(&mut self, id: &str, details: &AppDetails) -> rusqlite::Result<bool> {
        let updated = self.connection.execute(
            "UPDATE apps SET namespace = ?2, name = ?3, store_url = ?4 WHERE id = ?1",
            [id, &details.namespace, &details.name, &details.store_url],
        )?;
        Ok(updated > 0)
    }

    /// Without an image, an earlier one from the same page is kept.
    pub fn save_icon(&mut self, id: &str, store_url: &str, image: Option<&[u8]>, now: i64) -> rusqlite::Result<()> {
        // The app may have been deleted or changed in the meantime.
        self.connection.execute(
            "INSERT INTO icons (app_id, store_url, image, checked_at)
             SELECT id, store_url, ?3, ?4 FROM apps WHERE id = ?1 AND store_url = ?2
             ON CONFLICT (app_id) DO UPDATE SET
                image = CASE WHEN store_url = excluded.store_url THEN ifnull(excluded.image, image) ELSE excluded.image END,
                store_url = excluded.store_url,
                checked_at = excluded.checked_at",
            params![id, store_url, image, now],
        )?;
        Ok(())
    }

    /// Deletes an app. Its events are not shown anymore, but have to be deleted with `delete_some_events`.
    /// Returns false if there is no app with this ID and name.
    pub fn delete_app(&mut self, id: &str, name: &str) -> rusqlite::Result<bool> {
        let transaction = self.connection.transaction()?;
        let deleted = transaction.execute("DELETE FROM apps WHERE id = ?1 AND name = ?2", [id, name])?;
        if deleted > 0 {
            transaction.execute(
                "INSERT INTO deleted_apps (id) VALUES (?1) ON CONFLICT (id) DO NOTHING",
                [id],
            )?;
            transaction.execute("DELETE FROM icons WHERE app_id = ?1", [id])?;
        }
        transaction.commit()?;
        Ok(deleted > 0)
    }

    /// Deletes some events of the deleted apps. Returns false if there are none left.
    pub fn delete_some_events(&mut self) -> rusqlite::Result<bool> {
        let transaction = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let app: Option<String> = transaction
            .query_row("SELECT id FROM deleted_apps LIMIT 1", [], |row| row.get(0))
            .optional()?;
        let Some(app) = app else {
            return Ok(false);
        };
        let mut deleted = 0;
        for is_test in [false, true] {
            // The newest first: Live would have to skip them.
            deleted += transaction
                .prepare_cached(
                    "DELETE FROM events WHERE id IN (
                        SELECT id FROM events INDEXED BY events_for_live
                        WHERE app_id = ?1 AND is_test = ?2 ORDER BY id DESC LIMIT ?3
                     )",
                )?
                .execute(params![app, is_test, DELETED_AT_ONCE])?;
        }
        if deleted == 0 {
            transaction.execute("DELETE FROM deleted_apps WHERE id = ?1", [&app])?;
        }
        transaction.commit()?;
        Ok(true)
    }

    /// Replaces everything with the content of another database, or nothing if that fails.
    /// Others can keep reading, also in other processes, but nobody can write from before `prepare` runs until the end.
    /// So what it saves is complete. It can still change the other database.
    pub fn replace_with(&mut self, path: &str, prepare: impl FnOnce() -> Result<(), String>) -> Result<(), String> {
        let failed = |error: rusqlite::Error| error.to_string();
        let source = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY).map_err(failed)?;
        {
            let backup = Backup::new(&source, &mut self.connection).map_err(failed)?;
            // The first step locks the database until the backup is dropped, even if it copies no pages.
            finish_step(&backup, 0).map_err(failed)?;
            prepare()?;
            // All pages at once are one transaction.
            finish_step(&backup, -1).map_err(failed)?;
        }
        // Now as large as the database. If a page is being read, SQLite uses the space again later.
        let _ = self
            .connection
            .query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |_| Ok(()));
        Ok(())
    }
}

/// Waits for others that use one of the databases, but not forever.
fn finish_step(backup: &Backup, pages: i32) -> rusqlite::Result<()> {
    let started = Instant::now();
    while matches!(backup.step(pages)?, StepResult::Busy | StepResult::Locked) {
        if started.elapsed() > RESTORE_PATIENCE {
            return Err(rusqlite::Error::SqliteFailure(
                rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_BUSY),
                Some("the database is in use".into()),
            ));
        }
        thread::sleep(Duration::from_millis(50));
    }
    Ok(())
}

/// Adds to a copy of a database what has changed since it was made, and gives the logins and the token for agents
/// of now to a prepared backup. Otherwise, those that were ended since the backup would be valid again.
/// Only reads the database, so this also works while `replace_with` keeps others from writing.
pub fn catch_up(database: &str, saved: &str, prepared: &str) -> rusqlite::Result<()> {
    let mut connection = Connection::open_in_memory()?;
    for (path, name) in [(database, "live"), (saved, "saved"), (prepared, "prepared")] {
        connection.execute(&format!("ATTACH ?1 AS {name}"), [path])?;
    }
    let transaction = connection.transaction()?;
    // Events never change. They are only added, or deleted with their app.
    transaction.execute_batch(
        "DELETE FROM saved.events
            WHERE app_id IN (SELECT id FROM saved.apps EXCEPT SELECT id FROM live.apps);
         INSERT INTO saved.events
            SELECT * FROM live.events WHERE id > (SELECT id FROM saved.event_sequence);
         DELETE FROM saved.event_sequence;
         INSERT INTO saved.event_sequence SELECT * FROM live.event_sequence;
         DELETE FROM saved.apps;
         INSERT INTO saved.apps SELECT * FROM live.apps;
         DELETE FROM saved.icons;
         INSERT INTO saved.icons SELECT * FROM live.icons;
         DELETE FROM saved.settings;
         INSERT INTO saved.settings SELECT * FROM live.settings;
         DELETE FROM saved.sessions;
         INSERT INTO saved.sessions SELECT * FROM live.sessions;
         DELETE FROM prepared.sessions;
         INSERT INTO prepared.sessions (hash, expires_at) SELECT hash, expires_at FROM live.sessions;",
    )?;
    transaction.execute(
        "INSERT OR REPLACE INTO prepared.settings (key, value) VALUES ('live_generation', lower(hex(randomblob(16))))",
        [],
    )?;
    transaction.execute("DELETE FROM prepared.settings WHERE key = ?1", [MCP_TOKEN])?;
    transaction.execute(
        "INSERT INTO prepared.settings (key, value) SELECT key, value FROM live.settings WHERE key = ?1",
        [MCP_TOKEN],
    )?;
    transaction.commit()
}

/// Runs queries on a connection of their own, so they can take long.
pub fn read<T>(path: &str, run: impl FnOnce(&Snapshot) -> rusqlite::Result<T>) -> rusqlite::Result<T> {
    let mut connection = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    let transaction = connection.transaction()?;
    run(&Snapshot { transaction })
}

/// Whether there are events, but not all of their indexes. Creating those is the slow part of an update.
fn lacks_indexes(connection: &Connection) -> rusqlite::Result<bool> {
    let (tables, indexes): (i64, i64) = connection.query_row(
        "SELECT count(*) FILTER (WHERE type = 'table' AND name = 'events'),
            count(*) FILTER (WHERE type = 'index' AND name IN ('events_for_live', 'events_for_overview'))
         FROM sqlite_schema",
        [],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?;
    if tables == 0 || indexes == 2 {
        return Ok(false);
    }
    connection.query_row("SELECT EXISTS (SELECT 1 FROM events)", [], |row| row.get(0))
}

/// Saves a checked copy without replacing an existing file.
pub fn back_up(path: &str, target: &str) -> Result<(), Box<dyn Error>> {
    let place = Path::new(target);
    let directory = place.parent().filter(|parent| !parent.as_os_str().is_empty());
    let directory =
        fs::canonicalize(directory.unwrap_or(Path::new("."))).map_err(|error| format!("{target}: {error}"))?;
    let lock = backup_temporary_lock(&directory)?;
    lock.lock_shared()?;
    let source = fs::canonicalize(path).map_err(|error| format!("{path}: {error}"))?;
    let place = directory.join(place.file_name().ok_or("the target has to be a file")?);
    // The files next to a database belong to it too.
    for suffix in ["", "-wal", "-shm"] {
        let mut file = source.clone().into_os_string();
        file.push(suffix);
        if place == Path::new(&file) || fs::canonicalize(&place).is_ok_and(|place| place == Path::new(&file)) {
            return Err("the copy would replace the database itself".into());
        }
    }
    // SQLite may apply an existing journal to the new file after replacement.
    // Leave the target and its companion files untouched.
    let check_target = || -> Result<(), Box<dyn Error>> {
        for suffix in ["-wal", "-shm", "-journal"] {
            let mut companion = place.as_os_str().to_os_string();
            companion.push(suffix);
            match fs::symlink_metadata(&companion) {
                Ok(_) => {
                    return Err(format!(
                        "the backup target has a SQLite companion file: {}",
                        Path::new(&companion).display()
                    )
                    .into());
                }
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => return Err(error.into()),
            }
        }
        Ok(())
    };
    check_target()?;
    // A private directory prevents concurrent backups from sharing a temporary file.
    let temporary = loop {
        let name = format!(".plainstats-backup-{}", hex::encode(getrandom::u64()?.to_le_bytes()));
        let temporary = directory.join(name);
        match fs::create_dir(&temporary) {
            Ok(()) => break temporary,
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(error.into()),
        }
    };
    let unfinished = temporary.join("copy.db");
    let temporary_path = unfinished.to_str().ok_or("the temporary path is not valid text");
    let result = temporary_path
        .map_err(|error| -> Box<dyn Error> { error.into() })
        .and_then(|path_to_copy| copy(path, path_to_copy).and_then(|()| Ok(check(path_to_copy)?)))
        .and_then(|_| {
            check_target()?;
            fs::hard_link(&unfinished, target).map_err(|error| {
                if error.kind() == std::io::ErrorKind::AlreadyExists {
                    std::io::Error::new(
                        error.kind(),
                        "the backup target already exists; choose another filename",
                    )
                } else {
                    error
                }
            })?;
            Ok(())
        });
    let _ = fs::remove_file(&unfinished);
    let _ = fs::remove_dir(&temporary);
    drop(lock);
    // A competing cleanup could run before this one, so protect the source throughout the copy.
    let _ = clean_backup_temporary_except(&directory, Some(&source));
    result
}

fn backup_temporary_lock(directory: &Path) -> std::io::Result<fs::File> {
    fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .open(directory.join(".plainstats-backup.lock"))
}

/// Remove abandoned copies only when no backup in this directory is running.
pub fn clean_backup_temporary(directory: &Path) -> std::io::Result<()> {
    clean_backup_temporary_except(directory, None)
}

fn clean_backup_temporary_except(directory: &Path, protected: Option<&Path>) -> std::io::Result<()> {
    let lock = backup_temporary_lock(directory)?;
    if lock.try_lock().is_err() {
        return Ok(());
    }
    for entry in fs::read_dir(directory)? {
        let entry = entry?;
        let name = entry.file_name();
        let Some(random) = name.to_str().and_then(|name| name.strip_prefix(".plainstats-backup-")) else {
            continue;
        };
        if random.len() != 16 || !random.bytes().all(|byte| byte.is_ascii_hexdigit()) || !entry.file_type()?.is_dir() {
            continue;
        }
        let path = entry.path();
        if protected.is_some_and(|source| source.starts_with(&path)) {
            continue;
        }
        // Do not remove unrecognized files, directories, or symlinks.
        let files = fs::read_dir(&path)?.collect::<Result<Vec<_>, _>>()?;
        if files.iter().all(|file| {
            file.file_type().is_ok_and(|kind| kind.is_file())
                && matches!(
                    file.file_name().to_str(),
                    Some("copy.db" | "copy.db-journal" | "copy.db-wal" | "copy.db-shm")
                )
        }) {
            for file in files {
                fs::remove_file(file.path())?;
            }
            fs::remove_dir(path)?;
        }
    }
    Ok(())
}

fn copy(path: &str, target: &str) -> Result<(), Box<dyn Error>> {
    let connection = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    connection.execute("VACUUM INTO ?1", [target])?;
    fs::File::open(target)?.sync_all()?;
    Ok(())
}

/// What is in a copy of the database, without looking for damage. Fails if it is from another program.
pub fn contents(path: &str) -> Result<Contents, String> {
    let read = |connection: &Connection| {
        let tables: i64 = connection.query_row(
            "SELECT count(*) FROM sqlite_schema WHERE type = 'table' AND name IN ('settings', 'apps', 'events')",
            [],
            |row| row.get(0),
        )?;
        if tables < 3 {
            return Ok(None);
        }
        let contents = connection.query_row(
            "SELECT (SELECT count(*) FROM apps), (SELECT count(*) FROM events),
                (SELECT stored_at FROM events ORDER BY id DESC LIMIT 1)",
            [],
            |row| {
                Ok(Contents {
                    apps: row.get(0)?,
                    events: row.get(1)?,
                    last_event: row.get(2)?,
                })
            },
        )?;
        Ok(Some(contents))
    };
    Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)
        .and_then(|connection| read(&connection))
        .map_err(|error: rusqlite::Error| format!("it cannot be read: {error}"))?
        .ok_or_else(|| "it is not a database of Plainstats".into())
}

/// Reads a whole copy of the database to find damage. Returns what is in it.
pub fn check(path: &str) -> Result<Contents, String> {
    let contents = contents(path)?;
    let result: String = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)
        .and_then(|connection| connection.query_row("PRAGMA integrity_check(1)", [], |row| row.get(0)))
        .map_err(|error| format!("it is damaged: {error}"))?;
    if result != "ok" {
        return Err(format!("it is damaged: {result}"));
    }
    Ok(contents)
}

/// Makes a copy of a backup that is ready to replace the database, updated to this version.
pub fn prepare_restore(backup: &str, target: &str) -> Result<(), Box<dyn Error>> {
    copy(backup, target)?;
    let prepared = Database::open(target)?.connection;
    // Everything in one file.
    prepared.pragma_update(None, "journal_mode", "DELETE")?;
    Ok(())
}

/// With the parameters app IDs, test mode, from and to.
/// A list of apps, even if it has all of them, lets SQLite use the index for the dates too.
macro_rules! in_range {
    () => {
        "app_id IN (SELECT value FROM json_each(?1)) AND is_test = ?2
         AND received_at >= ?3 AND received_at < ?4"
    };
}

/// With the parameters version, platform and model, which may be empty.
macro_rules! in_segment {
    () => {
        concat!(
            "(?5 IS NULL OR ",
            parameter!("TelemetryDeck.AppInfo.version"),
            " = ?5)
             AND (?6 IS NULL OR ",
            parameter!("TelemetryDeck.Device.platform"),
            " = ?6)
             AND (?7 IS NULL OR ",
            parameter!("TelemetryDeck.Device.modelName"),
            " = ?7)"
        )
    };
}
const IN_SEGMENT: &str = in_segment!();
const IN_RANGE: &str = in_range!();
/// Needs `counted!` for its parameters. Those of the query itself begin with ?8.
const IS_COUNTED: &str = concat!(in_range!(), " AND ", in_segment!());

/// The parameters of `IS_COUNTED`, and then those of the query.
macro_rules! counted {
    ($range:expr $(, $parameter:expr)*) => {
        params![
            app_ids($range),
            $range.is_test,
            $range.from,
            $range.to,
            $range.segment.version,
            $range.segment.platform,
            $range.segment.model
            $(, $parameter)*
        ]
    };
}

fn app_ids(range: &Range) -> String {
    serde_json::Value::from(range.app_ids.clone()).to_string()
}

/// Turns texts into numbers, to count different ones without keeping them. Much faster than `count(DISTINCT)`, which
/// sorts all of them. Among a million texts, the chance that two get the same number is less than 1 in 10 million.
#[derive(Default)]
struct Numbers(RandomState);

impl Numbers {
    /// `None` if there is no text.
    fn of(&self, value: ValueRef) -> Option<u64> {
        value.as_bytes().ok().map(|text| self.0.hash_one(text))
    }
}

/// Counts events, and the different users and sessions they have.
#[derive(Default)]
struct Tally {
    events: i64,
    installs: i64,
    users: HashSet<u64>,
    sessions: HashSet<u64>,
}

impl Tally {
    fn counts(&self) -> Counts {
        Counts {
            users: self.users.len() as i64,
            sessions: self.sessions.len() as i64,
            installs: self.installs,
        }
    }

    fn events_and_users(&self) -> [i64; 2] {
        [self.events, self.users.len() as i64]
    }
}

impl Snapshot<'_> {
    /// Bytes of the file that hold nothing, for example after an app was deleted. SQLite fills them again
    /// before the file grows.
    pub fn empty_bytes(&self) -> rusqlite::Result<u64> {
        let bytes: i64 = self.transaction.query_row(
            "SELECT freelist_count * page_size FROM pragma_freelist_count, pragma_page_size",
            [],
            |row| row.get(0),
        )?;
        Ok(bytes.unsigned_abs())
    }

    /// Of all events, or 0.
    pub fn newest_id(&self) -> rusqlite::Result<i64> {
        self.transaction
            .prepare_cached("SELECT id FROM event_sequence")?
            .query_row([], |row| row.get(0))
    }

    /// Found in an index, for each app and mode on its own: only then they are in the right order there.
    fn latest_ids(&self, filter: &Filter, limit: u32) -> rusqlite::Result<Vec<i64>> {
        let apps = match &filter.app_id {
            Some(id) => vec![id.clone()],
            None => self.apps()?.into_iter().map(|app| app.id).collect(),
        };
        let modes = filter.is_test.map_or(vec![false, true], |mode| vec![mode]);
        let (index, by_name) = match filter.name {
            Some(_) => ("events_for_overview", "name IS ?4"),
            None => ("events_for_live", "?4 IS NULL"),
        };
        let mut query = self.transaction.prepare_cached(&format!(
            "SELECT id FROM events INDEXED BY {index}
             WHERE app_id = ?1 AND is_test = ?2 AND {by_name} ORDER BY id DESC LIMIT ?3"
        ))?;
        let name = filter.name.as_ref().and_then(Option::as_ref);
        let mut ids = Vec::new();
        for app in &apps {
            for mode in &modes {
                for id in query.query_map(params![app, mode, limit, name], |row| row.get(0))? {
                    ids.push(id?);
                }
            }
        }
        ids.sort_unstable_by(|a: &i64, b| b.cmp(a));
        ids.truncate(limit as usize);
        Ok(ids)
    }

    /// Events stored after the one with the given ID, the newest first.
    pub fn latest<T>(
        &self,
        filter: &Filter,
        after: i64,
        limit: u32,
        // Applied to one event after the other: all of them could be too large for the memory.
        view: impl Fn(StoredEvent) -> T,
    ) -> rusqlite::Result<Vec<T>> {
        // Only a few events are new. Otherwise, those of the filter may be rare, and the table is large.
        let found = if after == 0 && (filter.app_id.is_some() || filter.is_test.is_some() || filter.name.is_some()) {
            Some(serde_json::json!(self.latest_ids(filter, limit)?).to_string())
        } else {
            None
        };
        let by_name = if filter.name.is_some() {
            "events.name IS ?5"
        } else {
            "?5 IS NULL"
        };
        let by_id = if found.is_some() {
            "events.id IN (SELECT value FROM json_each(?6))"
        } else {
            "?6 IS NULL"
        };
        self.transaction
            .prepare_cached(&format!(
                "SELECT apps.name, user, session, events.name, received_at, is_test, value, parameters
                 FROM events JOIN apps ON apps.id = app_id
                 WHERE events.id > ?1 AND (?2 IS NULL OR app_id = ?2) AND (?3 IS NULL OR is_test = ?3)
                   AND {by_name} AND {by_id}
                 ORDER BY events.id DESC LIMIT ?4"
            ))?
            .query_map(
                params![
                    after,
                    filter.app_id,
                    filter.is_test,
                    limit,
                    filter.name.clone().flatten(),
                    found
                ],
                |row: &Row| {
                    Ok(view(StoredEvent {
                        app: row.get(0)?,
                        user: row.get(1)?,
                        session: row.get(2)?,
                        name: row.get(3)?,
                        received_at: row.get(4)?,
                        is_test: row.get(5)?,
                        value: row.get(6)?,
                        parameters: row.get(7)?,
                    }))
                },
            )?
            .collect()
    }

    /// All apps by name.
    pub fn apps(&self) -> rusqlite::Result<Vec<RegisteredApp>> {
        self.transaction
            .prepare_cached(
                "SELECT id, namespace, name, store_url, nullif(max(
                    ifnull((SELECT stored_at FROM events INDEXED BY events_for_live
                            WHERE app_id = apps.id AND is_test = 0 ORDER BY id DESC LIMIT 1), 0),
                    ifnull((SELECT stored_at FROM events INDEXED BY events_for_live
                            WHERE app_id = apps.id AND is_test = 1 ORDER BY id DESC LIMIT 1), 0)
                 ), 0)
                 FROM apps ORDER BY name COLLATE NOCASE, id",
            )?
            .query_map([], |row| {
                Ok(RegisteredApp {
                    id: row.get(0)?,
                    namespace: row.get(1)?,
                    name: row.get(2)?,
                    store_url: row.get(3)?,
                    last_event: row.get(4)?,
                })
            })?
            .collect()
    }

    /// `None` if it was never changed.
    pub fn setting(&self, key: &str) -> rusqlite::Result<Option<String>> {
        self.transaction
            .prepare_cached("SELECT value FROM settings WHERE key = ?1")?
            .query_row([key], |row| row.get(0))
            .optional()
    }

    /// `None` if there is no such app.
    pub fn icon(&self, id: &str) -> rusqlite::Result<Option<Icon>> {
        self.transaction
            .prepare_cached(
                "SELECT apps.store_url, image, ifnull(checked_at, 0)
                 FROM apps LEFT JOIN icons ON app_id = id AND icons.store_url = apps.store_url
                 WHERE id = ?1",
            )?
            .query_row([id], |row| {
                Ok(Icon {
                    store_url: row.get(0)?,
                    image: row.get(1)?,
                    checked_at: row.get(2)?,
                })
            })
            .optional()
    }

    pub fn count_events(&self, app_id: &str) -> rusqlite::Result<i64> {
        self.transaction
            .prepare_cached("SELECT count(*) FROM events WHERE app_id = ?1")?
            .query_row([app_id], |row| row.get(0))
    }

    /// Counts for the whole range, and per day in UTC, as days since 1970. Days without events are left out.
    /// The first is not the sum of the others: a user can come back on another day.
    pub fn counts(&self, range: &Range) -> rusqlite::Result<(Counts, Daily<Counts>)> {
        let mut query = self.transaction.prepare_cached(&format!(
            "SELECT received_at / {DAY}, name IS ?8, user, session FROM events WHERE {IS_COUNTED}"
        ))?;
        let mut rows = query.query(counted!(range, NEW_INSTALL))?;
        let numbers = Numbers::default();
        let mut all = Tally::default();
        let mut days: BTreeMap<i64, Tally> = BTreeMap::new();
        while let Some(row) = rows.next()? {
            let day = days.entry(row.get(0)?).or_default();
            let is_install: bool = row.get(1)?;
            let user = numbers.of(row.get_ref(2)?);
            let session = numbers.of(row.get_ref(3)?);
            for tally in [&mut all, day] {
                tally.installs += i64::from(is_install);
                tally.users.extend(user);
                tally.sessions.extend(session);
            }
        }
        let days = days.into_iter().map(|(day, tally)| (day, tally.counts())).collect();
        Ok((all.counts(), days))
    }

    /// How many different users sent events.
    pub fn users(&self, range: &Range) -> rusqlite::Result<i64> {
        let mut query = self
            .transaction
            .prepare_cached(&format!("SELECT user FROM events WHERE {IS_COUNTED}"))?;
        let mut rows = query.query(counted!(range))?;
        let numbers = Numbers::default();
        let mut users = HashSet::new();
        while let Some(row) = rows.next()? {
            users.extend(numbers.of(row.get_ref(0)?));
        }
        Ok(users.len() as i64)
    }

    /// Who installed an app on each day of the range, and how many of them used it exactly so many days later.
    /// Someone who installs two apps counts for each of them, and has to come back to the same one.
    /// Someone who installs an app again is not new, even if the first install was before the range.
    /// Only the first install has to be in the segment: someone who comes back may have a newer version by then.
    /// Days without new installs are left out.
    pub fn retention<const COUNT: usize>(
        &self,
        range: &Range,
        days_later: [i64; COUNT],
    ) -> rusqlite::Result<Daily<Cohort<COUNT>>> {
        let numbers = Numbers::default();
        let user_of_app = |row: &Row| -> rusqlite::Result<u64> {
            let [app, user] = [numbers.of(row.get_ref(1)?), numbers.of(row.get_ref(2)?)];
            Ok(numbers.0.hash_one((app, user)))
        };

        // The time of the first install, and whether it is in the segment.
        let mut installs: HashMap<u64, (i64, bool)> = HashMap::new();
        // An event without the version, platform or model gives NULL, which means that it is not in the segment.
        let mut query = self.transaction.prepare_cached(&format!(
            "SELECT received_at, app_id, user, ifnull({IN_SEGMENT}, 0) FROM events WHERE {IN_RANGE} AND name = ?8"
        ))?;
        let since_the_beginning = Range {
            from: i64::MIN,
            ..range.clone()
        };
        let mut rows = query.query(counted!(&since_the_beginning, NEW_INSTALL))?;
        while let Some(row) = rows.next()? {
            let install = (row.get(0)?, row.get(3)?);
            let first = installs.entry(user_of_app(row)?).or_insert(install);
            if install.0 < first.0 {
                *first = install;
            }
        }
        // The day of the install, and on which of the days they came back.
        let mut users: HashMap<u64, (i64, [bool; COUNT])> = installs
            .into_iter()
            .filter(|(_, (time, is_in_segment))| *time >= range.from && *is_in_segment)
            .map(|(user, (time, _))| (user, (time / DAY, [false; COUNT])))
            .collect();
        if users.is_empty() {
            return Ok(Vec::new());
        }

        let mut query = self.transaction.prepare_cached(&format!(
            "SELECT received_at / {DAY}, app_id, user FROM events WHERE {IN_RANGE}"
        ))?;
        let mut rows = query.query(params![app_ids(range), range.is_test, range.from, range.to])?;
        while let Some(row) = rows.next()? {
            if let Some((first_day, returned)) = users.get_mut(&user_of_app(row)?) {
                let later = row.get::<_, i64>(0)? - *first_day;
                if let Some(index) = days_later.iter().position(|days| *days == later) {
                    returned[index] = true;
                }
            }
        }

        let mut cohorts: BTreeMap<i64, Cohort<COUNT>> = BTreeMap::new();
        for (day, returned) in users.into_values() {
            let cohort = cohorts.entry(day).or_insert(Cohort {
                users: 0,
                returned: [0; COUNT],
            });
            cohort.users += 1;
            for (count, returned) in cohort.returned.iter_mut().zip(returned) {
                *count += i64::from(returned);
            }
        }
        Ok(cohorts.into_iter().collect())
    }

    /// Whether there is anything to count.
    pub fn has_events(&self, range: &Range) -> rusqlite::Result<bool> {
        self.transaction
            .prepare_cached(&format!("SELECT EXISTS (SELECT 1 FROM events WHERE {IS_COUNTED})"))?
            .query_row(counted!(range), |row| row.get(0))
    }

    /// Suggestions only. A funnel can also use names outside this list.
    pub fn event_names(&self, range: &Range, limit: i64) -> rusqlite::Result<Vec<String>> {
        self.transaction
            .prepare_cached(&format!(
                "SELECT DISTINCT name FROM events WHERE {IS_COUNTED} AND name <> '' ORDER BY name LIMIT ?8"
            ))?
            .query_map(counted!(range, limit), |row| row.get(0))?
            .collect()
    }

    /// The earliest matching event for each step leaves the most time for the remaining steps.
    /// Break ties within a millisecond by insertion order. One event advances at most one step.
    pub fn funnel(&self, range: &Range, steps: &[String]) -> rusqlite::Result<Vec<i64>> {
        let mut counts = vec![0; steps.len()];
        if steps.len() < 2 {
            return Ok(Vec::new());
        }
        let mut query = self.transaction.prepare_cached(&format!(
            "SELECT app_id, user, name FROM events WHERE {IS_COUNTED}
             AND name IN (SELECT value FROM json_each(?8)) ORDER BY app_id, received_at, id"
        ))?;
        let mut rows = query.query(counted!(range, serde_json::json!(steps).to_string()))?;
        let numbers = Numbers::default();
        let mut progress = HashMap::new();
        while let Some(row) = rows.next()? {
            let user = numbers
                .0
                .hash_one((numbers.of(row.get_ref(0)?), numbers.of(row.get_ref(1)?)));
            let name = row.get_ref(2)?.as_str()?;
            let next = progress.get(&user).copied().unwrap_or(0);
            if steps.get(next).is_some_and(|step| step == name) {
                counts[next] += 1;
                progress.insert(user, next + 1);
            }
        }
        Ok(counts)
    }

    /// The most frequent first.
    pub fn events(&self, range: &Range) -> rusqlite::Result<Vec<EventCounts>> {
        let mut query = self
            .transaction
            .prepare_cached(&format!("SELECT name, user FROM events WHERE {IS_COUNTED}"))?;
        let mut rows = query.query(counted!(range))?;
        let numbers = Numbers::default();
        let mut names: HashMap<Option<u64>, (Option<String>, Tally)> = HashMap::new();
        while let Some(row) = rows.next()? {
            let tally = match names.entry(numbers.of(row.get_ref(0)?)) {
                Entry::Occupied(entry) => &mut entry.into_mut().1,
                Entry::Vacant(entry) => &mut entry.insert((row.get(0)?, Tally::default())).1,
            };
            tally.events += 1;
            tally.users.extend(numbers.of(row.get_ref(1)?));
        }
        let mut events: Vec<_> = names
            .into_values()
            .map(|(name, tally)| {
                let [count, users] = tally.events_and_users();
                EventCounts { name, count, users }
            })
            .collect();
        events.sort_unstable_by(|a, b| b.count.cmp(&a.count).then_with(|| a.name.cmp(&b.name)));
        Ok(events)
    }

    /// How often an event was sent, and by how many users: in the whole range, and per day in UTC, as days since 1970.
    /// Days without events are left out.
    pub fn event_counts(&self, range: &Range, name: Option<&str>) -> rusqlite::Result<([i64; 2], Daily<[i64; 2]>)> {
        let mut query = self.transaction.prepare_cached(&format!(
            "SELECT received_at / {DAY}, user FROM events WHERE {IS_COUNTED} AND name IS ?8"
        ))?;
        let mut rows = query.query(counted!(range, name))?;
        let numbers = Numbers::default();
        let mut all = Tally::default();
        let mut days: BTreeMap<i64, Tally> = BTreeMap::new();
        while let Some(row) = rows.next()? {
            let day = days.entry(row.get(0)?).or_default();
            let user = numbers.of(row.get_ref(1)?);
            for tally in [&mut all, day] {
                tally.events += 1;
                tally.users.extend(user);
            }
        }
        let days = days.into_iter().map(|(day, tally)| (day, tally.events_and_users()));
        Ok((all.events_and_users(), days.collect()))
    }

    /// The names of the parameters that the newest events with this name have.
    /// At most `limit` of them, and then the most frequent ones.
    pub fn parameters(&self, range: &Range, name: Option<&str>, limit: usize) -> rusqlite::Result<Vec<String>> {
        self.transaction
            .prepare_cached(&format!(
                "SELECT key FROM (
                    SELECT key FROM events, json_each(parameters) WHERE events.id IN (
                        SELECT id FROM events WHERE {IS_COUNTED} AND name IS ?8 ORDER BY received_at DESC LIMIT 1000
                    ) GROUP BY key ORDER BY count(*) DESC, key LIMIT ?9
                 ) ORDER BY key COLLATE NOCASE"
            ))?
            .query_map(counted!(range, name, limit as i64), |row| row.get(0))?
            .collect()
    }

    /// Counts the events by the values of a parameter, whose name has to be valid.
    pub fn breakdown(
        &self,
        range: &Range,
        name: Option<&str>,
        parameter: &str,
        limit: usize,
    ) -> rusqlite::Result<Breakdown> {
        let path = format!("$.\"{parameter}\"");
        let mut query = self.transaction.prepare_cached(&format!(
            // LIMIT -1 keeps SQLite from flattening the subquery. The GROUP BY sorter
            // then stores only the extracted text, user and value, not the entire JSON.
            // Keep booleans distinct from the numbers 1 and 0.
            "SELECT text, count(*), count(DISTINCT user), count(value), total(value), min(value), max(value)
             FROM (
                SELECT CASE json_type(parameters, ?9) WHEN 'true' THEN 'true' WHEN 'false' THEN 'false'
                         ELSE CAST(json_extract(parameters, ?9) AS TEXT) END AS text, user, value
                FROM events WHERE {IS_COUNTED} AND name IS ?8 LIMIT -1
             )
             GROUP BY text ORDER BY count(*) DESC, text"
        ))?;
        let mut rows = query.query(counted!(range, name, path))?;
        let mut breakdown = Breakdown {
            values: Vec::new(),
            other_values: 0,
            other_count: 0,
            number: None,
        };
        let (mut numbers, mut sum, mut least, mut greatest) = (0, 0.0, f64::INFINITY, f64::NEG_INFINITY);
        while let Some(row) = rows.next()? {
            let count = row.get(1)?;
            if breakdown.values.len() < limit {
                breakdown.values.push(ValueCounts {
                    value: row.get(0)?,
                    count,
                    users: row.get(2)?,
                });
            } else {
                breakdown.other_values += 1;
                breakdown.other_count += count;
            }
            numbers += row.get::<_, i64>(3)?;
            sum += row.get::<_, f64>(4)?;
            least = least.min(row.get::<_, Option<f64>>(5)?.unwrap_or(f64::INFINITY));
            greatest = greatest.max(row.get::<_, Option<f64>>(6)?.unwrap_or(f64::NEG_INFINITY));
        }
        if numbers > 0 {
            breakdown.number = Some(NumberSummary {
                average: sum / numbers as f64,
                least,
                greatest,
            });
        }
        Ok(breakdown)
    }

    /// The most frequent errors first, at most `limit`, and how many others there are.
    pub fn errors(&self, range: &Range, limit: usize) -> rusqlite::Result<(Vec<ErrorCounts>, usize)> {
        #[derive(Default)]
        struct Group {
            tally: Tally,
            versions: HashMap<u64, HashSet<u64>>,
            /// Whether it has a message, when it was sent, and its row.
            latest: (bool, i64, i64),
        }

        let mut query = self.transaction.prepare_cached(&format!(
            "SELECT nullif({ERROR_ID}, ''), user, nullif({VERSION}, ''), ifnull({ERROR_MESSAGE}, '') != '',
                received_at, id
             FROM events WHERE {IS_COUNTED} AND name = ?8"
        ))?;
        let mut rows = query.query(counted!(range, ERROR))?;
        let numbers = Numbers::default();
        let mut version_names: HashMap<u64, String> = HashMap::new();
        let mut groups: HashMap<Option<u64>, Group> = HashMap::new();
        while let Some(row) = rows.next()? {
            let group = groups.entry(numbers.of(row.get_ref(0)?)).or_default();
            let user = numbers.of(row.get_ref(1)?);
            group.tally.events += 1;
            group.tally.users.extend(user);
            if let Some(version) = numbers.of(row.get_ref(2)?) {
                if let Entry::Vacant(entry) = version_names.entry(version) {
                    entry.insert(row.get(2)?);
                }
                group.versions.entry(version).or_default().extend(user);
            }
            group.latest = group.latest.max((row.get(3)?, row.get(4)?, row.get(5)?));
        }

        let mut groups: Vec<_> = groups.into_values().collect();
        groups.sort_unstable_by_key(|group| {
            let [count, users] = group.tally.events_and_users();
            Reverse((count, users, group.latest))
        });
        let hidden = groups.len().saturating_sub(limit);
        // The texts can be long, so only those that are listed are kept.
        let mut texts = self.transaction.prepare_cached(&format!(
            "SELECT nullif({ERROR_ID}, ''), nullif({ERROR_CATEGORY}, ''), nullif({ERROR_MESSAGE}, '')
             FROM events WHERE id = ?1"
        ))?;
        let errors = groups
            .into_iter()
            .take(limit)
            .map(|group| {
                let [count, users] = group.tally.events_and_users();
                let versions = group
                    .versions
                    .into_iter()
                    .map(|(version, users)| (version_names[&version].clone(), users))
                    .collect();
                texts.query_row([group.latest.2], |row| {
                    Ok(ErrorCounts {
                        id: row.get(0)?,
                        category: row.get(1)?,
                        message: row.get(2)?,
                        count,
                        users,
                        versions: most_common(versions, usize::MAX),
                    })
                })
            })
            .collect::<rusqlite::Result<_>>()?;
        Ok((errors, hidden))
    }

    /// At most `limit` of each kind.
    pub fn top_values(&self, range: &Range, limit: usize) -> rusqlite::Result<TopValues> {
        let mut query = self.transaction.prepare_cached(&format!(
            "SELECT user, {VERSION}, {PLATFORM}, {SYSTEM}, {MODEL} FROM events WHERE {IS_COUNTED}"
        ))?;
        let mut rows = query.query(counted!(range))?;
        let numbers = Numbers::default();
        let mut seen = HashSet::new();
        let mut kinds: [HashMap<String, HashSet<u64>>; 3] = Default::default();
        while let Some(row) = rows.next()? {
            let mut values = [None; 5];
            for (index, value) in values.iter_mut().enumerate() {
                *value = numbers.of(row.get_ref(index)?);
            }
            // Nearly all events have the same values as another one of their user.
            let Some(user) = values[0].filter(|_| seen.insert(numbers.0.hash_one(values))) else {
                continue;
            };
            let system = system_name(row.get(2)?, row.get(3)?);
            for (users, value) in kinds.iter_mut().zip([row.get(1)?, system, row.get(4)?]) {
                if let Some(value) = value.filter(|value: &String| !value.is_empty()) {
                    users.entry(value).or_default().insert(user);
                }
            }
        }
        let [versions, systems, models] = kinds.map(|values| most_common(values, limit));
        Ok(TopValues {
            versions,
            systems,
            models,
        })
    }

    /// The versions, platforms and models to choose from, each with the number of its users. Of those who have the
    /// other two values of the segment: the numbers are what a page shows after the choice.
    pub fn segments(&self, range: &Range, limit: usize) -> rusqlite::Result<[Vec<(String, i64)>; 3]> {
        let mut query = self.transaction.prepare_cached(&format!(
            "SELECT user, {VERSION}, {PLATFORM}, {MODEL} FROM events WHERE {IN_RANGE}"
        ))?;
        let mut rows = query.query(params![app_ids(range), range.is_test, range.from, range.to])?;
        let numbers = Numbers::default();
        let segment = &range.segment;
        let chosen = [&segment.version, &segment.platform, &segment.model]
            .map(|value| value.as_ref().map(|value| numbers.of(ValueRef::Text(value.as_bytes()))));
        let mut seen = HashSet::new();
        let mut kinds: [HashMap<String, HashSet<u64>>; 3] = Default::default();
        while let Some(row) = rows.next()? {
            let mut values = [None; 4];
            for (index, value) in values.iter_mut().enumerate() {
                *value = numbers.of(row.get_ref(index)?);
            }
            // Nearly all events have the same values as another one of their user.
            let Some(user) = values[0].filter(|_| seen.insert(numbers.0.hash_one(values))) else {
                continue;
            };
            let fits: [bool; 3] =
                std::array::from_fn(|index| chosen[index].is_none_or(|chosen| chosen == values[index + 1]));
            for (index, users) in kinds.iter_mut().enumerate() {
                if (0..3).all(|other| other == index || fits[other])
                    && let Some(value) = row
                        .get::<_, Option<String>>(index + 1)?
                        .filter(|value| !value.is_empty())
                {
                    users.entry(value).or_default().insert(user);
                }
            }
        }
        Ok(kinds.map(|values| most_common(values, limit)))
    }
}

/// The values that most users have, with their number.
fn most_common(values: HashMap<String, HashSet<u64>>, limit: usize) -> Vec<(String, i64)> {
    let mut values: Vec<_> = values
        .into_iter()
        .map(|(value, users)| (value, users.len() as i64))
        .collect();
    values.sort_unstable_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    values.truncate(limit);
    values
}

/// Some SDKs send "iOS 26" as the version of the system, the one for Kotlin only "16".
fn system_name(platform: Option<String>, system: Option<String>) -> Option<String> {
    let Some(system) = system.filter(|system| !system.is_empty()) else {
        return platform;
    };
    match platform {
        Some(platform) if !platform.is_empty() && system.starts_with(|first: char| first.is_ascii_digit()) => {
            Some(format!("{platform} {system}"))
        }
        _ => Some(system),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Otherwise, pages get many times slower with a large database, but nothing else would show it.
    #[test]
    fn segments_only_need_the_index() {
        let path = std::env::temp_dir().join(format!("plainstats-segments-{}.db", std::process::id()));
        let database = Database::open(path.to_str().unwrap()).unwrap();
        for query in [
            format!("SELECT user, session FROM events WHERE {IS_COUNTED}"),
            format!("SELECT received_at, user, {IN_SEGMENT} FROM events WHERE {IN_RANGE} AND name = 'A'"),
        ] {
            let mut statement = database
                .connection
                .prepare(&format!("EXPLAIN QUERY PLAN {query}"))
                .unwrap();
            let plan: Vec<String> = statement
                .raw_query()
                .mapped(|row| row.get(3))
                .collect::<Result<_, _>>()
                .unwrap();
            let plan = plan.join(", ");
            assert!(plan.contains("COVERING INDEX events_for_overview"), "{plan}");
        }
        drop(database);
        for suffix in ["", "-wal", "-shm"] {
            let _ = fs::remove_file(format!("{}{suffix}", path.display()));
        }
    }

    #[test]
    fn only_old_databases_with_events_lack_indexes() {
        let connection = Connection::open_in_memory().unwrap();
        assert!(!lacks_indexes(&connection).unwrap(), "new");
        connection.execute_batch(include_str!("../tests/v0.1.0.sql")).unwrap();
        assert!(lacks_indexes(&connection).unwrap(), "of the first release");
        connection.execute_batch(SCHEMA).unwrap();
        assert!(lacks_indexes(&connection).unwrap(), "interrupted between the indexes");
        connection
            .execute_batch("CREATE INDEX events_for_overview ON events (app_id)")
            .unwrap();
        assert!(!lacks_indexes(&connection).unwrap(), "updated");
        connection
            .execute_batch("DROP INDEX events_for_overview; DELETE FROM events")
            .unwrap();
        assert!(!lacks_indexes(&connection).unwrap(), "without events");
    }
}
