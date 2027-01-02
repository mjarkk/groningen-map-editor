//! Tiles in the format of before become tiles in the current one, while people go on.

mod common;

use common::*;
use rusqlite::params;
use serde_json::{Value, json};
use server::app::App;
use server::storage::{Folder, Storage};
use server::convert;
use shared::api::{Claims, Downloads, People, Published, Restored, Role, Sha, Versions};
use shared::tile::{FORMAT, Manifest};

const C: &str = "16986-10641";

/// As an editor of before wrote it: one post, in `pack`.
fn old(tile: &str, fields: Value, pack: &[u8]) -> Vec<u8> {
    let list = json!({
        "format": "groningen-tile-1",
        "tile": tile,
        "outline": null,
        "packs": {blob(pack).sha256.as_str(): {"size": pack.len(), "raw": 100}},
        "objects": [{
            "id": 1, "class": "TSStatic", "group": "main/MissionGroup/generated/posts", "pos": [1.5, 2.0, 0.0], "rot": null, "scale": null,
            "shape": "art/post.dae", "fields": fields
        }],
        "shapes": {"art/post.dae": {"blob": blob(pack).sha256, "at": 0, "vertices": 4, "indices": 6, "parts": [], "script": null}},
        "materials": {},
        "files": {},
        "loose": {},
    });
    zstd::encode_all(list.to_string().as_bytes(), 9).unwrap()
}

/// As an editor wrote it that knew `format`, which already had the names of now: a road, and the post in `pack`.
fn later(format: &str, tile: &str, kind: &str, fields: Value, pack: &[u8]) -> Vec<u8> {
    let list = json!({
        "format": format,
        "tile": tile,
        "outline": null,
        "packs": {blob(pack).sha256.as_str(): {"size": pack.len(), "raw": 100}},
        "objects": [
            {"id": 1, "kind": "model", "group": "posts", "pos": [1.5, 2.0, 0.0], "shape": "art/post.dae", "fields": {"collision": "none"}},
            {"id": 2, "kind": kind, "pos": [5.0, 2.0, 0.1], "fields": fields}
        ],
        "shapes": {"art/post.dae": {"blob": blob(pack).sha256, "at": 0, "vertices": 4, "indices": 6, "parts": [], "script": null}},
        "materials": {},
        "files": {},
        "loose": {},
    });
    zstd::encode_all(list.to_string().as_bytes(), 9).unwrap()
}

/// One of the last format before this one, with what was new in that.
fn third(tile: &str) -> Vec<u8> {
    later("groningen-tile-3", tile, "signal", json!({"signal": "a", "stop": [1.0, 2.0, 3.0]}), b"pack")
}

fn good(tile: &str) -> Vec<u8> {
    old(tile, json!({"collisionType": "None", "decalType": "None"}), b"pack")
}

/// Puts a version there as a server of before did, which looked at no format.
async fn put_old(app: &App, tile: &str, version: u32, by: &str, list: &[u8]) {
    let Storage::Folder(folder) = &app.storage else { panic!() };
    let blobs = [blob(list), blob(b"pack")];
    for (b, content) in blobs.iter().zip([list, b"pack"]) {
        let path = folder.path(&b.sha256);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, content).unwrap();
    }
    let (tile, by) = (tile.to_owned(), by.to_owned());
    app.change(move |tx, now| {
        for b in &blobs {
            let text = "INSERT INTO blobs (sha256, size, announced, verified) VALUES (?, ?, ?, 1) ON CONFLICT DO NOTHING";
            tx.execute(text, params![b.sha256.as_str(), b.size, now])?;
        }
        let note = format!("version {version}");
        let row = params![tile, version, blobs[0].sha256.as_str(), by, now, note];
        tx.execute("INSERT INTO versions (tile, version, manifest, by, at, note) VALUES (?, ?, ?, ?, ?, ?)", row)?;
        for b in &blobs {
            tx.execute("INSERT INTO version_blobs (tile, version, sha256) VALUES (?, ?, ?)", params![tile, version, b.sha256.as_str()])?;
        }
        Ok(())
    })
    .await
    .unwrap();
}

async fn versions(bench: &Bench, tile: &str) -> Vec<(u32, Option<u32>, Option<u32>, String)> {
    let all: Versions = bench.get(OWNER, &format!("/tiles/{tile}/versions")).await.good();
    let one = |v: shared::api::Version| (v.version, v.converted_from, v.restored_from, v.by);
    all.versions.into_iter().map(one).collect()
}

async fn published(bench: &Bench, person: &str) -> u64 {
    let all: People = bench.get(OWNER, "/people").await.good();
    let person = all.people.iter().find(|p| p.name == person).unwrap();
    person.days.iter().map(|d| d.published).sum()
}

