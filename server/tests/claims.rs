//! Claims last while somebody works.

mod common;

use axum::http::Method;
use common::*;
use serde_json::{Value, json};
use server::db;
use shared::api::{Claims, Presence, Published, Released, Role};

/// One agent for each of these, that did something so many seconds ago.
async fn work(bench: &Bench, token: &str, idle: &[u32]) -> Presence {
    let agent = |idle| json!({"name": "painter", "at": [0, 0, 0], "doing": "", "idle": idle});
    let agents: Vec<Value> = idle.iter().map(agent).collect();
    bench
        .post(token, "/presence", json!({"agents": agents}))
        .await
        .good()
}

async fn look(bench: &Bench) -> Presence {
    bench.get(OWNER, "/presence").await.good()
}

async fn has(bench: &Bench, tile: &str) -> Option<(String, u64)> {
    let claim = bench.tile(tile).await?.claim?;
    Some((claim.by, claim.until))
}

/// What a restart would find.
async fn written(bench: &Bench) -> u64 {
    let read = |tx: &rusqlite::Transaction, _| {
        Ok(tx.query_row("SELECT MIN(until) FROM claims", [], |row| row.get(0))?)
    };
    bench.app.change(read).await.unwrap()
}

#[tokio::test]
async fn work_keeps_a_claim_alive() {
    let bench = Bench::new();
    let kim = bench.person("kim", Role::Member).await;
    let claims: Claims = bench.claim(&kim, &[A]).await.good();
    assert_eq!(
        (claims.claims[0].since, claims.claims[0].until),
        (START, START + HOUR)
    );
    let changed = look(&bench).await.changed;

    for _ in 0..30 {
        bench.wait(10 * 60);
        let now = bench.app.now();
        let seen = work(&bench, &kim, &[900, 5, 3000]).await;
        assert_eq!(seen.now, now);
        assert_eq!(seen.until, [("kim".to_owned(), now - 5 + HOUR)].into());
        assert_eq!(seen.changed, changed, "that it lasts longer is no change");
    }
    let end = START + 5 * HOUR - 5 + HOUR;
    assert_eq!(has(&bench, A).await, Some(("kim".into(), end)));

    // Work of longer ago does not bring the end nearer.
    assert_eq!(work(&bench, &kim, &[2000]).await.until["kim"], end);
    bench.wait(HOUR - 5 - 1);
    assert_eq!(look(&bench).await.until["kim"], end);
    bench.wait(1);
    let seen = look(&bench).await;
    assert!(seen.until.is_empty() && seen.changed != changed);
    assert_eq!(has(&bench, A).await, None);
}

#[tokio::test]
async fn an_open_program_keeps_nothing() {
    let bench = Bench::new();
    let kim = bench.person("kim", Role::Member).await;
    let noor = bench.person("noor", Role::Member).await;
    let look_only = bench.person("look", Role::Viewer).await;
    bench.claim(&kim, &[A]).await.good::<Claims>();
    bench.claim(&noor, &[B]).await.good::<Claims>();
    bench.store(&kim, &[&list("late")]).await;
    // An empty list, and an agent that did nothing since the claim: every 20 seconds, for an hour.
    for passed in (20..HOUR as u32).step_by(20) {
        bench.wait(20);
        work(&bench, &kim, &[]).await;
        work(&bench, &look_only, &[0]).await;
        let seen = work(&bench, &noor, &[passed]).await;
        assert_eq!(seen.until["kim"], START + HOUR);
        assert_eq!(seen.until["noor"], START + HOUR);
    }
    // Work in the last second is work.
    bench.wait(19);
    assert_eq!(
        work(&bench, &noor, &[0]).await.until["noor"],
        START + 2 * HOUR - 1
    );
    bench.wait(1);
    assert_eq!(look(&bench).await.until.len(), 1);

    // It is over: work does not bring it back, publishing does not work, and somebody else may have it.
    assert!(!work(&bench, &kim, &[0]).await.until.contains_key("kim"));
    let refused = bench.publish(&kim, &[(A, 0, &list("late"))]).await;
    assert_eq!(refused.refused(409, "not_yours").get("taken"), None);
    let wish = json!({"blobs": [blob(&list("more"))]});
    bench
        .post(&kim, "/uploads", wish)
        .await
        .refused(403, "not_allowed");
    bench.claim(&noor, &[A]).await.good::<Claims>();
    let refused = bench.publish(&kim, &[(A, 0, &list("late"))]).await;
    assert_eq!(refused.refused(409, "not_yours")["taken"][0]["by"], "noor");
    work(&bench, &kim, &[0]).await;
    bench.claim(&kim, &[A]).await.refused(409, "taken");
    assert_eq!(has(&bench, A).await.unwrap().0, "noor");
}

