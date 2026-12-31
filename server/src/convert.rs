//! Tiles in the format of before are converted to the current one: by themselves and one at a time, while everything else goes on. Until that is
//! done nobody can claim or publish them.
//!
//! Only the list of a tile changes. The new one becomes the next version, marked as a conversion, so that editors that have the version before
//! it know that they have this one too. All versions of before stay.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

use rusqlite::{Connection, OptionalExtension, Transaction, params};
use shared::api::{Blob, LARGEST_BLOB, Sha};
use shared::grid::Place;
use shared::old::{self, Left};
use shared::tile::{FORMAT, format_of};

use crate::api::Fault;
use crate::app::App;
use crate::blobs;
use crate::db::{self, Text};
use crate::lists::{self, Unpacked};
use crate::sign::sha256;
use crate::storage::Storage;

/// Until the next try when the storage did not answer; doubles every time.
const PAUSE: Duration = Duration::from_secs(30);
const LONGEST: Duration = Duration::from_secs(3600);
/// As the editor packs them, so that the same content is the same file.
const LEVEL: i32 = 9;

/// Lists that cannot be converted, and why. A next start tries again: that may be a server that can.
#[derive(Default)]
pub struct Problems(Mutex<BTreeMap<Sha, String>>);

impl Problems {
    pub fn of(&self, list: &Sha) -> Option<String> {
        let all = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        all.get(list).cloned()
    }

    fn add(&self, list: Sha, reason: String) {
        let mut all = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        all.insert(list, reason);
    }
}

#[derive(Debug)]
pub enum Trouble {
    /// It would go wrong the next time too.
    Content(String),
    Later(Box<Fault>),
}

impl From<Fault> for Trouble {
    fn from(fault: Fault) -> Self {
        Self::Later(Box::new(fault))
    }
}

enum Found {
    Current,
    Old { packed: Vec<u8>, left: Left },
}

/// What a stored list is, and what becomes of it. An error is about its content.
fn look(packed: &[u8], place: Place) -> Result<Found, String> {
    let list = match lists::unpack(packed) {
        Unpacked::List(list) => list,
        Unpacked::TooLarge => return Err("it is too large when unpacked".into()),
        Unpacked::Damaged => return Err("it cannot be unpacked".into()),
    };
    if format_of(&list).is_some_and(|f| f == FORMAT) {
        return Ok(Found::Current);
    }
    let (new, left) = old::tile(&list, place)?;
    drop(list);
    if !left.unknown.is_empty() {
        let what = old::listed(&left.unknown);
        return Err(format!("it has something that would get lost: {what}"));
    }
    let text = serde_json::to_vec(&new).map_err(|e| e.to_string())?;
    let packed = zstd::encode_all(&text[..], LEVEL).map_err(|e| e.to_string())?;
    if packed.len() as u64 > LARGEST_BLOB {
        return Err("it would become too large".into());
    }
    Ok(Found::Old { packed, left })
}

async fn look_apart(packed: Vec<u8>, place: Place) -> Result<Found, String> {
    tokio::task::spawn_blocking(move || look(&packed, place))
        .await
        .unwrap_or_else(|_| Err("it made the server stumble; the log says where".into()))
}

/// A list with this content in the current format, which is in the storage from then on; the same one when it already is.
pub async fn current(app: &App, place: Place, list: &Sha) -> Result<(Sha, Left), Trouble> {
    let packed = app.storage.read(list, app.now()).await;
    let packed = packed.map_err(|e| Fault::storage(&e))?;
    let (packed, left) = match look_apart(packed, place).await.map_err(Trouble::Content)? {
        Found::Current => return Ok((list.clone(), Left::default())),
        Found::Old { packed, left } => (packed, left),
    };
    let blob = Blob {
        sha256: Sha::of_digest(&sha256(&packed)),
        size: packed.len() as u64,
    };
    let new = blob.clone();
    if app
        .change(move |tx, now| blobs::announce(tx, &new, now))
        .await?
    {
        let written = app.storage.write(&blob, packed, app.now()).await;
        written.map_err(|e| Fault::storage(&e))?;
        let new = blob.clone();
        app.change(move |tx, _| Ok(blobs::set_verified(tx, &new)?))
            .await?;
    }
    Ok((blob.sha256, left))
}

/// Notes that a list which is becoming a version is in the current format.
pub fn is_current(tx: &Transaction, list: &Sha) -> rusqlite::Result<()> {
    let text = "INSERT INTO current_lists VALUES (?) ON CONFLICT DO NOTHING";
    tx.execute(text, [Text(list)]).map(drop)
}

/// Gives a new version the files of another one, with `list` in the place of the list that had.
pub fn copy_files(
    tx: &Transaction,
    (tile, from): (Place, u32),
    to: u32,
    list: &Sha,
) -> rusqlite::Result<()> {
    tx.execute(
        "INSERT INTO version_blobs (tile, version, sha256)
         SELECT f.tile, ?3, f.sha256 FROM version_blobs f JOIN versions v USING (tile, version)
         WHERE tile = ?1 AND version = ?2 AND f.sha256 <> v.manifest
         UNION SELECT ?1, ?3, ?4",
        params![Text(&tile), from, to, Text(list)],
    )
    .map(drop)
}

/// The current version of a tile.
#[derive(Clone)]
struct Current {
    tile: Place,
    version: u32,
    list: Sha,
}

const NEWEST: &str = "SELECT v.tile, v.version, v.manifest FROM versions v
    WHERE v.version = (SELECT MAX(version) FROM versions WHERE tile = v.tile)";

