//! Addresses of files, and the files themselves when they are in a folder of this server.

use std::collections::{BTreeMap, BTreeSet};
use std::io::SeekFrom;
use std::time::Duration;

use axum::Json;
use axum::body::{Body, Bytes};
use axum::extract::rejection::QueryRejection;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use futures_util::{StreamExt, stream};
use rusqlite::{OptionalExtension, Transaction, params};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use shared::api::{
    Blob, Code, Download, Downloads, LARGEST_BLOB, MOST_BLOBS, Role, Sha, Uploads, WantDownloads,
    WantUploads,
};
use tokio::io::{AsyncReadExt, AsyncSeekExt, AsyncWriteExt};
use tokio_util::io::ReaderStream;

use crate::api::{Answer, Content, Fault};
use crate::app::{App, Token};
use crate::days;
use crate::db::Text;
use crate::people::Caller;
use crate::storage::{self, AT_ONCE, Folder, Found, Storage, WORKS_FOR};

/// Remembers that exactly this file is in the storage. False when that was known, or when it is being deleted.
pub fn set_verified(tx: &Transaction, blob: &Blob) -> rusqlite::Result<bool> {
    let set = tx.execute(
        "UPDATE blobs SET verified = 1, size = ? WHERE sha256 = ? AND NOT deleting AND NOT verified",
        params![blob.size, Text(&blob.sha256)],
    )?;
    Ok(set == 1)
}

fn check_count(blobs: usize) -> Result<(), Fault> {
    if (1..=MOST_BLOBS).contains(&blobs) {
        Ok(())
    } else {
        Err(Fault::bad_request(format!(
            "Name 1 to {MOST_BLOBS} files in one request, not {blobs}."
        )))
    }
}

pub async fn downloads(
    State(app): State<App>,
    token: Token,
    Content(wish): Content<WantDownloads>,
) -> Answer<Downloads> {
    let share = app.clone();
    app.change_as(token, Role::Viewer, move |tx, caller, now| {
        check_count(wish.blobs.len())?;
        let mut find =
            tx.prepare("SELECT size FROM blobs WHERE sha256 = ? AND verified AND NOT deleting")?;
        let (mut blobs, mut missing) = (Vec::new(), Vec::new());
        for sha256 in wish.blobs.into_iter().collect::<BTreeSet<_>>() {
            let found = find
                .query_row([Text(&sha256)], |row| row.get(0))
                .optional()?;
            let Some(size) = found else {
                missing.push(sha256);
                continue;
            };
            blobs.push(Download {
                size,
                url: share.storage.download(&sha256, now),
                sha256,
            });
        }
        if !missing.is_empty() {
            let error = format!("{} of these files are not in the storage.", missing.len());
            return Err(Fault::new(Code::NotFound, error).missing(missing));
        }
        let bytes = blobs.iter().map(|b| b.size).sum();
        days::count(tx, &caller.name, now, bytes, 0)?;
        let expires = now + WORKS_FOR;
        Ok(Json(Downloads { expires, blobs }))
    })
    .await
}

fn may_upload(app: &App, tx: &Transaction, caller: &Caller, now: u64) -> Result<(), Fault> {
    let has_claim = app.ends.now(tx, now)?.contains_key(&caller.name);
    if has_claim || caller.is_admin() {
        Ok(())
    } else {
        Err(Fault::not_allowed("Claim a tile before you upload."))
    }
}

/// Announces a file that the server itself makes. False when it is there already; a fault while it is being deleted.
pub fn announce(tx: &Transaction, blob: &Blob, now: u64) -> Result<bool, Fault> {
    match known(tx, &blob.sha256)? {
        Some(k) if k.deleting => return Err(Fault::storage("a file is being deleted")),
        Some(k) if k.verified => return Ok(false),
        _ => {}
    }
    tx.execute(
        "INSERT INTO blobs (sha256, size, announced) VALUES (?, ?, ?)
         ON CONFLICT DO UPDATE SET size = excluded.size, announced = excluded.announced",
        params![Text(&blob.sha256), blob.size, now],
    )?;
    Ok(true)
}