#[tokio::test]
async fn it_runs_out_also_when_nobody_asked_anything() {
    let bench = Bench::new();
    let kim = bench.person("kim", Role::Member).await;
    let noor = bench.person("noor", Role::Member).await;
    bench.claim(&kim, &[A]).await.good::<Claims>();
    bench.store(&kim, &[&list("late")]).await;
    let changed = look(&bench).await.changed;
    // The last moment that counts is in memory only.
    bench.wait(30);
    work(&bench, &kim, &[0]).await;
    assert_eq!(written(&bench).await, START + HOUR);
    bench.wait(HOUR);
    bench
        .publish(&kim, &[(A, 0, &list("late"))])
        .await
        .refused(409, "not_yours");
    assert_ne!(look(&bench).await.changed, changed);
    let claims: Claims = bench.claim(&noor, &[A]).await.good();
    assert_eq!(claims.claims[0].since, START + 30 + HOUR);
}

#[tokio::test]
async fn publishing_and_claiming_use_the_exact_end() {
    let bench = Bench::new();
    let kim = bench.person("kim", Role::Member).await;
    let noor = bench.person("noor", Role::Member).await;
    bench.claim(&kim, &[A]).await.good::<Claims>();
    bench.store(&kim, &[&list("just in time")]).await;
    bench.wait(50);
    work(&bench, &kim, &[0]).await;
    assert_eq!(written(&bench).await, START + HOUR);
    // Past what is written, before what is true.
    bench.wait(HOUR - 1);
    let refused = bench.claim(&noor, &[A]).await.refused(409, "taken");
    assert_eq!(refused["taken"][0]["until"], START + 50 + HOUR);
    bench
        .publish(&kim, &[(A, 0, &list("just in time"))])
        .await
        .good::<Published>();
}

#[tokio::test]
async fn little_is_written_and_a_restart_costs_a_minute_at_most() {
    let bench = Bench::new();
    let kim = bench.person("kim", Role::Member).await;
    bench.claim(&kim, &[A]).await.good::<Claims>();
    let (mut writes, mut last) = (0, written(&bench).await);
    for _ in 0..1200 {
        bench.wait(3);
        let end = work(&bench, &kim, &[0]).await.until["kim"];
        let now = written(&bench).await;
        assert!(end - now <= 60, "{end} {now}");
        writes += u32::from(now != last);
        last = now;
    }
    assert!((50..=60).contains(&writes), "{writes} times in an hour");

    let end = look(&bench).await.until["kim"];
    let again = Bench::reopen(&[], bench.folder.clone()).unwrap();
    again
        .time
        .store(bench.app.now(), std::sync::atomic::Ordering::SeqCst);
    let found = look(&again).await.until["kim"];
    assert!(found <= end && end - found <= 60);
}

