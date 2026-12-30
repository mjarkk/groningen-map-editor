//! The SQLite file. Everything the server knows is in it.

use std::path::Path;
use std::str::FromStr;

use rusqlite::types::{Assign, FromSql, FromSqlError, FromSqlResult, ToSql, ValueRef};
use rusqlite::{Connection, OpenFlags, OptionalExtension, Transaction, params};
use shared::api::{Area, Role, Sha};
use shared::grid::Place;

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
CREATE TRIGGER area_set AFTER UPDATE ON settings WHEN NEW.name = 'area' BEGIN UPDATE changed SET number = number + 1; END;
PRAGMA user_version = 1;
";

/// The map as it was first divided (x 16975 to 16987, y 10635 to 10646) and two tiles around it.
const FIRST_AREA: Area = Area {
    x: [16973, 16989],
    y: [10633, 10648],
};

pub fn open(path: &Path) -> Result<Connection, String> {
    let mut db = Connection::open(path).map_err(|e| e.to_string())?;
    prepare(&mut db).map_err(|e| e.to_string())?;
    match db.query_row("PRAGMA user_version", [], |row| row.get(0)) {
        Ok(1) => Ok(db),
        Ok(other) => Err(format!("it has format {other}, made by a newer server")),
        Err(e) => Err(e.to_string()),
    }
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
        set_area(&tx, &FIRST_AREA)?;
    }
    tx.commit()
}

pub fn begin(db: &mut Connection) -> rusqlite::Result<Transaction<'_>> {
    db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
}

pub fn changed(tx: &Transaction) -> rusqlite::Result<u64> {
    tx.query_row("SELECT number FROM changed", [], |row| row.get(0))
}

/// At the start of the server: a number beyond all that were given out before, also when the database is an older copy.
pub fn leap(tx: &Transaction, now: u64) -> rusqlite::Result<()> {
    let text = "UPDATE changed SET number = MAX(number + 1, ? * 1000)";
    tx.execute(text, [now]).map(drop)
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

pub fn area(tx: &Transaction) -> rusqlite::Result<Area> {
    let text = setting(tx, "area")?.unwrap_or_default();
    Ok(serde_json::from_str(&text).unwrap_or(FIRST_AREA))
}

pub fn set_area(tx: &Transaction, area: &Area) -> rusqlite::Result<()> {
    let text = serde_json::to_string(area).expect("numbers can be written");
    set(tx, "area", &text)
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
