//! Claims, versions and the area.

use std::collections::BTreeSet;

use axum::Json;
use axum::extract::{Path, State};
use futures_util::{StreamExt, stream};
use rusqlite::{OptionalExtension, Row, Transaction, params};
use shared::api::{
    Area, Blob, CLAIM_LASTS, Claim, ClaimTiles, Claims, Code, MOST_CLAIMS, NewVersion, Publish,
    Published, ReleaseTiles, Released, Restore, Restored, Role, Sha, TileState, Tiles, Version,
    Versions,
};
use shared::grid::{Place, ZOOM};

use crate::api::{Answer, Content, Fault};
use crate::app::{App, Token};
use crate::blobs;
use crate::db::{self, Text};
use crate::people::Caller;
use crate::storage::AT_ONCE;

pub const MOST_TILES: usize = 100;
pub const LONGEST_NOTE: usize = 500;
/// The page draws them all.
const LARGEST_AREA: u32 = 4096;

const STATE: &str = "
SELECT t.tile, v.version, v.manifest, b.size, v.by, v.at, v.note, c.by, c.since, c.until, c.note
FROM (SELECT tile FROM versions UNION SELECT tile FROM claims WHERE until > ?1) t
LEFT JOIN versions v ON v.tile = t.tile AND v.version = (SELECT MAX(version) FROM versions WHERE tile = t.tile)
LEFT JOIN blobs b ON b.sha256 = v.manifest
LEFT JOIN claims c ON c.tile = t.tile AND c.until > ?1";

fn state_of(row: &Row) -> rusqlite::Result<TileState> {
    let id = row.get::<_, Text<Place>>(0)?.0;
    let manifest = match row.get::<_, Option<Text<Sha>>>(2)? {
        None => None,
        Some(Text(sha256)) => Some(Blob {
            sha256,
            size: row.get(3)?,
        }),
    };
    let claim = match row.get(7)? {
        None => None,
        Some(by) => Some(Claim {
            tile: id,
            by,
            since: row.get(8)?,
            until: row.get(9)?,
            note: row.get(10)?,
        }),
    };
    Ok(TileState {
        id,
        version: row.get::<_, Option<u32>>(1)?.unwrap_or(0),
        manifest,
        by: row.get(4)?,
        at: row.get(5)?,
        note: row.get(6)?,
        claim,
    })
}

fn state(tx: &Transaction, tile: Place, now: u64) -> rusqlite::Result<TileState> {
    let text = format!("{STATE} WHERE t.tile = ?2");
    let found = tx
        .query_row(&text, params![now, Text(&tile)], state_of)
        .optional()?;
    Ok(found.unwrap_or(TileState {
        id: tile,
        version: 0,
        manifest: None,
        by: None,
        at: None,
        note: None,
        claim: None,
    }))
}

/// `16984-10641 and 2 more`
fn names(tiles: &[Place]) -> String {
    match tiles {
        [] => "no tile".into(),
        [one] => one.to_string(),
        [one, rest @ ..] => format!("{one} and {} more", rest.len()),
    }
}

fn check_note(note: &str) -> Result<(), Fault> {
    if note.chars().count() > LONGEST_NOTE {
        return Err(Fault::bad_request(format!(
            "A note has at most {LONGEST_NOTE} characters."
        )));
    }
    Ok(())
}

fn check_count(tiles: usize) -> Result<(), Fault> {
    if (1..=MOST_TILES).contains(&tiles) {
        Ok(())
    } else {
        Err(Fault::bad_request(format!(
            "Name 1 to {MOST_TILES} tiles in one request, not {tiles}."
        )))
    }
}

/// Each once, in the order given.
fn once(tiles: Vec<Place>) -> Vec<Place> {
    let mut seen = BTreeSet::new();
    tiles.into_iter().filter(|t| seen.insert(*t)).collect()
}

fn only_admins_for_base(caller: &Caller, tiles: &[Place]) -> Result<(), Fault> {
    if tiles.contains(&Place::Base) && !caller.is_admin() {
        return Err(Fault::not_allowed(
            "Only an admin may work on base: it belongs to the whole map.",
        ));
    }
    Ok(())
}

pub async fn list(State(app): State<App>, token: Token) -> Answer<Tiles> {
    let share = app.clone();
    app.change_as(token, Role::Viewer, move |tx, _, now| {
        share.ends.settle(tx, now)?;
        let mut rows = tx.prepare(STATE)?;
        let mut tiles: Vec<TileState> =
            rows.query_map([now], state_of)?.collect::<Result<_, _>>()?;
        tiles.sort_by_key(|t| t.id);
        let area = db::area(tx)?;
        Ok(Json(Tiles { area, now, tiles }))
    })
    .await
}

