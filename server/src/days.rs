//! What everybody published, downloaded and uploaded, by day in UTC, for each day on which they were active.
//!
//! Files do not pass through here. A download counts when its address is given out, so one that is broken off counts whole, and again when it is
//! asked for again. An upload counts when it is found in the storage.

use rusqlite::{Transaction, params};
use shared::api::{ActiveDay, LAST_DAYS};

const DAY: u64 = 86_400;

/// Without any bytes it only remembers that this person was active then. The owner is nobody in `people` and is not counted.
pub fn count(
    tx: &Transaction,
    person: &str,
    at: u64,
    downloaded: u64,
    uploaded: u64,
) -> rusqlite::Result<()> {
    // Editors tell every few seconds that somebody works: without the last line each of those would write to the disk.
    tx.execute(
        "INSERT INTO active_days (name, day, downloaded, uploaded) SELECT name, ?, ?, ? FROM people WHERE name = ?
         ON CONFLICT DO UPDATE SET downloaded = downloaded + excluded.downloaded, uploaded = uploaded + excluded.uploaded
         WHERE excluded.downloaded + excluded.uploaded > 0",
        params![at / DAY * DAY, downloaded, uploaded, person],
    )
    .map(drop)
}

/// Newest first.
pub fn last(tx: &Transaction, person: &str) -> rusqlite::Result<Vec<ActiveDay>> {
    let mut rows = tx.prepare_cached(
        "SELECT day, downloaded, uploaded,
             (SELECT COUNT(*) FROM versions WHERE name = by AND at >= day AND at < day + ?3 AND restored_from IS NULL
                 AND NOT EXISTS (SELECT 1 FROM conversions c WHERE c.tile = versions.tile AND c.version = versions.version))
         FROM active_days WHERE name = ?1 ORDER BY day DESC LIMIT ?2",
    )?;
    rows.query_map(params![person, LAST_DAYS, DAY], |row| {
        Ok(ActiveDay {
            day: row.get(0)?,
            downloaded: row.get(1)?,
            uploaded: row.get(2)?,
            published: row.get(3)?,
        })
    })?
    .collect()
}