struct Known {
    size: u64,
    verified: bool,
    deleting: bool,
}

fn known(tx: &Transaction, sha: &Sha) -> rusqlite::Result<Option<Known>> {
    tx.query_row(
        "SELECT size, verified, deleting FROM blobs WHERE sha256 = ?",
        [Text(sha)],
        |row| {
            Ok(Known {
                size: row.get(0)?,
                verified: row.get(1)?,
                deleting: row.get(2)?,
            })
        },
    )
    .optional()
}

fn check_uploads(wish: WantUploads) -> Result<Vec<Blob>, Fault> {
    check_count(wish.blobs.len())?;
    let mut sizes = BTreeMap::new();
    for Blob { sha256, size } in wish.blobs {
        if size > LARGEST_BLOB {
            let error = format!("{sha256} is larger than {} MiB.", LARGEST_BLOB >> 20);
            return Err(Fault::new(Code::TooLarge, error));
        }
        if sizes
            .insert(sha256.clone(), size)
            .is_some_and(|s| s != size)
        {
            return Err(two_sizes(&sha256));
        }
    }
    let blob = |(sha256, size)| Blob { sha256, size };
    Ok(sizes.into_iter().map(blob).collect())
}

fn two_sizes(sha: &Sha) -> Fault {
    Fault::bad_request(format!("{sha} cannot have two sizes."))
}

pub async fn uploads(
    State(app): State<App>,
    token: Token,
    Content(wish): Content<WantUploads>,
) -> Answer<Uploads> {
    let blobs = check_uploads(wish)?;
    let unsure = before_upload(&app, token, &blobs).await?;

    // An upload that was broken off goes on where it was.
    let now = app.now();
    let share = &app;
    let looks: Vec<(Unsure, Result<Found, String>)> = stream::iter(unsure)
        .map(|unsure| async move {
            let found = share.storage.look(&unsure.blob, now).await;
            (unsure, found)
        })
        .buffer_unordered(AT_ONCE)
        .collect()
        .await;
    let mut there = Vec::new();
    for (unsure, found) in looks {
        if found.map_err(|e| Fault::storage(&e))? == Found::Right {
            there.push(unsure);
        }
    }

    let share = app.clone();
    app.change_as(token, Role::Member, move |tx, caller, now| {
        may_upload(&share, tx, caller, now)?;
        let mut arrived = 0;
        for Unsure { blob, announced } in &there {
            // One that was announced and is unknown now was deleted since it was looked at.
            if !announced {
                tx.execute(
                    "INSERT INTO blobs (sha256, size, announced) VALUES (?, ?, ?) ON CONFLICT DO NOTHING",
                    params![Text(&blob.sha256), blob.size, now],
                )?;
            }
            // One that was put in the storage beforehand did not come from this person now.
            if set_verified(tx, blob)? && *announced {
                arrived += blob.size;
            }
        }
        days::count(tx, &caller.name, now, 0, arrived)?;
        let (mut present, mut wanted) = (Vec::new(), Vec::new());
        for blob in blobs {
            let known = known(tx, &blob.sha256)?;
            if known.as_ref().is_some_and(|k| k.deleting) {
                return Err(Fault::storage("a file is being deleted"));
            }
            let verified = known.filter(|k| k.verified);
            if verified.as_ref().is_some_and(|k| k.size != blob.size) {
                return Err(two_sizes(&blob.sha256));
            }
            tx.execute(
                "INSERT INTO blobs (sha256, size, announced) VALUES (?, ?, ?)
                 ON CONFLICT DO UPDATE SET size = excluded.size, announced = excluded.announced",
                params![Text(&blob.sha256), blob.size, now],
            )?;
            match verified {
                Some(_) => present.push(blob.sha256),
                None => wanted.push(share.storage.upload(&blob, now)),
            }
        }
        Ok(Json(Uploads {
            expires: now + WORKS_FOR,
            present,
            blobs: wanted,
        }))
    })
    .await
}