pub async fn versions(
    State(app): State<App>,
    token: Token,
    Path(tile): Path<String>,
) -> Answer<Versions> {
    let tile: Place = tile.parse().map_err(Fault::bad_request)?;
    app.change_as(token, Role::Viewer, move |tx, _, _| {
        let mut rows = tx.prepare(
            "SELECT version, manifest, size, by, at, note, restored_from
             FROM versions JOIN blobs ON sha256 = manifest WHERE tile = ? ORDER BY version DESC",
        )?;
        let version = |row: &Row| {
            Ok(Version {
                version: row.get(0)?,
                manifest: Blob {
                    sha256: row.get::<_, Text<Sha>>(1)?.0,
                    size: row.get(2)?,
                },
                by: row.get(3)?,
                at: row.get(4)?,
                note: row.get(5)?,
                restored_from: row.get(6)?,
            })
        };
        let versions = rows
            .query_map([Text(&tile)], version)?
            .collect::<Result<_, _>>()?;
        Ok(Json(Versions { versions }))
    })
    .await
}

pub async fn claim(
    State(app): State<App>,
    token: Token,
    Content(wish): Content<ClaimTiles>,
) -> Answer<Claims> {
    let share = app.clone();
    app.change_as(token, Role::Member, move |tx, caller, now| {
        check_count(wish.tiles.len())?;
        check_note(wish.note.as_deref().unwrap_or_default())?;
        let tiles = once(wish.tiles);
        only_admins_for_base(caller, &tiles)?;
        share.ends.settle(tx, now)?;

        let area = db::area(tx)?;
        let (mut taken, mut outside, mut new) = (Vec::new(), Vec::new(), Vec::new());
        for tile in &tiles {
            match state(tx, *tile, now)?.claim {
                Some(claim) if claim.by != caller.name => taken.push(claim),
                // Who is at work may go on when the area shrinks.
                Some(_) => {}
                None if !area.holds(*tile) => outside.push(*tile),
                None => new.push(*tile),
            }
        }
        if !outside.is_empty() {
            return Err(Fault::not_allowed(format!(
                "{} lies outside the area in which tiles may be claimed.",
                names(&outside)
            )));
        }
        if let Some(first) = taken.first() {
            let tiles: Vec<Place> = taken.iter().map(|c| c.tile).collect();
            let error = format!("{} is claimed by {} already.", names(&tiles), first.by);
            return Err(Fault::new(Code::Taken, error).taken(taken));
        }
        let has: usize = tx.query_row(
            "SELECT COUNT(*) FROM claims WHERE by = ?",
            [&caller.name],
            |row| row.get(0),
        )?;
        let would = has + new.len();
        if would > MOST_CLAIMS {
            let error = format!(
                "Nobody has more than {MOST_CLAIMS} tiles at once. You have {has}, and this would make {would}."
            );
            return Err(Fault::new(Code::TooMany, error));
        }

        for tile in &new {
            tx.execute(
                "INSERT INTO claims (tile, by, since, until) VALUES (?, ?, ?, ?)",
                params![Text(tile), caller.name, now, now + CLAIM_LASTS],
            )?;
        }
        // Whoever claims is at work, so everything that they have lasts longer.
        share.ends.at_work(tx, &caller.name, 0, now)?;
        share.ends.settle(tx, now)?;
        let mut claims = Vec::new();
        for tile in &tiles {
            // Without a new note the old one stays.
            if let Some(note) = &wish.note {
                tx.execute(
                    "UPDATE claims SET note = NULLIF(?, '') WHERE tile = ?",
                    params![note, Text(tile)],
                )?;
            }
            claims.extend(state(tx, *tile, now)?.claim);
        }
        println!("{} claimed {}", caller.name, names(&tiles));
        Ok(Json(Claims { claims }))
    })
    .await
}

