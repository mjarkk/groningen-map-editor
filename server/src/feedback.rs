//! What people think of places in the map. Unlike tiles it needs no claim: it is about the work of others.

use axum::Json;
use axum::extract::{Path, State};
use rusqlite::{OptionalExtension, Row, Transaction, params};
use shared::api::{
    AllFeedback, DeleteFeedback, Feedback, LONGEST_FEEDBACK, MOST_OPEN_FEEDBACK, NewFeedback,
    ResolveFeedback, Resolved, Role,
};

use crate::api::{Answer, Content, Fault};
use crate::app::{App, Token};

const FEEDBACK: &str = "SELECT id, x, y, z, text, by, at, resolved_by, resolved_at, resolved_note FROM feedback";

fn read(row: &Row) -> rusqlite::Result<Feedback> {
    let resolved = match row.get(7)? {
        None => None,
        Some(by) => Some(Resolved {
            by,
            at: row.get(8)?,
            note: row.get(9)?,
        }),
    };
    Ok(Feedback {
        id: row.get(0)?,
        at: [row.get(1)?, row.get(2)?, row.get(3)?],
        text: row.get(4)?,
        by: row.get(5)?,
        made: row.get(6)?,
        resolved,
    })
}

fn find(tx: &Transaction, id: u64) -> Result<Feedback, Fault> {
    // Larger numbers than the database counts to are never used.
    let found = match i64::try_from(id) {
        Ok(id) => tx
            .query_row(&format!("{FEEDBACK} WHERE id = ?"), [id], read)
            .optional()?,
        Err(_) => None,
    };
    found.ok_or_else(|| Fault::not_found(format!("There is no feedback #{id}.")))
}

/// Without the space around it. New lines are the only control characters that it may have.
fn text_of(text: &str) -> Result<&str, Fault> {
    let text = text.trim();
    if text.chars().count() > LONGEST_FEEDBACK || text.chars().any(|c| c.is_control() && c != '\n') {
        return Err(Fault::bad_request(format!(
            "A text has at most {LONGEST_FEEDBACK} characters, without control characters."
        )));
    }
    Ok(text)
}

pub async fn list(State(app): State<App>, token: Token) -> Answer<AllFeedback> {
    app.change_as(token, Role::Viewer, |tx, _, now| {
        let mut rows = tx.prepare(&format!("{FEEDBACK} ORDER BY id"))?;
        let feedback = rows.query_map([], read)?.collect::<Result<_, _>>()?;
        Ok(Json(AllFeedback { now, feedback }))
    })
    .await
}

pub async fn add(
    State(app): State<App>,
    token: Token,
    Content(new): Content<NewFeedback>,
) -> Answer<Feedback> {
    app.change_as(token, Role::Viewer, move |tx, caller, now| {
        let text = text_of(&new.text)?;
        if text.is_empty() {
            return Err(Fault::bad_request("Feedback needs a text."));
        }
        if !new.at.iter().all(|n| n.is_finite()) {
            return Err(Fault::bad_request("A place needs finite numbers."));
        }
        let open: usize = tx.query_row(
            "SELECT COUNT(*) FROM feedback WHERE by = ? AND resolved_by IS NULL",
            [&caller.name],
            |row| row.get(0),
        )?;
        if open >= MOST_OPEN_FEEDBACK {
            return Err(Fault::bad_request(format!(
                "You have {open} pieces of feedback that are not resolved. Resolve some first."
            )));
        }
        let [x, y, z] = new.at;
        tx.execute(
            "INSERT INTO feedback (x, y, z, text, by, at) VALUES (?, ?, ?, ?, ?, ?)",
            params![x, y, z, text, caller.name, now],
        )?;
        let id = tx.last_insert_rowid() as u64;
        println!("{} left feedback #{id}", caller.name);
        Ok(Json(find(tx, id)?))
    })
    .await
}

pub async fn resolve(
    State(app): State<App>,
    token: Token,
    Path(id): Path<u64>,
    Content(wish): Content<ResolveFeedback>,
) -> Answer<Feedback> {
    app.change_as(token, Role::Viewer, move |tx, caller, now| {
        let note = text_of(wish.note.as_deref().unwrap_or_default())?;
        let old = find(tx, id)?;
        if old.by != caller.name && caller.role < Role::Member {
            return Err(Fault::not_allowed(
                "Only who left it, or somebody who works on the map, may do that.",
            ));
        }
        // Resolving once more changes nothing, so that the first answer stays.
        if wish.resolved == old.resolved.is_some() {
            return Ok(Json(old));
        }
        tx.execute(
            "UPDATE feedback SET resolved_by = ?, resolved_at = ?, resolved_note = ? WHERE id = ?",
            params![
                wish.resolved.then_some(&caller.name),
                wish.resolved.then_some(now),
                (wish.resolved && !note.is_empty()).then_some(note),
                old.id
            ],
        )?;
        let did = if wish.resolved { "resolved" } else { "opened" };
        println!("{} {did} feedback #{id}", caller.name);
        Ok(Json(find(tx, id)?))
    })
    .await
}

pub async fn delete(
    State(app): State<App>,
    token: Token,
    Path(id): Path<u64>,
    Content(DeleteFeedback {}): Content<DeleteFeedback>,
) -> Answer<serde_json::Value> {
    app.change_as(token, Role::Viewer, move |tx, caller, _| {
        let old = find(tx, id)?;
        if old.by != caller.name && !caller.is_admin() {
            return Err(Fault::not_allowed(
                "Only who left it, or an admin, may delete feedback. Resolve it instead.",
            ));
        }
        tx.execute("DELETE FROM feedback WHERE id = ?", [old.id])?;
        println!("{} deleted feedback #{id} of {}", caller.name, old.by);
        Ok(Json(serde_json::json!({})))
    })
    .await
}
