use std::{
    collections::{HashMap, HashSet},
    time::{SystemTime, UNIX_EPOCH},
};

use rusqlite::{Connection, OpenFlags, OptionalExtension, Row, Transaction, params};
use serde::Deserialize;
use sha2::{Digest, Sha256};

use crate::event::Event;

/// Sent by SDKs when they run on a device for the first time.
const NEW_INSTALL: &str = "TelemetryDeck.Acquisition.newInstallDetected";

/// In milliseconds.
pub const DAY: i64 = 24 * 60 * 60 * 1000;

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
    -- Has every column the overview counts, so SQLite does not read the much larger table.
    CREATE INDEX IF NOT EXISTS events_for_counts ON events (app_id, is_test, received_at, name, user, session);
    DROP INDEX IF EXISTS events_by_app;
    -- Older versions accepted events without knowing their apps.
    INSERT INTO apps (id, namespace, name, store_url)
        SELECT DISTINCT app_id, 'default', app_id, '' FROM events WHERE NOT EXISTS (SELECT 1 FROM apps);
";

/// The connection that writes. Its queries have to be short: everything that is stored waits for them.
pub struct Database {
    connection: Connection,
    salt: String,
}

/// A view of the database that does not change while it is used, and does not block writing.
pub struct Snapshot<'connection> {
    transaction: Transaction<'connection>,
}

/// What can be changed about an app.
#[derive(Deserialize, Default)]
pub struct AppDetails {
    pub namespace: String,
    pub name: String,
    /// May be empty.
    #[serde(default)]
    pub store_url: String,
}

pub struct RegisteredApp {
    pub id: String,
    pub namespace: String,
    pub name: String,
    pub store_url: String,
    /// Milliseconds since 1970.
    pub last_event: Option<i64>,
}

pub struct StoredEvent {
    pub id: i64,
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
}

/// Which events to count.
#[derive(Clone)]
pub struct Range {
    pub app_ids: Vec<String>,
    pub is_test: bool,
    /// Milliseconds since 1970, `to` is not included.
    pub from: i64,
    pub to: i64,
}

#[derive(Clone, Copy, Default)]
pub struct Counts {
    pub players: i64,
    pub sessions: i64,
    pub installs: i64,
}

/// How often events with the same name were sent.
pub struct EventCounts {
    pub name: Option<String>,
    pub count: i64,
    pub players: i64,
}

impl Database {
    pub fn open(path: &str) -> rusqlite::Result<Self> {
        let connection = Connection::open(path)?;
        connection.pragma_update(None, "journal_mode", "WAL")?;
        // Events are confirmed to the SDK after the commit, so a commit has to survive a power cut.
        connection.pragma_update(None, "synchronous", "FULL")?;
        connection.execute_batch(SCHEMA)?;

        let stored = connection
            .query_row("SELECT value FROM settings WHERE key = 'salt'", [], |row| row.get(0))
            .optional()?;
        let salt = match stored {
            Some(salt) => salt,
            None => {
                let mut bytes = [0; 32];
                getrandom::fill(&mut bytes).expect("the system provides random numbers");
                let salt = hex::encode(bytes);
                connection.execute("INSERT INTO settings (key, value) VALUES ('salt', ?1)", [&salt])?;
                salt
            }
        };
        Ok(Self { connection, salt })
    }

    /// Stores all events or none. Events that are already stored are skipped.
    pub fn insert(&mut self, events: &[Event]) -> rusqlite::Result<()> {
        let stored_at = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |time| time.as_millis() as i64);
        // Two equal events in one batch are not a mistake: a game can send them in the same millisecond.
        let mut repetitions: HashMap<&str, u32> = HashMap::new();
        let transaction = self.connection.transaction()?;
        {
            let mut insert = transaction.prepare_cached(
                "INSERT INTO events (fingerprint, app_id, user, session, name, received_at, stored_at, is_test, value, parameters)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10) ON CONFLICT (fingerprint) DO NOTHING",
            )?;
            for event in events {
                let repetition = repetitions.entry(&event.source).or_default();
                let fingerprint = Sha256::new()
                    .chain_update(repetition.to_le_bytes())
                    .chain_update(&event.source)
                    .finalize();
                *repetition += 1;
                // Hashed again, so the database cannot be matched against identifiers from elsewhere.
                let user = Sha256::new()
                    .chain_update(&event.user)
                    .chain_update(&self.salt)
                    .finalize();
                insert.execute(params![
                    &fingerprint[..],
                    event.app_id,
                    hex::encode(user),
                    event.session,
                    event.name,
                    event.received_at,
                    stored_at,
                    event.is_test,
                    event.value,
                    serde_json::Value::Object(event.parameters.clone()).to_string(),
                ])?;
            }
        }
        transaction.commit()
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

    /// Deletes an app and its events. Returns false if there is no app with this ID and name.
    pub fn delete_app(&mut self, id: &str, name: &str) -> rusqlite::Result<bool> {
        let transaction = self.connection.transaction()?;
        let deleted = transaction.execute("DELETE FROM apps WHERE id = ?1 AND name = ?2", [id, name])?;
        if deleted > 0 {
            transaction.execute("DELETE FROM events WHERE app_id = ?1", [id])?;
        }
        transaction.commit()?;
        Ok(deleted > 0)
    }