#[tokio::test]
async fn at_most_sixteen_tiles() {
    let bench = Bench::new();
    let kim = bench.person("kim", Role::Admin).await;
    let tiles: Vec<String> = (0..18).map(|i| format!("{}-10640", 16970 + i)).collect();
    let tiles: Vec<&str> = tiles.iter().map(String::as_str).collect();
    bench
        .claim(&kim, &tiles[..17])
        .await
        .refused(409, "too_many");
    assert!(
        bench.tiles().await.tiles.is_empty(),
        "then nothing is claimed"
    );
    bench.claim(&kim, &tiles[..15]).await.good::<Claims>();
    bench
        .claim(&kim, &[tiles[15], "base"])
        .await
        .refused(409, "too_many");
    bench.claim(&kim, &["base"]).await.good::<Claims>();
    bench
        .claim(&kim, &[tiles[15]])
        .await
        .refused(409, "too_many");
    // What is theirs already does not count twice.
    bench.claim(&kim, &tiles[..15]).await.good::<Claims>();
    bench
        .claim(&kim, &[tiles[0], tiles[15]])
        .await
        .refused(409, "too_many");
    // Others have their own sixteen.
    bench.claim(OWNER, &tiles[15..]).await.good::<Claims>();
    let wish = json!({"tiles": [tiles[0], tiles[1]]});
    bench
        .post(&kim, "/claims/release", wish)
        .await
        .good::<Released>();
    bench.claim(&kim, &tiles[..2]).await.good::<Claims>();
    // What ran out does not count.
    bench.wait(HOUR);
    bench.claim(&kim, &tiles[..16]).await.good::<Claims>();
}

#[tokio::test]
async fn all_claims_of_a_person_end_together() {
    let bench = Bench::new();
    let kim = bench.person("kim", Role::Member).await;
    let wish = json!({"tiles": [A], "note": "the church"});
    bench.post(&kim, "/claims", wish).await.good::<Claims>();
    bench.wait(HOUR - 1);
    let claims: Claims = bench.claim(&kim, &[B]).await.good();
    assert_eq!(claims.claims.len(), 1);
    let end = START + 2 * HOUR - 1;
    let tile = bench.tile(A).await.unwrap().claim.unwrap();
    assert_eq!(
        (tile.since, tile.until, tile.note.as_deref()),
        (START, end, Some("the church"))
    );

    // Claiming again keeps the note, another one takes its place, and an empty one takes it away.
    for (note, then) in [
        (None, Some("the church")),
        (Some("roofs"), Some("roofs")),
        (Some(""), None),
    ] {
        let wish = json!({"tiles": [A], "note": note});
        let claims: Claims = bench.post(&kim, "/claims", wish).await.good();
        assert_eq!(claims.claims[0].note.as_deref(), then);
        assert_eq!(claims.claims[0].since, START);
    }

    // Somebody who may only look any more keeps nothing alive.
    let role = json!({"role": "viewer"});
    bench
        .call(OWNER, Method::PUT, "/people/kim", role)
        .await
        .good::<Value>();
    bench.wait(10);
    assert_eq!(work(&bench, &kim, &[0]).await.until["kim"], end);
}

#[tokio::test]
async fn a_backup_has_the_claims() {
    let bench = Bench::new();
    let kim = bench.person("kim", Role::Member).await;
    bench.claim(&kim, &[A]).await.good::<Claims>();
    let copy = std::sync::Arc::new(tempfile::tempdir().unwrap());
    let (from, to) = (
        bench.folder.path().join("map.db"),
        copy.path().join("map.db"),
    );
    db::backup(&from, &to).unwrap();
    assert!(
        db::backup(&from, &to).is_err(),
        "an older backup is not written over"
    );
    assert!(db::backup(&copy.path().join("none.db"), &to).is_err());
    let files = || std::fs::read_dir(bench.folder.path()).unwrap().count();
    let (before, mut sent) = (files(), Vec::new());
    db::backup_into(&from, &mut sent).unwrap();
    assert!(sent == std::fs::read(&to).unwrap(), "the same as in a file");
    assert_eq!(files(), before, "nothing stays behind");
    let wish = json!({"tiles": [A]});
    bench
        .post(&kim, "/claims/release", wish)
        .await
        .good::<Released>();
    let old = Bench::reopen(&[], copy).unwrap();
    assert_eq!(has(&old, A).await, Some(("kim".into(), START + HOUR)));
}
