//! The rules of `docs/server.md`, against the real addresses.

mod common;

use std::sync::Arc;

use axum::body::Body;
use axum::http::{Method, Request};
use common::*;
use serde_json::{Value, json};
use server::tidy;
use shared::api::{
    Claims, Downloads, Me, NewToken, People, Published, Released, Restored, Role, Versions,
};

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn one_of_many_gets_the_claim() {
    let bench = Bench::new();
    let mut tokens = Vec::new();
    for i in 0..32 {
        tokens.push(bench.person(&format!("p{i}"), Role::Member).await);
    }
    for round in 0..5 {
        // Overlapping wishes in different order, so that half a claim would show.
        let tiles = [format!("1698{round}-10640"), format!("1698{round}-10641")];
        let tasks: Vec<_> = tokens
            .iter()
            .cloned()
            .enumerate()
            .map(|(i, token)| {
                let (bench, mut tiles) = (bench.clone(), tiles.clone());
                tiles.rotate_left(i % 2);
                tokio::spawn(async move {
                    let wish = json!({"tiles": tiles});
                    bench.post(&token, "/claims", wish).await.status.as_u16()
                })
            })
            .collect();
        let mut won = 0;
        for task in tasks {
            match task.await.unwrap() {
                200 => won += 1,
                other => assert_eq!(other, 409),
            }
        }
        assert_eq!(won, 1);
        let first = bench.tile(&tiles[0]).await.unwrap().claim.unwrap().by;
        assert_eq!(
            bench.tile(&tiles[1]).await.unwrap().claim.unwrap().by,
            first
        );
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn one_of_many_publications_counts() {
    let bench = Bench::new();
    let token = bench.person("kim", Role::Member).await;
    bench.claim(&token, &[A]).await.good::<Claims>();
    let contents: Vec<Vec<u8>> = (0..16).map(|i| list(&format!("work {i}"))).collect();
    for content in &contents {
        bench.store(&token, &[content]).await;
    }
    let tasks: Vec<_> = contents
        .into_iter()
        .map(|content| {
            let (bench, token) = (bench.clone(), token.clone());
            tokio::spawn(async move {
                let more = json!({"keep": true});
                let reply = bench.publish_more(&token, &[(A, 0, &content)], more).await;
                reply.status.as_u16()
            })
        })
        .collect();
    let mut won = 0;
    for task in tasks {
        won += u32::from(task.await.unwrap() == 200);
    }
    assert_eq!(won, 1);
    let versions: Versions = bench
        .get(&token, &format!("/tiles/{A}/versions"))
        .await
        .good();
    assert_eq!(versions.versions.len(), 1);
}

#[tokio::test]
async fn claims_come_all_or_none() {
    let bench = Bench::new();
    let (kim, noor) = (
        bench.person("kim", Role::Member).await,
        bench.person("noor", Role::Member).await,
    );
    bench.claim(&kim, &[A]).await.good::<Claims>();
    let refused = bench.claim(&noor, &[B, A]).await.refused(409, "taken");
    assert_eq!(refused["taken"][0]["tile"], A);
    assert_eq!(refused["taken"][0]["by"], "kim");
    assert_eq!(refused["taken"].as_array().unwrap().len(), 1);
    assert!(bench.tile(B).await.is_none());

    // The same tile twice is one claim.
    let claims: Claims = bench.claim(&noor, &[B, B]).await.good();
    assert_eq!(claims.claims.len(), 1);
}

#[tokio::test]
async fn letting_go() {
    let bench = Bench::new();
    let (kim, noor) = (
        bench.person("kim", Role::Member).await,
        bench.person("noor", Role::Member).await,
    );
    bench.claim(&kim, &[A]).await.good::<Claims>();
    bench.claim(&noor, &[B]).await.good::<Claims>();
    let both = json!({"tiles": [B, A]});
    let refused = bench.post(&noor, "/claims/release", &both).await;
    assert_eq!(refused.refused(409, "not_yours")["taken"][0]["by"], "kim");
    assert!(bench.tile(B).await.unwrap().claim.is_some(), "all or none");

    let own = json!({"tiles": [B, "16980-10640"]});
    let released: Released = bench.post(&noor, "/claims/release", own).await.good();
    assert_eq!(released.released.len(), 1);
    let released: Released = bench.post(OWNER, "/claims/release", both).await.good();
    assert_eq!(released.released[0].to_string(), A);
}

#[tokio::test]
async fn from_claim_to_download() {
    let bench = Bench::new();
    let kim = bench.person("kim", Role::Member).await;
    let look = bench.person("look", Role::Viewer).await;
    bench.claim(&kim, &[A, B]).await.good::<Claims>();
    bench
        .store(&kim, &[&list("manifest a"), &list("manifest b"), b"pack"])
        .await;
    let pack = blob(b"pack").sha256;
    let published: Published = bench
        .publish_more(
            &kim,
            &[(A, 0, &list("manifest a")), (B, 0, &list("manifest b"))],
            json!({"note": "two houses", "tiles": [
                {"tile": A, "base": 0, "manifest": blob(&list("manifest a")).sha256, "blobs": [pack, pack]},
                {"tile": B, "base": 0, "manifest": blob(&list("manifest b")).sha256, "blobs": [pack]},
            ]}),
        )
        .await
        .good();
    let tile = &published.tiles[0];
    assert_eq!((tile.version, tile.by.as_deref()), (1, Some("kim")));
    assert_eq!(tile.manifest, Some(blob(&list("manifest a"))));
    assert_eq!(tile.note.as_deref(), Some("two houses"));
    assert!(tile.claim.is_none(), "publishing ends the claim");

    let wish = json!({"blobs": [blob(&list("manifest a")).sha256, pack]});
    let downloads: Downloads = bench.post(&look, "/downloads", wish).await.good();
    assert_eq!(downloads.expires, START + 3600);
    for download in &downloads.blobs {
        let reply = bench.fetch(&download.url).await;
        assert_eq!(reply.status, 200);
        assert_eq!(blob(&reply.body).sha256, download.sha256);
        assert_eq!(reply.body.len() as u64, download.size);
    }
    let wish = json!({"blobs": [pack, blob(b"never seen").sha256]});
    let missing = bench.post(&look, "/downloads", wish).await;
    assert_eq!(
        missing.refused(404, "not_found")["missing"],
        json!([blob(b"never seen").sha256])
    );

    // What is there does not have to be sent again.
    bench.claim(&kim, &[A]).await.good::<Claims>();
    let again = bench.announce(&kim, &[b"pack", &list("new")]).await;
    assert_eq!((again.present, again.blobs.len()), (vec![pack], 1));
}

#[tokio::test]
async fn publishing_is_refused_without_a_claim_or_with_an_old_base() {
    let bench = Bench::new();
    let (kim, noor) = (
        bench.person("kim", Role::Member).await,
        bench.person("noor", Role::Member).await,
    );
    bench.claim(&kim, &[A]).await.good::<Claims>();
    bench.store(&kim, &[&list("one"), &list("two")]).await;
    let refused = bench.publish(&noor, &[(A, 0, &list("one"))]).await;
    assert_eq!(refused.refused(409, "not_yours")["taken"][0]["by"], "kim");
    bench
        .publish(OWNER, &[(A, 0, &list("one"))])
        .await
        .refused(409, "not_yours");

    bench
        .publish(&kim, &[(A, 0, &list("one"))])
        .await
        .good::<Published>();
    bench
        .publish(&kim, &[(A, 1, &list("two"))])
        .await
        .refused(409, "not_yours");
    bench.claim(&noor, &[A]).await.good::<Claims>();
    let refused = bench.publish(&noor, &[(A, 0, &list("two"))]).await;
    let refused = refused.refused(409, "outdated");
    assert_eq!(
        (&refused["tiles"][0]["id"], &refused["tiles"][0]["version"]),
        (&json!(A), &json!(1))
    );
    bench
        .publish(&noor, &[(A, 2, &list("two"))])
        .await
        .refused(409, "outdated");
    bench
        .publish(&noor, &[(A, 1, &list("two"))])
        .await
        .good::<Published>();
}

#[tokio::test]
async fn two_tiles_change_together_or_not_at_all() {
    let bench = Bench::new();
    let kim = bench.person("kim", Role::Member).await;
    bench.claim(&kim, &[A, B]).await.good::<Claims>();
    bench.store(&kim, &[&list("a"), &list("b")]).await;
    bench
        .publish(&kim, &[(A, 0, &list("a")), (B, 1, &list("b"))])
        .await
        .refused(409, "outdated");
    let twice = bench.publish(&kim, &[(A, 0, &list("a")), (A, 0, &list("b"))]).await;
    twice.refused(400, "bad_request");
    let missing = bench
        .publish(&kim, &[(A, 0, &list("a")), (B, 0, &list("unknown"))])
        .await;
    assert_eq!(
        missing.refused(409, "missing_blobs")["missing"],
        json!([blob(&list("unknown")).sha256])
    );
    let a = bench.tile(A).await.unwrap();
    assert!(a.version == 0 && a.claim.is_some());
}

#[tokio::test]
async fn an_announced_file_that_never_came_is_missing() {
    let bench = Bench::new();
    let kim = bench.person("kim", Role::Member).await;
    bench.claim(&kim, &[A]).await.good::<Claims>();
    let upload = bench.announce(&kim, &[&list("promised")]).await.blobs.remove(0);
    bench
        .publish(&kim, &[(A, 0, &list("promised"))])
        .await
        .refused(409, "missing_blobs");

    // Other content, less, more.
    let right = list("promised");
    let turned: Vec<u8> = right.iter().rev().copied().collect();
    for wrong in [&turned[..], &right[1..], &[&right[..], b"!"].concat()] {
        bench.put(&upload, wrong).await.refused(400, "bad_request");
    }
    bench
        .publish(&kim, &[(A, 0, &list("promised"))])
        .await
        .refused(409, "missing_blobs");
    let unfinished = bench.folder.path().join("blobs/unfinished");
    assert_eq!(std::fs::read_dir(unfinished).unwrap().count(), 0);

    assert_eq!(bench.put(&upload, &list("promised")).await.status, 200);
    // Broken off between upload and publication: nothing is sent again.
    let again = bench.announce(&kim, &[&list("promised")]).await;
    assert_eq!((again.present.len(), again.blobs.len()), (1, 0));
    bench
        .publish(&kim, &[(A, 0, &list("promised"))])
        .await
        .good::<Published>();
}

#[tokio::test]
async fn a_file_that_vanished_is_noticed() {
    let bench = Bench::new();
    let kim = bench.person("kim", Role::Member).await;
    bench.claim(&kim, &[A]).await.good::<Claims>();
    bench.store(&kim, &[&list("whole")]).await;
    let sha = blob(&list("whole")).sha256;
    let path = bench
        .folder
        .path()
        .join("blobs")
        .join(&sha.as_str()[..2])
        .join(sha.as_str());
    std::fs::write(path, b"cut").unwrap();
    bench
        .publish(&kim, &[(A, 0, &list("whole"))])
        .await
        .refused(409, "missing_blobs");
}

#[tokio::test]
async fn keep_goes_on() {
    let bench = Bench::new();
    let kim = bench.person("kim", Role::Member).await;
    bench.claim(&kim, &[A]).await.good::<Claims>();
    bench.store(&kim, &[&list("1"), &list("2")]).await;
    let more = json!({"keep": true});
    let published: Published = bench.publish_more(&kim, &[(A, 0, &list("1"))], more).await.good();
    assert_eq!(published.tiles[0].claim.as_ref().unwrap().by, "kim");
    let published: Published = bench.publish(&kim, &[(A, 1, &list("2"))]).await.good();
    assert_eq!(
        (published.tiles[0].version, &published.tiles[0].claim),
        (2, &None)
    );
}

#[tokio::test]
async fn roles() {
    let bench = Bench::new();
    let look = bench.person("look", Role::Viewer).await;
    let kim = bench.person("kim", Role::Member).await;
    let ada = bench.person("ada", Role::Admin).await;
    let me: Me = bench.get(&look, "/me").await.good();
    assert_eq!(
        (me.name.as_str(), me.role, me.protocol),
        ("look", Role::Viewer, shared::api::PROTOCOL)
    );

    bench.claim(&look, &[A]).await.refused(403, "not_allowed");
    let wish = json!({"blobs": [blob(&list("x"))]});
    bench
        .post(&look, "/uploads", &wish)
        .await
        .refused(403, "not_allowed");
    bench
        .publish(&look, &[(A, 0, &list("x"))])
        .await
        .refused(403, "not_allowed");
    // A member needs a claim, an admin does not.
    bench
        .post(&kim, "/uploads", &wish)
        .await
        .refused(403, "not_allowed");
    assert_eq!(bench.post(&ada, "/uploads", &wish).await.status, 200);

    let restore = json!({"tile": A, "version": 1});
    for (method, path, body) in [
        (Method::GET, "/people", json!(null)),
        (
            Method::POST,
            "/people",
            json!({"name": "eve", "role": "admin"}),
        ),
        (Method::POST, "/people/kim/token", json!(null)),
        (Method::PUT, "/people/kim", json!({"role": "admin"})),
        (Method::DELETE, "/people/ada", json!(null)),
        (Method::POST, "/restore", restore),
    ] {
        let refused = bench.call(&kim, method, path, body).await;
        refused.refused(403, "not_allowed");
    }

    // Somebody who may only look any more cannot finish what they began.
    bench.claim(&kim, &[A]).await.good::<Claims>();
    bench.store(&kim, &[&list("x")]).await;
    let role = json!({"role": "viewer"});
    assert_eq!(
        bench
            .call(&ada, Method::PUT, "/people/KIM", role)
            .await
            .json()["name"],
        "kim"
    );
    bench
        .publish(&kim, &[(A, 0, &list("x"))])
        .await
        .refused(403, "not_allowed");
    let wish = json!({"tiles": [A]});
    bench
        .post(&kim, "/claims/release", wish)
        .await
        .good::<Released>();
}

#[tokio::test]
async fn base_is_for_admins() {
    let bench = Bench::new();
    let kim = bench.person("kim", Role::Member).await;
    let ada = bench.person("ada", Role::Admin).await;
    bench
        .claim(&kim, &[A, "base"])
        .await
        .refused(403, "not_allowed");
    assert!(bench.tile(A).await.is_none());
    bench.claim(&ada, &["base"]).await.good::<Claims>();
    bench.store(&ada, &[&list("sky")]).await;
    let role = json!({"role": "member"});
    bench
        .call(OWNER, Method::PUT, "/people/ada", role)
        .await
        .good::<Value>();
    bench
        .publish(&ada, &[("base", 0, &list("sky"))])
        .await
        .refused(403, "not_allowed");
    let role = json!({"role": "admin"});
    bench
        .call(OWNER, Method::PUT, "/people/ada", role)
        .await
        .good::<Value>();
    bench
        .publish(&ada, &[("base", 0, &list("sky"))])
        .await
        .good::<Published>();
    assert_eq!(bench.tile("base").await.unwrap().version, 1);
}

#[tokio::test]
async fn people_come_and_go() {
    let bench = Bench::new();
    let kim = bench.person("Kim", Role::Member).await;
    assert!(kim.starts_with("gme_") && kim.len() == 47, "{kim}");
    for name in [
        "kim",
        "Owner",
        "",
        ".",
        "..",
        "a &list(",
        ")é",
        "../x",
        &"a".repeat(33),
    ] {
        let wish = json!({"name": name, "role": "member"});
        bench
            .post(OWNER, "/people", wish)
            .await
            .refused(400, "bad_request");
    }

    bench.claim(&kim, &[A]).await.good::<Claims>();
    let new: NewToken = bench.post(OWNER, "/people/kim/token", ()).await.good();
    bench.get(&kim, "/me").await.refused(401, "no_access");
    bench.get(&new.token, "/me").await.good::<Me>();
    assert!(bench.tile(A).await.unwrap().claim.is_some());

    bench.wait(59);
    bench.get(&new.token, "/me").await.good::<Me>();
    let people: People = bench.get(OWNER, "/people").await.good();
    assert_eq!(
        (people.people.len(), people.people[0].last_seen),
        (1, Some(START))
    );
    bench.wait(1);
    bench.get(&new.token, "/me").await.good::<Me>();
    let people: People = bench.get(OWNER, "/people").await.good();
    assert_eq!(people.people[0].last_seen, Some(START + 60));

    bench.store(&new.token, &[&list("work")]).await;
    bench
        .publish_more(&new.token, &[(A, 0, &list("work"))], json!({"keep": true}))
        .await
        .good::<Published>();
    let gone = bench.call(OWNER, Method::DELETE, "/people/KIM", ()).await;
    assert_eq!(gone.good::<Value>(), json!({}));
    bench.get(&new.token, "/me").await.refused(401, "no_access");
    let tile = bench.tile(A).await.unwrap();
    assert_eq!((tile.claim, tile.by.as_deref()), (None, Some("Kim")));
    bench
        .call(OWNER, Method::DELETE, "/people/kim", ())
        .await
        .refused(404, "not_found");
    bench
        .call(OWNER, Method::DELETE, "/people/owner", ())
        .await
        .refused(400, "bad_request");
}

#[tokio::test]
async fn tokens_are_kept_as_hashes_only() {
    let bench = Bench::new();
    let kim = bench.person("kim", Role::Member).await;
    bench.get(&kim, "/me").await.good::<Me>();
    for file in ["map.db", "map.db-wal"] {
        let bytes = std::fs::read(bench.folder.path().join(file)).unwrap_or_default();
        for token in [kim.as_str(), &kim[4..], OWNER] {
            assert!(
                !bytes.windows(token.len()).any(|w| w == token.as_bytes()),
                "{file}"
            );
        }
    }
    for token in ["", "gme_", "gme_wrong", &kim[..46]] {
        bench.get(token, "/tiles").await.refused(401, "no_access");
    }
    let request = Request::get("/api/v1/me").body(Body::empty()).unwrap();
    bench.send(request).await.refused(401, "no_access");
}

#[tokio::test]
async fn restoring_makes_a_new_version() {
    let bench = Bench::new();
    let kim = bench.person("kim", Role::Member).await;
    bench.claim(&kim, &[A]).await.good::<Claims>();
    bench.store(&kim, &[&list("good"), &list("bad")]).await;
    let keep = json!({"keep": true});
    bench
        .publish_more(&kim, &[(A, 0, &list("good"))], keep.clone())
        .await
        .good::<Published>();
    bench
        .publish_more(&kim, &[(A, 1, &list("bad"))], keep)
        .await
        .good::<Published>();

    let wish = json!({"tile": A, "version": 1});
    let refused = bench.post(OWNER, "/restore", &wish).await;
    assert_eq!(refused.refused(409, "taken")["taken"][0]["by"], "kim");
    bench
        .post(&kim, "/claims/release", json!({"tiles": [A]}))
        .await
        .good::<Released>();
    bench
        .post(OWNER, "/restore", json!({"tile": A, "version": 2}))
        .await
        .refused(400, "bad_request");
    bench
        .post(OWNER, "/restore", json!({"tile": A, "version": 9}))
        .await
        .refused(404, "not_found");
    let restored: Restored = bench.post(OWNER, "/restore", &wish).await.good();
    assert_eq!(
        (restored.tile.version, restored.tile.manifest),
        (3, Some(blob(&list("good"))))
    );

    let versions: Versions = bench
        .get(&kim, &format!("/tiles/{A}/versions"))
        .await
        .good();
    let list: Vec<_> = versions
        .versions
        .iter()
        .map(|v| (v.version, v.restored_from, v.by.as_str()))
        .collect();
    assert_eq!(
        list,
        [(3, Some(1), "owner"), (2, None, "kim"), (1, None, "kim")]
    );
}

#[tokio::test]
async fn the_whole_province_can_be_claimed_and_no_more() {
    let bench = Bench::new();
    let kim = bench.person("kim", Role::Member).await;
    // Rottumerplaat, Ter Apel and Bad Nieuweschans.
    let far = ["16973-10592", "17026-10692", "17040-10646"];
    bench.claim(&kim, &far).await.good::<Claims>();
    // Assen, and nowhere near.
    for outside in ["16981-10674", "1-1"] {
        for who in [kim.as_str(), OWNER] {
            bench
                .claim(who, &[outside])
                .await
                .refused(403, "not_allowed");
        }
        bench
            .claim(&kim, &[A, outside])
            .await
            .refused(403, "not_allowed");
    }
    bench.claim(OWNER, &["base"]).await.good::<Claims>();

    let tiles = bench.tiles().await;
    assert_eq!(tiles.area, shared::province::AROUND);
    assert_eq!(tiles.rows, shared::province::ROWS);
}

/// The area could be set before, so there may be versions of tiles outside the province.
#[tokio::test]
async fn a_tile_that_was_made_can_be_claimed_wherever_it_is() {
    let folder = Arc::new(tempfile::tempdir().unwrap());
    let bench = Bench::reopen(&[], folder.clone()).unwrap();
    bench.claim(OWNER, &[A]).await.good::<Claims>();
    bench.store(OWNER, &[&list("x")]).await;
    bench
        .publish(OWNER, &[(A, 0, &list("x"))])
        .await
        .good::<Published>();
    let assen = "16981-10674";
    bench
        .claim(OWNER, &[assen])
        .await
        .refused(403, "not_allowed");
    let file = std::fs::read_dir(folder.path())
        .unwrap()
        .map(|e| e.unwrap().path())
        .find(|p| std::fs::read(p).is_ok_and(|b| b.starts_with(b"SQLite format 3")))
        .unwrap();
    rusqlite::Connection::open(file)
        .unwrap()
        .execute(
            "INSERT INTO versions SELECT ?, version, manifest, by, at, note, NULL FROM versions WHERE tile = ?",
            [assen, A],
        )
        .unwrap();
    bench.claim(OWNER, &[assen]).await.good::<Claims>();
}

#[tokio::test]
async fn input_is_limited() {
    let bench = Bench::new();
    let kim = bench.person("kim", Role::Member).await;
    let many: Vec<String> = (0..101).map(|i| format!("{}-10641", 16900 + i)).collect();
    let many: Vec<&str> = many.iter().map(String::as_str).collect();
    bench.claim(&kim, &many).await.refused(400, "bad_request");
    bench.claim(&kim, &[]).await.refused(400, "bad_request");
    bench
        .claim(&kim, &["../etc"])
        .await
        .refused(400, "bad_request");
    let wish = json!({"tiles": [A], "force": true});
    bench
        .post(&kim, "/claims", wish)
        .await
        .refused(400, "bad_request");
    let wish = json!({"tiles": [A], "note": "é".repeat(501)});
    bench
        .post(&kim, "/claims", wish)
        .await
        .refused(400, "bad_request");
    let wish = json!({"tiles": [A], "note": "é".repeat(500)});
    bench.post(&kim, "/claims", wish).await.good::<Claims>();
    let wish = json!({"tiles": [A], "note": "x".repeat(70_000)});
    bench
        .post(&kim, "/claims", wish)
        .await
        .refused(413, "too_large");

    let mut large = blob(b"x");
    large.size = (64 << 20) + 1;
    bench
        .post(&kim, "/uploads", json!({"blobs": [large]}))
        .await
        .refused(413, "too_large");
    let blobs: Vec<_> = (0..201u32).map(|i| blob(&i.to_le_bytes())).collect();
    bench
        .post(&kim, "/uploads", json!({"blobs": blobs}))
        .await
        .refused(400, "bad_request");
    let shas: Vec<_> = blobs.iter().map(|b| &b.sha256).collect();
    bench
        .post(&kim, "/downloads", json!({"blobs": shas}))
        .await
        .refused(400, "bad_request");
    let mut other = blob(b"x");
    other.size = 2;
    bench
        .post(&kim, "/uploads", json!({"blobs": [blob(b"x"), other]}))
        .await
        .refused(400, "bad_request");

    bench.get(&kim, "/nothing").await.refused(404, "not_found");
    bench
        .call(&kim, Method::DELETE, "/me", ())
        .await
        .refused(405, "bad_request");
    bench
        .get(&kim, "/tiles/16984_10641/versions")
        .await
        .refused(400, "bad_request");

    // A publication may be much longer than other requests.
    let shas: Vec<_> = (0..5000u32)
        .map(|i| blob(&i.to_le_bytes()).sha256)
        .collect();
    let wish =
        json!({"tiles": [{"tile": A, "base": 0, "manifest": shas[0], "blobs": shas}], "note": ""});
    let missing = bench
        .post(&kim, "/publish", wish)
        .await
        .refused(409, "missing_blobs");
    assert_eq!(missing["missing"].as_array().unwrap().len(), 5000);
}

#[tokio::test]
async fn files_nobody_published_go_away() {
    let bench = Bench::new();
    let kim = bench.person("kim", Role::Member).await;
    bench.claim(&kim, &[A]).await.good::<Claims>();
    bench
        .store(&kim, &[&list("used"), &list("left"), &list("wanted again")])
        .await;
    bench
        .publish_more(&kim, &[(A, 0, &list("used"))], json!({"keep": true}))
        .await
        .good::<Published>();
    let there = |content: &[u8]| {
        let sha = blob(content).sha256;
        bench
            .folder
            .path()
            .join("blobs")
            .join(&sha.as_str()[..2])
            .join(sha.as_str())
            .exists()
    };
    // Whoever still has a claim after 6 days worked all the time.
    bench.wait(6 * DAY);
    bench.claim(&kim, &[A]).await.good::<Claims>();
    assert_eq!(
        bench.announce(&kim, &[&list("wanted again")]).await.present.len(),
        1
    );
    bench.wait(DAY);
    tidy::once(&bench.app).await.unwrap();
    assert!(there(&list("left")), "exactly 7 days is not more than 7 days");
    bench.wait(1);
    tidy::once(&bench.app).await.unwrap();
    assert!(there(&list("used")) && there(&list("wanted again")) && !there(&list("left")));

    bench.claim(&kim, &[A]).await.good::<Claims>();
    let again = bench.announce(&kim, &[&list("left"), &list("used")]).await;
    assert_eq!(
        (again.present, again.blobs.len()),
        (vec![blob(&list("used")).sha256], 1)
    );
    // Claims that are over are taken out too.
    bench.wait(7 * DAY);
    tidy::once(&bench.app).await.unwrap();
    assert!(bench.tile(A).await.unwrap().claim.is_none());
}

#[tokio::test]
async fn it_goes_on_after_a_restart() {
    let bench = Bench::new();
    let kim = bench.person("kim", Role::Admin).await;
    bench.claim(&kim, &[A]).await.good::<Claims>();
    bench.store(&kim, &[&list("x")]).await;
    bench
        .publish_more(&kim, &[(A, 0, &list("x"))], json!({"keep": true}))
        .await
        .good::<Published>();
    let wish = json!({"blobs": [blob(&list("x")).sha256]});
    let before: Downloads = bench.post(&kim, "/downloads", &wish).await.good();
    let folder = bench.folder.clone();
    drop(bench);

    let bench = Bench::reopen(&[], folder.clone()).unwrap();
    let tiles = bench.get(&kim, "/tiles").await.json();
    assert_eq!(
        (
            &tiles["tiles"][0]["version"],
            &tiles["tiles"][0]["claim"]["by"]
        ),
        (&json!(1), &json!("kim"))
    );
    assert_eq!(bench.fetch(&before.blobs[0].url).await.body, list("x"));
    drop(bench);

    let r2 = [
        ("R2_ACCOUNT_ID", "a"),
        ("R2_BUCKET", "map"),
        ("R2_ACCESS_KEY_ID", "k"),
        ("R2_SECRET_ACCESS_KEY", "s"),
    ];
    let mistake = Bench::reopen(&r2, folder).err().unwrap();
    assert!(mistake.contains("folder"), "{mistake}");
}

#[tokio::test]
async fn all_tiles_of_the_first_division_can_be_claimed() {
    let bench = Bench::new();
    let kim = bench.person("kim", Role::Member).await;
    // The south-west corner lies in Drenthe.
    let corners = ["16975-10635", "16987-10635", "16975-10646", "16987-10646"];
    let claims: Claims = bench.claim(&kim, &corners).await.good();
    assert_eq!(claims.claims.len(), 4);
}
