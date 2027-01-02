//! The SQLite file. Everything the server knows is in it.

use std::path::Path;
use std::str::FromStr;

use rusqlite::types::{Assign, FromSql, FromSqlError, FromSqlResult, ToSql, ValueRef};
use rusqlite::{Connection, OpenFlags, OptionalExtension, Transaction, params};
use shared::api::{Role, Sha};
use shared::grid::Place;
use shared::tile::FORMAT;

const SCHEMA: &str = "
CREATE TABLE people (
    name TEXT PRIMARY KEY COLLATE NOCASE,
    role TEXT NOT NULL,
    token BLOB NOT NULL UNIQUE,
    since INTEGER NOT NULL,
    last_seen INTEGER
) STRICT;
CREATE TABLE claims (
    tile TEXT PRIMARY KEY,
    by TEXT NOT NULL,
    since INTEGER NOT NULL,
    until INTEGER NOT NULL,
    note TEXT
) STRICT;
-- Announced files. `deleting`: is being taken out of the storage right now.
CREATE TABLE blobs (
    sha256 TEXT PRIMARY KEY,
    size INTEGER NOT NULL,
    announced INTEGER NOT NULL,
    verified INTEGER NOT NULL DEFAULT 0,
    deleting INTEGER NOT NULL DEFAULT 0
) STRICT;
CREATE TABLE versions (
    tile TEXT NOT NULL,
    version INTEGER NOT NULL,
    manifest TEXT NOT NULL REFERENCES blobs,
    by TEXT NOT NULL,
    at INTEGER NOT NULL,
    note TEXT NOT NULL,
    restored_from INTEGER,
    PRIMARY KEY (tile, version)
) STRICT, WITHOUT ROWID;
-- What a version needs, its manifest included.
CREATE TABLE version_blobs (
    sha256 TEXT NOT NULL REFERENCES blobs,
    tile TEXT NOT NULL,
    version INTEGER NOT NULL,
    PRIMARY KEY (tile, version, sha256),
    FOREIGN KEY (tile, version) REFERENCES versions
) STRICT, WITHOUT ROWID;
CREATE INDEX blob_needed ON version_blobs (sha256);
CREATE TABLE settings (name TEXT PRIMARY KEY, value TEXT NOT NULL) STRICT;
-- One row: another number after every change of what `GET /tiles` gives.
CREATE TABLE changed (number INTEGER NOT NULL) STRICT;
INSERT INTO changed VALUES (0);
CREATE TRIGGER claim_made AFTER INSERT ON claims BEGIN UPDATE changed SET number = number + 1; END;
-- Not `until`: that a claim lasts longer is told with every presence.
CREATE TRIGGER claim_renewed AFTER UPDATE OF tile, by, since, note ON claims BEGIN UPDATE changed SET number = number + 1; END;
CREATE TRIGGER claim_ended AFTER DELETE ON claims BEGIN UPDATE changed SET number = number + 1; END;
CREATE TRIGGER version_made AFTER INSERT ON versions BEGIN UPDATE changed SET number = number + 1; END;
PRAGMA user_version = 1;
";