pub async fn release(
    State(app): State<App>,
    token: Token,
    Content(wish): Content<ReleaseTiles>,
) -> Answer<Released> {
    let share = app.clone();
    app.change_as(token, Role::Viewer, move |tx, caller, now| {
        check_count(wish.tiles.len())?;
        share.ends.settle(tx, now)?;
        let mut released = Vec::new();
        for tile in once(wish.tiles) {
            let Some(claim) = state(tx, tile, now)?.claim else {
                continue;
            };
            if claim.by != caller.name && !caller.is_admin() {
                let error = format!("{tile} is claimed by {}, not by you.", claim.by);
                return Err(Fault::new(Code::NotYours, error).taken(vec![claim]));
            }
            tx.execute("DELETE FROM claims WHERE tile = ?", [Text(&tile)])?;
            println!("{} ended the claim of {} on {tile}", caller.name, claim.by);
            released.push(tile);
        }
        Ok(Json(Released { released }))
    })
    .await
}

/// Everything a publication needs, except that the files are in the storage. Gives the ones to look for there.
fn may_publish(
    app: &App,
    tx: &Transaction,
    caller: &Caller,
    tiles: &[NewVersion],
    now: u64,
) -> Result<Vec<Blob>, Fault> {
    let places: Vec<Place> = tiles.iter().map(|t| t.tile).collect();
    only_admins_for_base(caller, &places)?;
    app.ends.settle(tx, now)?;
    let (mut not_yours, mut others, mut outdated) = (Vec::new(), Vec::new(), Vec::new());
    for new in tiles {
        let state = state(tx, new.tile, now)?;
        match &state.claim {
            Some(claim) if claim.by == caller.name => {}
            other => {
                not_yours.push(new.tile);
                others.extend(other.clone());
            }
        }
        if state.version != new.base {
            outdated.push(state);
        }
    }
    if !not_yours.is_empty() {
        let error = format!(
            "You have no claim on {} (any more). Claim it, then publish again.",
            names(&not_yours)
        );
        return Err(Fault::new(Code::NotYours, error).taken(others));
    }
    if !outdated.is_empty() {
        let places: Vec<Place> = outdated.iter().map(|t| t.id).collect();
        let error = format!(
            "There is a newer version of {} than the one you worked from.",
            names(&places)
        );
        return Err(Fault::new(Code::Outdated, error).tiles(outdated));
    }

    let (mut unverified, mut missing) = (Vec::new(), Vec::new());
    let mut find =
        tx.prepare("SELECT size, verified FROM blobs WHERE sha256 = ? AND NOT deleting")?;
    let needed: BTreeSet<&Sha> = tiles.iter().flat_map(needs).collect();
    for sha in needed {
        let found = find
            .query_row([Text(sha)], |row| {
                Ok((row.get::<_, u64>(0)?, row.get::<_, bool>(1)?))
            })
            .optional()?;
        match found {
            Some((_, true)) => {}
            Some((size, false)) => unverified.push(Blob {
                sha256: sha.clone(),
                size,
            }),
            None => missing.push(sha.clone()),
        }
    }
    if missing.is_empty() {
        Ok(unverified)
    } else {
        Err(Fault::missing_blobs(missing))
    }
}

fn needs(new: &NewVersion) -> impl Iterator<Item = &Sha> {
    std::iter::once(&new.manifest).chain(&new.blobs)
}

pub async fn publish(
    State(app): State<App>,
    token: Token,
    Content(wish): Content<Publish>,
) -> Answer<Published> {
    let Publish { tiles, note, keep } = wish;
    check_count(tiles.len())?;
    check_note(&note)?;
    let places: Vec<Place> = tiles.iter().map(|t| t.tile).collect();
    if once(places.clone()).len() != places.len() {
        return Err(Fault::bad_request("A tile is named twice."));
    }

    let (ask, share) = (tiles.clone(), app.clone());
    let unverified = app
        .change_as(token, Role::Member, move |tx, caller, now| {
            may_publish(&share, tx, caller, &ask, now)
        })
        .await?;
    verify(&app, unverified).await?;

    // Meanwhile anything may have changed, so all of it is checked again.
    let share = app.clone();
    let published = app
        .change_as(token, Role::Member, move |tx, caller, now| {
            let unverified = may_publish(&share, tx, caller, &tiles, now)?;
            if !unverified.is_empty() {
                let missing = unverified.into_iter().map(|b| b.sha256).collect();
                return Err(Fault::missing_blobs(missing));
            }
            for new in &tiles {
                tx.execute(
                    "INSERT INTO versions (tile, version, manifest, by, at, note) VALUES (?, ?, ?, ?, ?, ?)",
                    params![Text(&new.tile), new.base + 1, Text(&new.manifest), caller.name, now, note],
                )?;
                for sha in needs(new).collect::<BTreeSet<_>>() {
                    tx.execute(
                        "INSERT INTO version_blobs (tile, version, sha256) VALUES (?, ?, ?)",
                        params![Text(&new.tile), new.base + 1, Text(sha)],
                    )?;
                }
                if !keep {
                    tx.execute("DELETE FROM claims WHERE tile = ?", [Text(&new.tile)])?;
                }
            }
            println!("{} published {}", caller.name, names(&places));
            let states = places.iter().map(|p| state(tx, *p, now));
            let tiles = states.collect::<Result<_, _>>()?;
            Ok(Published { tiles })
        })
        .await?;
    Ok(Json(published))
}

