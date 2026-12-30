//! Who may do what.

use axum::Json;
use axum::extract::{Path, State};
use base64::Engine;
use base64::prelude::BASE64_URL_SAFE_NO_PAD;
use rusqlite::{OptionalExtension, Row, Transaction, params};
use shared::api::{Me, NewPerson, NewRole, NewToken, PROTOCOL, People, Person, Role, TOKEN_PREFIX};

use crate::api::{Answer, Content, Fault};
use crate::app::{App, Token, random};
use crate::days;
use crate::db::Text;
use crate::sign::sha256;

/// Who sends `OWNER_TOKEN`. Not in the database, so nobody can remove them.
pub const OWNER: &str = "owner";

#[derive(Clone)]
pub struct Caller {
    pub name: String,
    pub role: Role,
}

impl Caller {
    pub fn is_admin(&self) -> bool {
        self.role == Role::Admin
    }
}

pub fn caller(tx: &Transaction, token: &Token, owner: [u8; 32], now: u64) -> Result<Caller, Fault> {
    if owner == token.0 {
        let name = OWNER.into();
        let role = Role::Admin;
        return Ok(Caller { name, role });
    }
    let found = tx
        .query_row(
            "SELECT name, role, last_seen FROM people WHERE token = ?",
            [&token.0[..]],
            |row| {
                let role = row.get::<_, Text<Role>>(1)?.0;
                let name = row.get(0)?;
                Ok((Caller { name, role }, row.get::<_, Option<u64>>(2)?))
            },
        )
        .optional()?;
    let (caller, seen) = found.ok_or_else(Fault::no_access)?;
    if seen.is_none_or(|seen| now >= seen + 60) {
        tx.execute(
            "UPDATE people SET last_seen = ? WHERE name = ?",
            params![now, caller.name],
        )?;
    }
    Ok(caller)
}

fn person(row: &Row) -> rusqlite::Result<Person> {
    Ok(Person {
        name: row.get(0)?,
        role: row.get::<_, Text<Role>>(1)?.0,
        since: row.get(2)?,
        last_seen: row.get(3)?,
        days: Vec::new(),
    })
}

const PERSON: &str = "SELECT name, role, since, last_seen FROM people";

fn find(tx: &Transaction, name: &str) -> Result<Person, Fault> {
    if name.eq_ignore_ascii_case(OWNER) {
        return Err(Fault::bad_request(
            "The owner is set by OWNER_TOKEN on the server and cannot be changed here.",
        ));
    }
    let mut person = tx
        .query_row(&format!("{PERSON} WHERE name = ?"), [name], person)
        .optional()?
        .ok_or_else(|| Fault::not_found(format!("There is nobody called {name:?}.")))?;
    person.days = days::last(tx, &person.name)?;
    Ok(person)
}

fn check_name(name: &str) -> Result<(), Fault> {
    let fits = |b: u8| b.is_ascii_alphanumeric() || b"-_.".contains(&b);
    if !(1..=32).contains(&name.len()) || !name.bytes().all(fits) {
        return Err(Fault::bad_request(
            "A name has 1 to 32 letters, digits, - _ or dots.",
        ));
    }
    // Such a name disappears from an address.
    if name.bytes().all(|b| b == b'.') {
        return Err(Fault::bad_request("A name needs more than dots."));
    }
    if name.eq_ignore_ascii_case(OWNER) {
        return Err(Fault::bad_request("That name is the owner's."));
    }
    Ok(())
}

/// A token and what is kept of it.
fn make_token() -> (String, [u8; 32]) {
    let token = format!("{TOKEN_PREFIX}{}", BASE64_URL_SAFE_NO_PAD.encode(random()));
    let kept = sha256(token.as_bytes());
    (token, kept)
}

pub async fn me(State(app): State<App>, token: Token) -> Answer<Me> {
    let caller = app
        .change_as(token, Role::Viewer, |_, caller, _| Ok(caller.clone()))
        .await?;
    Ok(Json(Me {
        name: caller.name,
        role: caller.role,
        protocol: PROTOCOL,
    }))
}

pub async fn list(State(app): State<App>, token: Token) -> Answer<People> {
    app.change_as(token, Role::Admin, |tx, _, _| {
        let mut rows = tx.prepare(&format!("{PERSON} ORDER BY name"))?;
        let mut people = rows
            .query_map([], person)?
            .collect::<Result<Vec<_>, _>>()?;
        for person in &mut people {
            person.days = days::last(tx, &person.name)?;
        }
        Ok(Json(People { people }))
    })
    .await
}

pub async fn add(
    State(app): State<App>,
    token: Token,
    Content(new): Content<NewPerson>,
) -> Answer<NewToken> {
    app.change_as(token, Role::Admin, move |tx, caller, now| {
        let NewPerson { name, role } = new;
        check_name(&name)?;
        let (token, kept) = make_token();
        let added = tx.execute(
            "INSERT INTO people (name, role, token, since) VALUES (?, ?, ?, ?) ON CONFLICT (name) DO NOTHING",
            params![name, Text(&role), &kept[..], now],
        )?;
        if added == 0 {
            return Err(Fault::bad_request(format!(
                "There is somebody called {name} already."
            )));
        }
        println!("{} added {name} as {role:?}", caller.name);
        Ok(Json(NewToken { name, role, token }))
    })
    .await
}

pub async fn renew_token(
    State(app): State<App>,
    token: Token,
    Path(name): Path<String>,
) -> Answer<NewToken> {
    app.change_as(token, Role::Admin, move |tx, caller, _| {
        let Person { name, role, .. } = find(tx, &name)?;
        let (token, kept) = make_token();
        tx.execute(
            "UPDATE people SET token = ? WHERE name = ?",
            params![&kept[..], name],
        )?;
        println!("{} gave {name} a new token", caller.name);
        Ok(Json(NewToken { name, role, token }))
    })
    .await
}

pub async fn set_role(
    State(app): State<App>,
    token: Token,
    Path(name): Path<String>,
    Content(NewRole { role }): Content<NewRole>,
) -> Answer<Person> {
    app.change_as(token, Role::Admin, move |tx, caller, _| {
        let mut person = find(tx, &name)?;
        tx.execute(
            "UPDATE people SET role = ? WHERE name = ?",
            params![Text(&role), person.name],
        )?;
        person.role = role;
        println!("{} made {} {role:?}", caller.name, person.name);
        Ok(Json(person))
    })
    .await
}

pub async fn remove(
    State(app): State<App>,
    token: Token,
    Path(name): Path<String>,
) -> Answer<serde_json::Value> {
    let share = app.clone();
    app.change_as(token, Role::Admin, move |tx, caller, _| {
        let Person { name, .. } = find(tx, &name)?;
        tx.execute("DELETE FROM people WHERE name = ?", [&name])?;
        tx.execute("DELETE FROM claims WHERE by = ?", [&name])?;
        share.present.forget(&name);
        share.ends.forget(&name);
        println!("{} removed {name}", caller.name);
        Ok(Json(serde_json::json!({})))
    })
    .await
}