/// What came after format 1. Only new tables, which a server from before does not look at, so it can still open the database.
const ADDED: &str = "
CREATE TABLE IF NOT EXISTS feedback (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    x REAL NOT NULL,
    y REAL NOT NULL,
    z REAL NOT NULL,
    text TEXT NOT NULL,
    by TEXT NOT NULL,
    at INTEGER NOT NULL,
    resolved_by TEXT,
    resolved_at INTEGER,
    resolved_note TEXT
) STRICT;
-- One row, as `changed`, for what `GET /feedback` gives.
CREATE TABLE IF NOT EXISTS feedback_changed (number INTEGER NOT NULL) STRICT;
INSERT INTO feedback_changed SELECT 0 WHERE NOT EXISTS (SELECT 1 FROM feedback_changed);
CREATE TRIGGER IF NOT EXISTS feedback_made AFTER INSERT ON feedback BEGIN UPDATE feedback_changed SET number = number + 1; END;
CREATE TRIGGER IF NOT EXISTS feedback_resolved AFTER UPDATE ON feedback BEGIN UPDATE feedback_changed SET number = number + 1; END;
CREATE TRIGGER IF NOT EXISTS feedback_deleted AFTER DELETE ON feedback BEGIN UPDATE feedback_changed SET number = number + 1; END;
CREATE TABLE IF NOT EXISTS active_days (
    name TEXT NOT NULL COLLATE NOCASE REFERENCES people ON DELETE CASCADE,
    day INTEGER NOT NULL,
    downloaded INTEGER NOT NULL,
    uploaded INTEGER NOT NULL,
    PRIMARY KEY (name, day)
) STRICT, WITHOUT ROWID;
-- Lists of tiles that are in the current format. One of which that is not known here waits for `convert.rs`.
CREATE TABLE IF NOT EXISTS current_lists (manifest TEXT PRIMARY KEY REFERENCES blobs) STRICT, WITHOUT ROWID;
-- Versions that have the content of another one, in the current format.
CREATE TABLE IF NOT EXISTS conversions (
    tile TEXT NOT NULL,
    version INTEGER NOT NULL,
    converted_from INTEGER NOT NULL,
    PRIMARY KEY (tile, version),
    FOREIGN KEY (tile, version) REFERENCES versions
) STRICT, WITHOUT ROWID;
-- Designs of signs, by the name that signs in tiles ask for. None is ever deleted.
CREATE TABLE IF NOT EXISTS signs (
    name TEXT PRIMARY KEY,
    version INTEGER NOT NULL,
    retired INTEGER NOT NULL DEFAULT 0
) STRICT, WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS sign_versions (
    name TEXT NOT NULL REFERENCES signs,
    version INTEGER NOT NULL,
    design TEXT NOT NULL,
    by TEXT NOT NULL,
    at INTEGER NOT NULL,
    PRIMARY KEY (name, version)
) STRICT;
-- One row, as `changed`, for what `GET /signs` gives.
CREATE TABLE IF NOT EXISTS signs_changed (number INTEGER NOT NULL) STRICT;
INSERT INTO signs_changed SELECT 0 WHERE NOT EXISTS (SELECT 1 FROM signs_changed);
CREATE TRIGGER IF NOT EXISTS sign_saved AFTER INSERT ON sign_versions BEGIN UPDATE signs_changed SET number = number + 1; END;
CREATE TRIGGER IF NOT EXISTS sign_retired AFTER UPDATE OF retired ON signs BEGIN UPDATE signs_changed SET number = number + 1; END;
";

pub fn open(path: &Path) -> Result<Connection, String> {
    let mut db = Connection::open(path).map_err(|e| e.to_string())?;
    prepare(&mut db).map_err(|e| e.to_string())?;
    match db.query_row("PRAGMA user_version", [], |row| row.get(0)) {
        Ok(1) => Ok(db),
        Ok(other) => Err(format!("it has format {other}, made by a newer server")),
        Err(e) => Err(e.to_string()),
    }
}

/// As it is, also while a server uses it, and one from before: nothing is made or changed.
pub fn open_to_look(path: &Path) -> Result<Connection, String> {
    // Not read-only: SQLite then cannot see the changes beside a database that no server has open.
    let db = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_WRITE)
        .map_err(|e| format!("{}: {e}", path.display()))?;
    db.pragma_update(None, "query_only", true)
        .map_err(|e| e.to_string())?;
    Ok(db)
}

/// Copies the database to a new file. Others may go on using it meanwhile.
pub fn backup(from: &Path, to: &Path) -> Result<(), String> {
    let within = |e: rusqlite::Error| format!("{}: {e}", from.display());
    // Without `CREATE`, a wrong name does not make an empty database.
    let db =
        Connection::open_with_flags(from, OpenFlags::SQLITE_OPEN_READ_WRITE).map_err(within)?;
    let to = to
        .to_str()
        .ok_or("the name of the file is not plain text")?;
    db.execute("VACUUM INTO ?", [to]).map_err(within)?;
    Ok(())
}

pub fn backup_into(from: &Path, to: &mut impl std::io::Write) -> Result<(), String> {
    let folder = from.parent().unwrap_or(Path::new("."));
    let copy = tempfile::NamedTempFile::new_in(folder).map_err(|e| e.to_string())?;
    backup(from, copy.path())?;
    let mut whole = std::fs::File::open(copy.path()).map_err(|e| e.to_string())?;
    std::io::copy(&mut whole, to).map_err(|e| e.to_string())?;
    to.flush().map_err(|e| e.to_string())
}

fn prepare(db: &mut Connection) -> rusqlite::Result<()> {
    db.busy_timeout(std::time::Duration::from_secs(10))?;
    db.pragma_update(None, "journal_mode", "WAL")?;
    // A version that was confirmed must still be there after a power cut.
    db.pragma_update(None, "synchronous", "FULL")?;
    db.pragma_update(None, "foreign_keys", true)?;
    let tx = begin(db)?;
    let format: u32 = tx.query_row("PRAGMA user_version", [], |row| row.get(0))?;
    if format == 0 {
        tx.execute_batch(SCHEMA)?;
    }
    if format <= 1 {
        tx.execute_batch(ADDED)?;
    }
    // Which lists are in the current format is another question when that format is another one.
    if setting(&tx, "format")?.as_deref() != Some(FORMAT) {
        tx.execute("DELETE FROM current_lists", [])?;
        set(&tx, "format", FORMAT)?;
    }
    tx.commit()
}