/// A file that may be in the storage.
struct Unsure {
    blob: Blob,
    /// This server knew of it before.
    announced: bool,
}

/// Waits for files that are just being deleted, and gives those that may be there without this server knowing it: an upload that
/// was not published, or one that somebody put in the storage beforehand.
async fn before_upload(app: &App, token: Token, blobs: &[Blob]) -> Result<Vec<Unsure>, Fault> {
    for _ in 0..50 {
        let (blobs, share) = (blobs.to_vec(), app.clone());
        let ready = app
            .change_as(token, Role::Member, move |tx, caller, now| {
                may_upload(&share, tx, caller, now)?;
                let mut unsure = Vec::new();
                for blob in blobs {
                    match known(tx, &blob.sha256)? {
                        Some(k) if k.deleting => return Ok(None),
                        Some(k) if k.verified => {}
                        known => unsure.push(Unsure {
                            blob,
                            announced: known.is_some(),
                        }),
                    }
                }
                Ok(Some(unsure))
            })
            .await?;
        if let Some(unsure) = ready {
            return Ok(unsure);
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    Err(Fault::storage("deleting takes too long"))
}

#[derive(Deserialize)]
pub struct Signed {
    expires: u64,
    signature: Sha,
}

/// The folder, when this address was given out by this server and still works. `size` is 0 for a download.
fn folder<'a>(
    app: &'a App,
    method: &str,
    blob: &Blob,
    signed: Result<Query<Signed>, QueryRejection>,
) -> Result<&'a Folder, Fault> {
    let Storage::Folder(folder) = &app.storage else {
        return Err(Fault::not_found("The files are not on this server."));
    };
    let good = signed.is_ok_and(|Query(s)| {
        app.now() < s.expires && folder.allows(method, blob, s.expires, &s.signature)
    });
    if good {
        Ok(folder)
    } else {
        Err(Fault::not_allowed(
            "This address is wrong or does not work any more. Ask for a new one.",
        ))
    }
}

fn named(name: &str) -> Result<Sha, Fault> {
    Sha::new(name).ok_or_else(|| Fault::not_found("A file is named after its SHA-256."))
}

pub async fn give(
    State(app): State<App>,
    Path(name): Path<String>,
    signed: Result<Query<Signed>, QueryRejection>,
    headers: HeaderMap,
) -> Result<Response, Fault> {
    let sha256 = named(&name)?;
    let blob = Blob { sha256, size: 0 };
    let path = folder(&app, "GET", &blob, signed)?.path(&blob.sha256);
    let mut file = match tokio::fs::File::open(path).await {
        Ok(file) => file,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Err(Fault::not_found("This file is not in the storage."));
        }
        Err(e) => return Err(Fault::internal(&e)),
    };
    let size = file
        .metadata()
        .await
        .map_err(|e| Fault::internal(&e))?
        .len();
    let range = headers.get(header::RANGE).and_then(|r| r.to_str().ok());
    let (status, from, length) = match range.and_then(|text| part(text, size)) {
        None => (StatusCode::OK, 0, size),
        Some(Some((from, length))) => (StatusCode::PARTIAL_CONTENT, from, length),
        Some(None) => {
            let whole = [(header::CONTENT_RANGE, format!("bytes */{size}"))];
            return Ok((StatusCode::RANGE_NOT_SATISFIABLE, whole).into_response());
        }
    };
    file.seek(SeekFrom::Start(from))
        .await
        .map_err(|e| Fault::internal(&e))?;
    let body = Body::from_stream(ReaderStream::with_capacity(file.take(length), 1 << 16));
    let mut answer = Response::builder()
        .status(status)
        .header(header::CONTENT_TYPE, "application/octet-stream")
        .header(header::CONTENT_LENGTH, length)
        .header(header::ACCEPT_RANGES, "bytes")
        .header(header::CACHE_CONTROL, "private, immutable, max-age=3600");
    if status == StatusCode::PARTIAL_CONTENT {
        let range = format!("bytes {from}-{}/{size}", from + length - 1);
        answer = answer.header(header::CONTENT_RANGE, range);
    }
    answer.body(body).map_err(|e| Fault::internal(&e))
}