fn stored(bench: &Bench, list: &Sha) -> Vec<u8> {
    let Storage::Folder(folder) = &bench.app.storage else { panic!() };
    zstd::decode_all(&std::fs::read(folder.path(list)).unwrap()[..]).unwrap()
}

#[tokio::test]
async fn a_tile_waits_locked_and_goes_on_after_its_conversion() {
    let bench = Bench::new();
    let kim = bench.person("kim", Role::Member).await;
    put_old(&bench.app, A, 1, "kim", &good(A)).await;
    put_old(&bench.app, "base", 1, "owner", &good("base")).await;

    let before = bench.tile(A).await.unwrap();
    assert!(before.unconverted && before.problem.is_none());
    let refused = bench.claim(&kim, &[A]).await.refused(403, "not_allowed");
    assert!(refused["error"].as_str().unwrap().contains("converting"), "{refused}");
    bench.claim(OWNER, &["base"]).await.refused(403, "not_allowed");
    bench.claim(&kim, &[B]).await.good::<Claims>();
    // Looking goes on.
    let wish = json!({"blobs": [before.manifest.clone().unwrap().sha256]});
    bench.post(&kim, "/downloads", wish).await.good::<Downloads>();

    assert_eq!(convert::once(&bench.app).await.unwrap(), 0);
    let after = bench.tile(A).await.unwrap();
    assert_eq!((after.version, after.converted_from, after.unconverted), (2, Some(1), false));
    assert_eq!((after.by, after.at, after.note), (before.by, before.at, before.note));
    assert_eq!(versions(&bench, A).await, [(2, Some(1), None, "kim".into()), (1, None, None, "kim".into())]);
    assert_eq!(versions(&bench, "base").await.len(), 2);

    let text = stored(&bench, &after.manifest.unwrap().sha256);
    let new: Manifest = serde_json::from_slice(&text).unwrap();
    assert_eq!((&*new.format, &*new.objects[0].group), (FORMAT, "posts"));
    assert_eq!(Value::from(new.objects[0].fields.clone()), json!({"collision": "none"}));
    assert_eq!(serde_json::to_vec(&new).unwrap(), text, "an editor writes the same");

    // Its files are kept with it, and it is nobody's work.
    let files = bench.app.change(|tx, _| {
        let count = "SELECT COUNT(*) FROM version_blobs WHERE tile = ? AND version = 2";
        Ok(tx.query_row(count, [A], |r| r.get::<_, u32>(0))?)
    });
    assert_eq!(files.await.unwrap(), 2);
    assert_eq!(published(&bench, "kim").await, 1);

    bench.claim(&kim, &[A]).await.good::<Claims>();
    bench.store(&kim, &[&list("new"), &good(A)]).await;
    let refused = bench.publish(&kim, &[(A, 2, &good(A))]).await.refused(400, "bad_request");
    assert!(refused["error"].as_str().unwrap().contains("Update the editor"), "{refused}");
    bench.publish(&kim, &[(A, 2, &list("new"))]).await.good::<Published>();
    assert_eq!(bench.tile(A).await.unwrap().converted_from, None);

    convert::once(&bench.app).await.unwrap();
    let again = [bench.tile(A).await.unwrap().version, bench.tile("base").await.unwrap().version];
    assert_eq!(again, [3, 2], "again changes nothing");
}