/// Looks in the storage whether these files are there, and remembers which are.
async fn verify(app: &App, blobs: Vec<Blob>) -> Result<(), Fault> {
    let now = app.now();
    let looks: Vec<(Blob, Result<bool, String>)> = stream::iter(blobs)
        .map(|blob| async move {
            let held = app.storage.holds(&blob, now).await;
            (blob, held)
        })
        .buffer_unordered(AT_ONCE)
        .collect()
        .await;
    let (mut there, mut missing, mut failed) = (Vec::new(), Vec::new(), None);
    for (blob, held) in looks {
        match held {
            Ok(true) => there.push(blob),
            Ok(false) => missing.push(blob.sha256),
            Err(e) => failed = Some(e),
        }
    }
    app.change(move |tx, _| {
        there
            .iter()
            .try_for_each(|blob| blobs::set_verified(tx, blob))
    })
    .await?;
    if let Some(e) = failed {
        return Err(Fault::storage(&e));
    }
    if missing.is_empty() {
        Ok(())
    } else {
        missing.sort();
        Err(Fault::missing_blobs(missing))
    }
}

pub async fn restore(
    State(app): State<App>,
    token: Token,
    Content(Restore { tile, version }): Content<Restore>,
) -> Answer<Restored> {
    let share = app.clone();
    let restored = app
        .change_as(token, Role::Admin, move |tx, caller, now| {
            share.ends.settle(tx, now)?;
            let current = state(tx, tile, now)?;
            if let Some(claim) = current.claim.filter(|c| c.by != caller.name) {
                let error = format!("{} works on {tile}. End that claim first.", claim.by);
                return Err(Fault::new(Code::Taken, error).taken(vec![claim]));
            }
            let old = params![Text(&tile), version];
            let manifest = tx
                .query_row(
                    "SELECT manifest FROM versions WHERE tile = ? AND version = ?",
                    old,
                    |row| row.get::<_, String>(0),
                )
                .optional()?
                .ok_or_else(|| Fault::not_found(format!("{tile} has no version {version}.")))?;
            if version == current.version {
                return Err(Fault::bad_request(format!(
                    "Version {version} is the current one of {tile}."
                )));
            }
            tx.execute(
                "INSERT INTO versions VALUES (?, ?, ?, ?, ?, ?, ?)",
                params![
                    Text(&tile),
                    current.version + 1,
                    manifest,
                    caller.name,
                    now,
                    format!("Back to version {version}"),
                    version
                ],
            )?;
            tx.execute(
                "INSERT INTO version_blobs (tile, version, sha256)
                 SELECT tile, ?3, sha256 FROM version_blobs WHERE tile = ?1 AND version = ?2",
                params![Text(&tile), version, current.version + 1],
            )?;
            println!("{} restored version {version} of {tile}", caller.name);
            Ok(Restored {
                tile: state(tx, tile, now)?,
            })
        })
        .await?;
    Ok(Json(restored))
}

pub async fn set_area(
    State(app): State<App>,
    token: Token,
    Content(area): Content<Area>,
) -> Answer<Area> {
    app.change_as(token, Role::Admin, move |tx, caller, _| {
        let fits = |[a, b]: [u32; 2]| a <= b && b < 1 << ZOOM;
        if !fits(area.x) || !fits(area.y) {
            return Err(Fault::bad_request(
                "The area needs a first and a last column and row, the first not after the last.",
            ));
        }
        let count = |[a, b]: [u32; 2]| b - a + 1;
        if count(area.x) * count(area.y) > LARGEST_AREA {
            return Err(Fault::bad_request(format!(
                "The area has at most {LARGEST_AREA} tiles."
            )));
        }
        db::set_area(tx, &area)?;
        println!("{} set the area to {area:?}", caller.name);
        Ok(Json(area))
    })
    .await
}
