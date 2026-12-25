-- A database written by Plainstats 0.1.0, as shown by "sqlite3 plainstats.db .dump". Do not update it: it stands for those that exist.
PRAGMA foreign_keys=OFF;
BEGIN TRANSACTION;
CREATE TABLE settings (
        key TEXT PRIMARY KEY,
        value TEXT NOT NULL
    ) STRICT;
INSERT INTO settings VALUES('salt','db9b393ac79dd3e754c690b69dc585af667aaa4d3d805dc0ade5185da90bb8c8');
CREATE TABLE sessions (
        hash BLOB PRIMARY KEY,
        expires_at INTEGER NOT NULL
    ) STRICT;
CREATE TABLE apps (
        id TEXT PRIMARY KEY,
        namespace TEXT NOT NULL,
        name TEXT NOT NULL,
        store_url TEXT NOT NULL
    ) STRICT;
INSERT INTO apps VALUES('ABC','com.example','First game','');
CREATE TABLE events (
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
INSERT INTO events VALUES(1,x'c5a15f0516e93c87565ae0a09c82437f6e1d75693c8cc50d15b953b12a41eed7','ABC','e8985fa9c6ca3e629e1256434b3149572f8f1139ab059a14646c26a60b13906c','S1','Twice',1797998706789,1798182388504,1,42.5,'{"Level.number":3}');
INSERT INTO events VALUES(2,x'44adcc51830cfc98f09b2152b2d9ac678c49173e142c37d9b64223e6802f2ee6','ABC','e8985fa9c6ca3e629e1256434b3149572f8f1139ab059a14646c26a60b13906c','S1','Twice',1797998706789,1798182388504,1,42.5,'{"Level.number":3}');
INSERT INTO events VALUES(3,x'716fca905bdaa0dcd29325f7139800353567b09553f7969126c12375f3f94dad','ABC','e8985fa9c6ca3e629e1256434b3149572f8f1139ab059a14646c26a60b13906c','S1','Once',1797998706789,1798182388504,1,42.5,'{"Level.number":3}');
CREATE INDEX events_for_counts ON events (app_id, is_test, received_at, name, user, session);
COMMIT;