#[tokio::test]
async fn tiles_of_every_format_of_before_become_current() {
    let bench = Bench::new();
    let kim = bench.person("kim", Role::Member).await;
    bench.claim(&kim, &[A]).await.good::<Claims>();
    let second = later("groningen-tile-2", B, "road", json!({"one_way": true}), b"pack");
    for (tile, list) in [(A, third(A)), (B, second), (C, good(C)), ("base", third("base"))] {
        put_old(&bench.app, tile, 1, "kim", &list).await;
    }
    for t in bench.tiles().await.tiles {
        assert!(t.unconverted, "{} waits", t.id);
    }
    // Locked, also for who has it claimed.
    bench.store(&kim, &[&list("new"), &third(A)]).await;
    for list in [list("new"), third(A)] {
        bench.publish(&kim, &[(A, 1, &list)]).await.refused(403, "not_allowed");
    }
    bench.claim(&kim, &[B]).await.refused(403, "not_allowed");

    assert_eq!(convert::once(&bench.app).await.unwrap(), 0);
    for (tile, kinds) in [(A, vec!["model", "signal"]), (B, vec!["model", "road"]), (C, vec!["model"]), ("base", vec!["model", "signal"])] {
        let after = bench.tile(tile).await.unwrap();
        assert_eq!((after.version, after.converted_from, after.unconverted, after.problem), (2, Some(1), false, None), "{tile}");
        let text = stored(&bench, &after.manifest.unwrap().sha256);
        let new = Manifest::read(&text, tile.parse().unwrap()).unwrap();
        assert_eq!(new.objects.iter().map(|o| o.kind.as_str()).collect::<Vec<_>>(), kinds);
        assert_eq!(serde_json::to_vec(&new).unwrap(), text, "an editor writes the same");
        assert!(new.packs.contains_key(&blob(b"pack").sha256));
        let files = bench.app.change(move |tx, _| {
            let text = "SELECT COUNT(*) FROM version_blobs WHERE tile = ?1 AND version = 2 AND sha256 IN
                (SELECT ?2 UNION SELECT manifest FROM versions WHERE tile = ?1 AND version = 2)";
            Ok(tx.query_row(text, [tile, blob(b"pack").sha256.as_str()], |r| r.get::<_, u32>(0))?)
        });
        assert_eq!(files.await.unwrap(), 2, "{tile} keeps its pack");
    }
    assert_eq!(bench.tile(A).await.unwrap().claim.unwrap().by, "kim");

    // An editor of before cannot bring the format back.
    let refused = bench.publish(&kim, &[(A, 2, &third(A))]).await.refused(400, "bad_request");
    assert!(refused["error"].as_str().unwrap().contains("Update the editor"), "{refused}");
    bench.publish(&kim, &[(A, 2, &list("new"))]).await.good::<Published>();
    // And what was the current version then comes back converted.
    let wish = json!({"tile": A, "version": 1});
    let restored: Restored = bench.post(OWNER, "/restore", wish).await.good();
    assert_eq!((restored.tile.version, restored.tile.unconverted), (4, false));
    let all: Versions = bench.get(OWNER, &format!("/tiles/{A}/versions")).await.good();
    let second = all.versions.into_iter().find(|v| v.version == 2).unwrap();
    assert_eq!(restored.tile.manifest, Some(second.manifest), "the same content is the same file");
}

#[tokio::test]
async fn what_its_format_did_not_have_yet_locks_a_tile() {
    let bench = Bench::new();
    let sign = json!({"design": "street-name"});
    put_old(&bench.app, A, 1, "kim", &later("groningen-tile-3", A, "sign", sign.clone(), b"pack")).await;
    put_old(&bench.app, B, 1, "kim", &later("groningen-tile-5", B, "sign", sign.clone(), b"pack")).await;
    put_old(&bench.app, C, 1, "kim", &later(FORMAT, C, "sign", sign, b"pack")).await;
    convert::once(&bench.app).await.unwrap();
    let tiles = bench.tiles().await.tiles;
    let state: Vec<_> = tiles.iter().map(|t| (t.version, t.unconverted, t.problem.is_some())).collect();
    assert_eq!(state, [(1, true, true), (1, true, true), (1, false, false)]);
}

#[tokio::test]
async fn a_claim_from_before_stays_and_cannot_be_published_too_early() {
    let bench = Bench::new();
    let kim = bench.person("kim", Role::Member).await;
    bench.claim(&kim, &[A]).await.good::<Claims>();
    put_old(&bench.app, A, 1, "kim", &good(A)).await;
    bench.store(&kim, &[&list("new"), &good(A)]).await;
    for list in [list("new"), good(A)] {
        let refused = bench.publish(&kim, &[(A, 1, &list)]).await.refused(403, "not_allowed");
        assert!(refused["error"].as_str().unwrap().contains("format of before"), "{refused}");
    }
    convert::once(&bench.app).await.unwrap();
    assert_eq!(bench.tile(A).await.unwrap().claim.unwrap().by, "kim");
    // The editor says by `converted_from` that it had this content.
    bench.publish(&kim, &[(A, 1, &list("new"))]).await.refused(409, "outdated");
    bench.publish(&kim, &[(A, 2, &list("new"))]).await.good::<Published>();
}

#[tokio::test]
async fn one_that_cannot_be_converted_stays_and_the_others_go_on() {
    let bench = Bench::new();
    let look = bench.person("look", Role::Viewer).await;
    put_old(&bench.app, A, 1, "kim", &old(A, json!({"hidden": true}), b"pack")).await;
    put_old(&bench.app, B, 1, "kim", b"no list at all").await;
    put_old(&bench.app, C, 1, "kim", &good(C)).await;
    assert_eq!(convert::once(&bench.app).await.unwrap(), 0);

    let tiles = bench.tiles().await.tiles;
    let state: Vec<_> = tiles.iter().map(|t| (t.version, t.unconverted)).collect();
    assert_eq!(state, [(1, true), (1, true), (2, false)]);
    assert!(tiles[0].problem.as_ref().unwrap().contains("hidden = true"), "{:?}", tiles[0].problem);
    assert!(tiles[1].problem.as_ref().unwrap().contains("unpacked"), "{:?}", tiles[1].problem);
    let seen: Value = bench.get(&look, "/tiles").await.good();
    assert_eq!(seen["tiles"][0]["unconverted"], true);
    let told = seen["tiles"][0]["problem"].as_str().unwrap();
    assert!(told.contains("an admin") && !told.contains("hidden"), "{told}");
    let refused = bench.claim(OWNER, &[A]).await.refused(403, "not_allowed");
    assert!(refused["error"].as_str().unwrap().contains("an admin"), "{refused}");

    // An admin puts another version in its place.
    put_old(&bench.app, A, 2, "kim", &good(A)).await;
    convert::once(&bench.app).await.unwrap();
    assert_eq!(bench.tile(A).await.unwrap().version, 3);
}

