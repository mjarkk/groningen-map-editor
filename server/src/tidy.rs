//! What happens by itself: claims end, and files that nobody published go away.

use std::time::Duration;

use futures_util::{StreamExt, stream};
use rusqlite::{Transaction, params};
use shared::api::Sha;

use crate::api::Fault;
use crate::app::App;
use crate::db::Text;
use crate::storage::AT_ONCE;

const EVERY: Duration = Duration::from_secs(3600);
/// How long an announced file may wait for a publication.
pub const WAITS: u64 = 7 * 86_400;

pub async fn run(app: App) {
    loop {
        if let Err(fault) = once(&app).await {
            eprintln!("tidying: {}", fault.failure.error);
        }
        tokio::time::sleep(EVERY).await;
    }
}

pub async fn once(app: &App) -> Result<(), Fault> {
    let share = app.clone();
    app.change(move |tx, now| Ok(share.ends.settle(tx, now)?))
        .await?;

    // First they are marked, then deleted, then forgotten: a file that is announced meanwhile waits for that, instead of
    // being deleted right after its upload.
    loop {
        let doomed = app.change(mark).await?;
        if doomed.is_empty() {
            return Ok(());
        }
        let now = app.now();
        let done: Vec<(Sha, Result<(), String>)> = stream::iter(doomed)
            .map(|sha| async move {
                let done = app.storage.delete(&sha, now).await;
                (sha, done)
            })
            .buffer_unordered(AT_ONCE)
            .collect()
            .await;
        let failed = done.iter().find_map(|(_, done)| done.clone().err());
        app.change(move |tx, _| {
            for (sha, done) in &done {
                // One that could not be deleted is tried again next time, unless it is announced before that.
                let text = match done {
                    Ok(()) => "DELETE FROM blobs WHERE sha256 = ?",
                    Err(_) => "UPDATE blobs SET deleting = 0, verified = 0 WHERE sha256 = ?",
                };
                tx.execute(text, [Text(sha)])?;
            }
            Ok(())
        })
        .await?;
        if let Some(e) = failed {
            return Err(Fault::storage(&e));
        }
    }
}

fn mark(tx: &Transaction, now: u64) -> Result<Vec<Sha>, Fault> {
    let mut rows = tx.prepare(
        "UPDATE blobs SET deleting = 1 WHERE sha256 IN (
             SELECT sha256 FROM blobs b WHERE announced < ?
             AND NOT EXISTS (SELECT 1 FROM version_blobs v WHERE v.sha256 = b.sha256) LIMIT ?)
         RETURNING sha256",
    )?;
    let limit = AT_ONCE * 8;
    let shas = rows.query_map(params![now.saturating_sub(WAITS), limit], |row| {
        Ok(row.get::<_, Text<Sha>>(0)?.0)
    })?;
    Ok(shas.collect::<Result<_, _>>()?)
}