    /// An app of the events that is not registered.
    pub fn unknown_app(&self, events: &[Event]) -> rusqlite::Result<Option<String>> {
        let ids: HashSet<&str> = events.iter().map(|event| event.app_id.as_str()).collect();
        let mut find = self
            .connection
            .prepare_cached("SELECT EXISTS (SELECT 1 FROM apps WHERE id = ?1)")?;
        for id in ids {
            if !find.query_row([id], |row| row.get::<_, bool>(0))? {
                return Ok(Some(id.to_owned()));
            }
        }
        Ok(None)
    }
}

/// Runs queries on a connection of their own, so they can take long.
pub fn read<T>(path: &str, run: impl FnOnce(&Snapshot) -> rusqlite::Result<T>) -> rusqlite::Result<T> {
    let mut connection = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    let transaction = connection.transaction()?;
    run(&Snapshot { transaction })
}

/// With the parameters app IDs, test mode, from and to.
/// A list of apps, even if it has all of them, lets SQLite use the index for the dates too.
const IN_RANGE: &str = "app_id IN (SELECT value FROM json_each(?1)) AND is_test = ?2
    AND received_at >= ?3 AND received_at < ?4";

fn app_ids(range: &Range) -> String {
    serde_json::Value::from(range.app_ids.clone()).to_string()
}

impl Snapshot<'_> {
    /// Events stored after the one with the given ID, the newest first.
    pub fn latest(&self, filter: &Filter, after: i64, limit: u32) -> rusqlite::Result<Vec<StoredEvent>> {
        self.transaction
            .prepare_cached(
                "SELECT events.id, apps.name, user, session, events.name, received_at, is_test, value, parameters
                 FROM events JOIN apps ON apps.id = app_id
                 WHERE events.id > ?1 AND (?2 IS NULL OR app_id = ?2) AND (?3 IS NULL OR is_test = ?3)
                 ORDER BY events.id DESC LIMIT ?4",
            )?
            .query_map(params![after, filter.app_id, filter.is_test, limit], |row: &Row| {
                Ok(StoredEvent {
                    id: row.get(0)?,
                    app: row.get(1)?,
                    user: row.get(2)?,
                    session: row.get(3)?,
                    name: row.get(4)?,
                    received_at: row.get(5)?,
                    is_test: row.get(6)?,
                    value: row.get(7)?,
                    parameters: row.get(8)?,
                })
            })?
            .collect()
    }

    /// All apps by name.
    pub fn apps(&self) -> rusqlite::Result<Vec<RegisteredApp>> {
        self.transaction
            .prepare_cached(
                "SELECT id, namespace, name, store_url, nullif(max(
                    ifnull((SELECT max(received_at) FROM events WHERE app_id = apps.id AND is_test = 0), 0),
                    ifnull((SELECT max(received_at) FROM events WHERE app_id = apps.id AND is_test = 1), 0)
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

    pub fn count_events(&self, app_id: &str) -> rusqlite::Result<i64> {
        self.transaction
            .prepare_cached("SELECT count(*) FROM events WHERE app_id = ?1")?
            .query_row([app_id], |row| row.get(0))
    }

    /// Counts for the whole range. Not the sum of the days: a player can come back on another day.
    pub fn totals(&self, range: &Range) -> rusqlite::Result<Counts> {
        let days = self.count(range, "0")?;
        Ok(days.first().map_or_else(Counts::default, |(_, counts)| *counts))
    }

    /// Counts per day in UTC, as days since 1970. Days without events are left out.
    pub fn daily(&self, range: &Range) -> rusqlite::Result<Vec<(i64, Counts)>> {
        self.count(range, &format!("received_at / {DAY}"))
    }

    /// Whether there is anything to count.
    pub fn has_events(&self, range: &Range) -> rusqlite::Result<bool> {
        self.transaction
            .prepare_cached(&format!("SELECT EXISTS (SELECT 1 FROM events WHERE {IN_RANGE})"))?
            .query_row(params![app_ids(range), range.is_test, range.from, range.to], |row| {
                row.get(0)
            })
    }

    /// The most frequent first.
    pub fn events(&self, range: &Range) -> rusqlite::Result<Vec<EventCounts>> {
        self.transaction
            .prepare_cached(&format!(
                "SELECT name, count(*), count(DISTINCT user) FROM events WHERE {IN_RANGE}
                 GROUP BY name ORDER BY count(*) DESC, name"
            ))?
            .query_map(params![app_ids(range), range.is_test, range.from, range.to], |row| {
                Ok(EventCounts {
                    name: row.get(0)?,
                    count: row.get(1)?,
                    players: row.get(2)?,
                })
            })?
            .collect()
    }

    fn count(&self, range: &Range, group: &str) -> rusqlite::Result<Vec<(i64, Counts)>> {
        self.transaction
            .prepare_cached(&format!(
                "SELECT {group} AS day, count(DISTINCT user), count(DISTINCT session), count(*) FILTER (WHERE name = ?5)
                 FROM events WHERE {IN_RANGE}
                 GROUP BY day ORDER BY day"
            ))?
            .query_map(
                params![app_ids(range), range.is_test, range.from, range.to, NEW_INSTALL],
                |row| {
                    Ok((
                        row.get(0)?,
                        Counts {
                            players: row.get(1)?,
                            sessions: row.get(2)?,
                            installs: row.get(3)?,
                        },
                    ))
                },
            )?
            .collect()
    }
}
