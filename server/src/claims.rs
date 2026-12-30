//! How long claims last. One that nobody works on ends an hour after the last work, all of a person together.
//!
//! Editors tell every few seconds that somebody is at work. The end that follows from it is kept in memory and goes to the database once
//! it moved by a minute, so that is what a restart can cost at most.

use std::collections::BTreeMap;
use std::sync::{Mutex, MutexGuard, PoisonError};

use rusqlite::{Transaction, params};
use shared::api::CLAIM_LASTS;

/// Seconds that the database may be behind.
const BEHIND: u64 = 60;

/// By person. Only used while the database is locked.
#[derive(Default)]
pub struct Ends(Mutex<BTreeMap<String, u64>>);

impl Ends {
    fn lock(&self) -> MutexGuard<'_, BTreeMap<String, u64>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub fn forget(&self, person: &str) {
        self.lock().remove(person);
    }

    /// Takes out what is over, and gives when the claims of everybody else end.
    pub fn now(&self, tx: &Transaction, now: u64) -> rusqlite::Result<BTreeMap<String, u64>> {
        let mut ends = self.lock();
        let mut rows = tx.prepare("SELECT by, MIN(until) FROM claims GROUP BY by")?;
        let kept: BTreeMap<String, u64> = rows
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
            .collect::<Result<_, _>>()?;
        let later = |(person, end): (String, u64)| {
            let known = ends.get(&person).copied().unwrap_or(0);
            (person, end.max(known))
        };
        let (last, over): (BTreeMap<_, _>, BTreeMap<_, _>) =
            kept.into_iter().map(later).partition(|(_, end)| *end > now);
        for person in over.keys() {
            tx.execute("DELETE FROM claims WHERE by = ?", [person])?;
        }
        ends.retain(|person, _| last.contains_key(person));
        Ok(last)
    }

    /// The same, and afterwards the database is exact.
    pub fn settle(&self, tx: &Transaction, now: u64) -> rusqlite::Result<()> {
        for (person, end) in self.now(tx, now)? {
            write(tx, &person, end, 0)?;
        }
        Ok(())
    }

    /// Somebody was at work `idle` seconds ago. What is over must be out already: work does not bring it back.
    pub fn at_work(
        &self,
        tx: &Transaction,
        person: &str,
        idle: u64,
        now: u64,
    ) -> rusqlite::Result<()> {
        let end = (now + CLAIM_LASTS).saturating_sub(idle);
        let mut ends = self.lock();
        let known = ends.entry(person.to_owned()).or_default();
        *known = end.max(*known);
        write(tx, person, *known, BEHIND)
    }
}

fn write(tx: &Transaction, person: &str, end: u64, behind: u64) -> rusqlite::Result<()> {
    tx.execute(
        "UPDATE claims SET until = ?1 WHERE by = ?2 AND until + ?3 < ?1",
        params![end, person, behind],
    )
    .map(drop)
}