/// Start and length of what `Range` asks for. `None` when it is to be ignored, `Some(None)` when there is nothing there.
fn part(range: &str, size: u64) -> Option<Option<(u64, u64)>> {
    let (from, to) = range.strip_prefix("bytes=")?.split_once('-')?;
    let number = |s: &str| {
        let plain = s.bytes().all(|b| b.is_ascii_digit());
        plain.then(|| s.parse::<u64>().ok()).flatten()
    };
    let (from, to) = match (from, to) {
        ("", last) => (size.saturating_sub(number(last)?), size),
        (from, "") => (number(from)?, size),
        (from, to) => {
            let (from, to) = (number(from)?, number(to)?);
            if to < from {
                return None;
            }
            (from, to.saturating_add(1).min(size))
        }
    };
    Some((from < to).then(|| (from, to - from)))
}

pub async fn take(
    State(app): State<App>,
    Path(name): Path<String>,
    signed: Result<Query<Signed>, QueryRejection>,
    headers: HeaderMap,
    body: Body,
) -> Result<StatusCode, Fault> {
    let text = |name: &str| headers.get(name).and_then(|v| v.to_str().ok());
    let size = text("content-length")
        .and_then(|v| v.parse().ok())
        .ok_or_else(|| Fault::bad_request("Send the content-length."))?;
    let sha256 = named(&name)?;
    let blob = Blob { sha256, size };
    let folder = folder(&app, "PUT", &blob, signed)?;
    // R2 refuses this too, and a program should notice before it meets R2.
    if text("x-amz-checksum-sha256") != Some(storage::checksum(&blob.sha256).as_str()) {
        return Err(Fault::not_allowed(
            "Send the headers that came with this address.",
        ));
    }

    let file =
        tempfile::NamedTempFile::new_in(folder.unfinished()).map_err(|e| Fault::internal(&e))?;
    let copy = file.reopen().map_err(|e| Fault::internal(&e))?;
    let mut out = tokio::fs::File::from_std(copy);
    let mut hasher = Sha256::new();
    let mut length = 0;
    let mut pieces = body.into_data_stream();
    while let Some(piece) = pieces.next().await {
        let piece: Bytes = piece.map_err(|_| Fault::bad_request("The upload was broken off."))?;
        length += piece.len() as u64;
        if length > size {
            break;
        }
        hasher.update(&piece);
        out.write_all(&piece)
            .await
            .map_err(|e| Fault::internal(&e))?;
    }
    out.flush().await.map_err(|e| Fault::internal(&e))?;
    if length != size || Sha::of_digest(&hasher.finalize().into()) != blob.sha256 {
        return Err(Fault::bad_request(
            "The content does not have the size and SHA-256 that were announced.",
        ));
    }
    let path = folder.path(&blob.sha256);
    tokio::task::spawn_blocking(move || storage::keep(file, &path))
        .await
        .map_err(|e| Fault::internal(&e))?
        .map_err(|e| Fault::internal(&e))?;
    Ok(StatusCode::OK)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parts_of_a_file() {
        assert_eq!(part("bytes=0-9", 100), Some(Some((0, 10))));
        assert_eq!(part("bytes=90-", 100), Some(Some((90, 10))));
        assert_eq!(part("bytes=-5", 100), Some(Some((95, 5))));
        assert_eq!(part("bytes=-500", 100), Some(Some((0, 100))));
        assert_eq!(part("bytes=90-500", 100), Some(Some((90, 10))));
        assert_eq!(part("bytes=100-", 100), Some(None));
        assert_eq!(part("bytes=0-", 0), Some(None));
        for ignored in [
            "bytes=9-0",
            "bytes=0-1,5-6",
            "lines=0-1",
            "bytes=+1-2",
            "bytes=-",
        ] {
            assert_eq!(part(ignored, 100), None, "{ignored}");
        }
    }
}