pub fn begin(db: &mut Connection) -> rusqlite::Result<Transaction<'_>> {
    db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
}

pub fn changed(tx: &Transaction) -> rusqlite::Result<u64> {
    tx.query_row("SELECT number FROM changed", [], |row| row.get(0))
}

/// For what `GET /tiles` gives and no trigger sees.
pub fn change(tx: &Transaction) -> rusqlite::Result<()> {
    tx.execute("UPDATE changed SET number = number + 1", [])
        .map(drop)
}

pub fn feedback_changed(tx: &Transaction) -> rusqlite::Result<u64> {
    tx.query_row("SELECT number FROM feedback_changed", [], |row| row.get(0))
}

pub fn signs_changed(tx: &Transaction) -> rusqlite::Result<u64> {
    tx.query_row("SELECT number FROM signs_changed", [], |row| row.get(0))
}

/// At the start of the server: a number beyond all that were given out before, also when the database is an older copy.
pub fn leap(tx: &Transaction, now: u64) -> rusqlite::Result<()> {
    for table in ["changed", "feedback_changed", "signs_changed"] {
        let text = format!("UPDATE {table} SET number = MAX(number + 1, ? * 1000)");
        tx.execute(&text, [now])?;
    }
    Ok(())
}

pub fn setting(tx: &Transaction, name: &str) -> rusqlite::Result<Option<String>> {
    tx.query_row("SELECT value FROM settings WHERE name = ?", [name], |row| {
        row.get(0)
    })
    .optional()
}

pub fn set(tx: &Transaction, name: &str, value: &str) -> rusqlite::Result<()> {
    let text =
        "INSERT INTO settings VALUES (?, ?) ON CONFLICT DO UPDATE SET value = excluded.value";
    tx.execute(text, params![name, value]).map(drop)
}

/// A value of `shared` in a column with text.
pub struct Text<T>(pub T);

pub trait Column: Sized {
    fn write(&self) -> String;
    fn read(text: &str) -> Option<Self>;
}

impl Column for Place {
    fn write(&self) -> String {
        self.to_string()
    }
    fn read(text: &str) -> Option<Self> {
        Self::from_str(text).ok()
    }
}

impl Column for Sha {
    fn write(&self) -> String {
        self.to_string()
    }
    fn read(text: &str) -> Option<Self> {
        Self::new(text)
    }
}

impl Column for Role {
    fn write(&self) -> String {
        match self {
            Self::Viewer => "viewer",
            Self::Member => "member",
            Self::Admin => "admin",
        }
        .into()
    }
    fn read(text: &str) -> Option<Self> {
        [Self::Viewer, Self::Member, Self::Admin]
            .into_iter()
            .find(|role| role.write() == text)
    }
}

/// A design of signs, as JSON.
impl Column for serde_json::Value {
    fn write(&self) -> String {
        self.to_string()
    }
    fn read(text: &str) -> Option<Self> {
        serde_json::from_str(text).ok()
    }
}

impl<T: Column> ToSql for Text<&T> {
    fn to_sql(&self, to: Assign) -> rusqlite::Result<()> {
        self.0.write().into_sql(to)
    }
}

impl<T: Column> FromSql for Text<T> {
    fn column_result(value: ValueRef<'_>) -> FromSqlResult<Self> {
        let text = value.as_str()?;
        T::read(text)
            .map(Self)
            .ok_or_else(|| FromSqlError::Other(format!("{text:?} does not belong here").into()))
    }
}

#[cfg(test)]
mod format_tests {
    use super::*;

    #[test]
    fn a_new_format_makes_all_lists_wait_again() {
        let mut db = Connection::open_in_memory().unwrap();
        prepare(&mut db).unwrap();
        let listed = |db: &Connection| {
            let count = "SELECT COUNT(*) FROM current_lists";
            db.query_row(count, [], |r| r.get::<_, u32>(0)).unwrap()
        };
        db.execute_batch("INSERT INTO blobs (sha256, size, announced) VALUES ('a', 1, 0); INSERT INTO current_lists VALUES ('a');")
            .unwrap();
        prepare(&mut db).unwrap();
        assert_eq!(listed(&db), 1);
        db.execute("UPDATE settings SET value = 'groningen-tile-2' WHERE name = 'format'", []).unwrap();
        prepare(&mut db).unwrap();
        assert_eq!(listed(&db), 0);
    }
}