fn newest(db: &Connection, and: &str) -> rusqlite::Result<Vec<Current>> {
    let mut rows = db.prepare(&format!("{NEWEST} {and}"))?;
    let one = |row: &rusqlite::Row| {
        Ok(Current {
            tile: row.get::<_, Text<Place>>(0)?.0,
            version: row.get(1)?,
            list: row.get::<_, Text<Sha>>(2)?.0,
        })
    };
    rows.query_map([], one)?.collect()
}

/// Makes the conversion of a tile its next version. None when somebody made another version meanwhile.
async fn convert(app: &App, of: Current) -> Result<Option<Left>, Trouble> {
    let (list, left) = current(app, of.tile, &of.list).await?;
    let done = app.change(move |tx, _| {
        let Current { tile, version, list: before } = of;
        let last: Option<u32> = tx
            .query_row("SELECT MAX(version) FROM versions WHERE tile = ?", [Text(&tile)], |row| row.get(0))
            .optional()?;
        if last != Some(version) {
            return Ok(None);
        }
        is_current(tx, &list)?;
        if list == before {
            // An older server let it in.
            db::change(tx)?;
            return Ok(Some(left));
        }
        let new = version + 1;
        tx.execute(
            "INSERT INTO versions (tile, version, manifest, by, at, note)
             SELECT tile, ?3, ?4, by, at, note FROM versions WHERE tile = ?1 AND version = ?2",
            params![Text(&tile), version, new, Text(&list)],
        )?;
        copy_files(tx, (tile, version), new, &list)?;
        tx.execute("INSERT INTO conversions VALUES (?, ?, ?)", params![Text(&tile), new, version])?;
        println!("converted {tile}: version {version} is version {new} in the format {FORMAT}");
        Ok(Some(left))
    });
    Ok(done.await?)
}

/// Goes over all tiles that wait, those that somebody has claimed first. Gives how many have to be tried again.
pub async fn once(app: &App) -> Result<usize, Fault> {
    let start = Instant::now();
    let share = app.clone();
    let waiting = app.change(move |tx, now| {
        share.ends.settle(tx, now)?;
        let mut all = newest(
            tx,
            "AND NOT EXISTS (SELECT 1 FROM current_lists WHERE manifest = v.manifest)
             ORDER BY NOT EXISTS (SELECT 1 FROM claims c WHERE c.tile = v.tile), v.tile",
        )?;
        all.retain(|c| share.problems.of(&c.list).is_none());
        Ok(all)
    });
    let waiting = waiting.await?;
    if waiting.is_empty() {
        return Ok(0);
    }
    println!("{} tiles are not in the format {FORMAT} yet; converting them", waiting.len());
    let (mut done, mut again, mut left) = (0, 0, Left::default());
    for of in waiting {
        let (tile, list) = (of.tile, of.list.clone());
        match convert(app, of).await {
            Ok(None) => {}
            Ok(Some(more)) => {
                done += 1;
                left.add(more);
            }
            // The reason is in the log already.
            Err(Trouble::Later(_)) => again += 1,
            Err(Trouble::Content(reason)) => {
                eprintln!("{tile} cannot be converted, so nobody can work on it: {reason}");
                app.problems.add(list, reason);
                app.change(|tx, _| Ok(db::change(tx)?)).await?;
            }
        }
    }
    println!("converted {done} tiles in {:.0} s", start.elapsed().as_secs_f32());
    if !left.meaningless.is_empty() {
        println!("left out what only the game used: {}", old::listed(&left.meaningless));
    }
    Ok(again)
}

/// Ends when there is nothing left to convert.
pub async fn run(app: App) {
    let mut pause = PAUSE;
    loop {
        match once(&app).await {
            Ok(0) => return,
            Ok(again) => eprintln!("{again} tiles are converted later: the storage did not answer"),
            Err(fault) => eprintln!("converting: {}", fault.failure.error),
        }
        tokio::time::sleep(pause).await;
        pause = (pause * 2).min(LONGEST);
    }
}

/// Reads the current version of every tile and says what would become of it. Changes nothing, and works beside a server that runs.
pub async fn check(database: &Path, storage: &Storage, now: u64) -> Result<(), String> {
    let all = {
        let db = db::open_to_look(database)?;
        newest(&db, "ORDER BY v.tile").map_err(|e| e.to_string())?
    };
    let (start, count) = (Instant::now(), all.len());
    let (mut old_ones, mut failed, mut left) = (0, 0, Left::default());
    for Current { tile, version, list } in all {
        let found = match storage.read(&list, now).await {
            Ok(packed) => look_apart(packed, tile).await,
            Err(e) => Err(format!("it cannot be fetched: {e}")),
        };
        match found {
            Ok(Found::Current) => {}
            Ok(Found::Old { left: more, .. }) => {
                old_ones += 1;
                left.add(more);
            }
            Err(reason) => {
                failed += 1;
                println!("{tile} version {version} CANNOT be converted: {reason}");
            }
        }
    }
    println!(
        "{count} tiles: {} in the format {FORMAT} already, {old_ones} can be converted, {failed} cannot. That took {:.0} s",
        count - old_ones - failed,
        start.elapsed().as_secs_f32()
    );
    if !left.meaningless.is_empty() {
        println!("What only the game used is left out, and how often:");
        left.meaningless.iter().for_each(|(what, n)| println!("  {n:>8}  {what}"));
    }
    match failed {
        0 => Ok(()),
        n => Err(format!("{n} tiles cannot be converted")),
    }
}