#[tokio::test]
async fn it_goes_on_where_it_stopped() {
    let bench = Bench::new();
    for tile in [A, B, C] {
        put_old(&bench.app, tile, 1, "kim", &good(tile)).await;
    }
    let app = bench.app.clone();
    let task = tokio::spawn(async move { convert::once(&app).await });
    while bench.tiles().await.tiles.iter().all(|t| t.unconverted) {
        tokio::task::yield_now().await;
    }
    task.abort();
    let _ = task.await;
    let folder = bench.folder.clone();
    drop(bench);

    let bench = Bench::reopen(&[], folder).unwrap();
    convert::once(&bench.app).await.unwrap();
    let tiles = bench.tiles().await.tiles;
    assert!(tiles.iter().all(|t| t.version == 2 && t.converted_from == Some(1)), "{tiles:?}");
}

#[tokio::test]
async fn claimed_tiles_are_first() {
    let bench = Bench::new();
    let kim = bench.person("kim", Role::Member).await;
    bench.claim(&kim, &[C]).await.good::<Claims>();
    for tile in [A, B, C] {
        put_old(&bench.app, tile, 1, "kim", &good(tile)).await;
    }
    let app = bench.app.clone();
    let task = tokio::spawn(async move { convert::once(&app).await });
    let first = loop {
        let tiles = bench.tiles().await.tiles;
        if let Some(t) = tiles.iter().find(|t| !t.unconverted) {
            break t.id.to_string();
        }
        tokio::task::yield_now().await;
    };
    task.await.unwrap().unwrap();
    assert_eq!(first, C);
}

#[tokio::test]
async fn a_version_of_before_comes_back_converted() {
    let bench = Bench::new();
    put_old(&bench.app, A, 1, "kim", &good(A)).await;
    let other = old(A, json!({"collisionType": "Visible Mesh"}), b"pack");
    put_old(&bench.app, A, 2, "sam", &other).await;
    convert::once(&bench.app).await.unwrap();
    // This has the content of the current one.
    let same = json!({"tile": A, "version": 2});
    bench.post(OWNER, "/restore", same).await.refused(400, "bad_request");
    let wish = json!({"tile": A, "version": 1});
    let restored: Restored = bench.post(OWNER, "/restore", wish).await.good();
    assert_eq!((restored.tile.version, restored.tile.unconverted), (4, false));
    let new: Manifest = serde_json::from_slice(&stored(&bench, &restored.tile.manifest.unwrap().sha256)).unwrap();
    assert_eq!(Value::from(new.objects[0].fields.clone()), json!({"collision": "none"}));
    let all = versions(&bench, A).await;
    assert_eq!(all[0], (4, None, Some(1), "owner".into()));
    assert_eq!(all[1], (3, Some(2), None, "sam".into()));
    bench.claim(OWNER, &[A]).await.good::<Claims>();
}

#[tokio::test]
async fn checking_changes_nothing() {
    let bench = Bench::new();
    put_old(&bench.app, A, 1, "kim", &good(A)).await;
    put_old(&bench.app, C, 1, "kim", &third(C)).await;
    let (folder, before) = (bench.folder.path().to_owned(), bench.tiles().await.tiles);
    let files = || walk(&folder.join("blobs"));
    let had = files();
    let storage = || Storage::Folder(Folder::to_look(folder.join("blobs")));
    convert::check(&folder.join("map.db"), &storage(), START).await.unwrap();
    put_old(&bench.app, B, 1, "kim", &old(B, json!({"hidden": true}), b"pack")).await;
    let failed = convert::check(&folder.join("map.db"), &storage(), START).await.unwrap_err();
    assert_eq!(failed, "1 tiles cannot be converted");
    assert_eq!(bench.tile(A).await.unwrap().version, before[0].version);
    assert_eq!(files().len(), had.len() + 1, "only the list that this test put there");
}

fn walk(folder: &std::path::Path) -> Vec<std::path::PathBuf> {
    let entries = std::fs::read_dir(folder).unwrap().map(|e| e.unwrap().path());
    let mut all: Vec<_> = entries.flat_map(|p| if p.is_dir() { walk(&p) } else { vec![p] }).collect();
    all.sort();
    all
}
