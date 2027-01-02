//! The designs of signs, which all tiles share. As feedback they need no claim, and they are in the database only: a sign in a tile names its
//! design, so a better one shows on all signs without a new version of any tile.

use axum::Json;
use axum::extract::{Path, State};
use rusqlite::{OptionalExtension, Row, Transaction, params};
use serde_json::Value;
use shared::api::{
    AllSigns, Code, PutSign, RetireSign, Role, SignState, SignVersion, SignVersions,
};
use shared::signs::{Design, MOST_DESIGNS, check_name};

use crate::api::{Answer, Content, Fault};
use crate::app::{App, Token};
use crate::db::Text;

/// Who made the designs that come with the server.
const SERVER: &str = "server";

const SIGNS: &str = "SELECT name, version, design, by, at, retired FROM signs JOIN sign_versions USING (name, version)";

fn read(row: &Row) -> rusqlite::Result<SignState> {
    Ok(SignState {
        name: row.get(0)?,
        version: row.get(1)?,
        design: row.get::<_, Text<Value>>(2)?.0,
        by: row.get(3)?,
        at: row.get(4)?,
        retired: row.get(5)?,
    })
}

fn find(tx: &Transaction, name: &str) -> rusqlite::Result<Option<SignState>> {
    tx.query_row(&format!("{SIGNS} WHERE name = ?"), [name], read)
        .optional()
}

fn known(tx: &Transaction, name: &str) -> Result<SignState, Fault> {
    find(tx, name)?
        .ok_or_else(|| Fault::not_found(format!("There is no sign design called {name:?}.")))
}

/// Makes it the current version. `design` was written by this server, from one that passed [`Design::check`].
fn add(tx: &Transaction, name: &str, version: u32, design: &Value, by: &str, now: u64) -> rusqlite::Result<()> {
    tx.execute(
        "INSERT INTO signs (name, version) VALUES (?, ?) ON CONFLICT DO UPDATE SET version = excluded.version",
        params![name, version],
    )?;
    tx.execute(
        "INSERT INTO sign_versions (name, version, design, by, at) VALUES (?, ?, ?, ?, ?)",
        params![name, version, Text(design), by, now],
    )
    .map(drop)
}

/// At the start of the server: puts in the designs that come with it and were never here. As no name ever leaves the list, one that people
/// changed or retired stays as they left it.
pub fn begin<'a>(
    tx: &Transaction,
    now: u64,
    starters: impl IntoIterator<Item = (&'a str, Design)>,
) -> rusqlite::Result<()> {
    for (name, design) in starters {
        if find(tx, name)?.is_some() {
            continue;
        }
        let written = check_name(name).and_then(|()| design.check());
        match written.and_then(|()| serde_json::to_value(&design).map_err(|e| e.to_string())) {
            Ok(design) => add(tx, name, 1, &design, SERVER, now)?,
            Err(e) => eprintln!("the sign design {name} that comes with the server is left out: {e}"),
        }
    }
    Ok(())
}

pub async fn list(State(app): State<App>, token: Token) -> Answer<AllSigns> {
    app.change_as(token, Role::Viewer, |tx, _, now| {
        let mut rows = tx.prepare(&format!("{SIGNS} ORDER BY name"))?;
        let signs = rows.query_map([], read)?.collect::<Result<_, _>>()?;
        Ok(Json(AllSigns { now, signs }))
    })
    .await
}

pub async fn save(
    State(app): State<App>,
    token: Token,
    Path(name): Path<String>,
    Content(PutSign { base, design }): Content<PutSign>,
) -> Answer<SignState> {
    app.change_as(token, Role::Member, move |tx, caller, now| {
        check_name(&name).map_err(Fault::bad_request)?;
        let design = Design::read(&design).map_err(Fault::bad_request)?;
        // Not as it was sent, so that the same design is always the same text.
        let design = serde_json::to_value(&design).map_err(|e| Fault::internal(&e))?;
        let old = find(tx, &name)?;
        // Before looking at `base`: who sends it again because the answer got lost has what they want.
        if let Some(old) = old.as_ref().filter(|old| old.design == design) {
            return Ok(Json(old.clone()));
        }
        let version = old.as_ref().map_or(0, |old| old.version);
        if base != version {
            let error = match &old {
                None => format!("There is no sign design {name} yet, so a new one has the base 0."),
                Some(old) if base == 0 => format!("There is a sign design {name} already, by {}. Take another name.", old.by),
                Some(old) => format!(
                    "The sign design {name} is at version {version} now, by {}, and yours was made from version {base}. Look at that one first.",
                    old.by
                ),
            };
            return Err(Fault::new(Code::Outdated, error));
        }
        if old.is_none() {
            let count: usize = tx.query_row("SELECT COUNT(*) FROM signs", [], |row| row.get(0))?;
            if count >= MOST_DESIGNS {
                return Err(Fault::bad_request(format!(
                    "There are {count} sign designs already, with those that are retired, and there cannot be more. Change one of them."
                )));
            }
        }
        add(tx, &name, version + 1, &design, &caller.name, now)?;
        println!("{} saved the sign design {name}, version {}", caller.name, version + 1);
        Ok(Json(known(tx, &name)?))
    })
    .await
}

pub async fn retire(
    State(app): State<App>,
    token: Token,
    Path(name): Path<String>,
    Content(RetireSign { retired }): Content<RetireSign>,
) -> Answer<SignState> {
    app.change_as(token, Role::Member, move |tx, caller, _| {
        let old = known(tx, &name)?;
        if old.retired == retired {
            return Ok(Json(old));
        }
        tx.execute("UPDATE signs SET retired = ? WHERE name = ?", params![retired, name])?;
        let did = if retired { "retired" } else { "brought back" };
        println!("{} {did} the sign design {name}", caller.name);
        Ok(Json(SignState { retired, ..old }))
    })
    .await
}

pub async fn versions(
    State(app): State<App>,
    token: Token,
    Path(name): Path<String>,
) -> Answer<SignVersions> {
    app.change_as(token, Role::Viewer, move |tx, _, _| {
        known(tx, &name)?;
        let mut rows = tx.prepare(
            "SELECT version, design, by, at FROM sign_versions WHERE name = ? ORDER BY version DESC",
        )?;
        let version = |row: &Row| {
            Ok(SignVersion {
                version: row.get(0)?,
                design: row.get::<_, Text<Value>>(1)?.0,
                by: row.get(2)?,
                at: row.get(3)?,
            })
        };
        let versions = rows.query_map([name], version)?.collect::<Result<_, _>>()?;
        Ok(Json(SignVersions { versions }))
    })
    .await
}
