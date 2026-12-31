//! What everybody published, downloaded and uploaded on the last days on which they were active.

mod common;

use axum::http::Method;
use common::*;
use serde_json::{Value, json};
use shared::api::{ActiveDay, Claims, Downloads, People, Presence, Published, Restored, Role};

async fn last(bench: &Bench, name: &str) -> Vec<ActiveDay> {
    let people: People = bench.get(OWNER, "/people").await.good();
    let person = people.people.into_iter().find(|p| p.name == name);
    person.unwrap().days
}

/// Days since `START`, downloaded and uploaded.
async fn days(bench: &Bench, name: &str) -> Vec<(u64, u64, u64)> {
    let day = |d: &ActiveDay| {
        assert_eq!(d.day % DAY, 0);
        ((d.day - START / DAY * DAY) / DAY, d.downloaded, d.uploaded)
    };
    last(bench, name).await.iter().map(day).collect()
}

async fn published(bench: &Bench, name: &str) -> Vec<u64> {
    last(bench, name).await.iter().map(|d| d.published).collect()
}

async fn download(bench: &Bench, token: &str, content: &[u8]) -> Reply {
    let wish = json!({"blobs": [blob(content).sha256]});
    bench.post(token, "/downloads", wish).await
}

async fn work(bench: &Bench, token: &str, idle: u64) {
    let agent = json!({"name": "painter", "at": [0, 0, 0], "idle": idle});
    let wish = json!({"agents": [agent]});
    bench.post(token, "/presence", wish).await.good::<Presence>();
}

#[tokio::test]
async fn an_upload_counts_once_and_a_download_every_time() {
    let bench = Bench::new();
    let kim = bench.person("kim", Role::Member).await;
    let look = bench.person("look", Role::Viewer).await;
    bench.claim(&kim, &[A]).await.good::<Claims>();
    assert_eq!(days(&bench, "kim").await, []);

    bench.store(&kim, &[&list("manifest"), b"pack"]).await;
    let pack = json!({"note": "", "tiles": [
        {"tile": A, "base": 0, "manifest": blob(&list("manifest")).sha256, "blobs": [blob(b"pack").sha256]},
    ]});
    bench.post(&kim, "/publish", pack).await.good::<Published>();
    let (first, second) = (list("manifest").len() as u64 + 4, list("new").len() as u64);
    assert_eq!(days(&bench, "kim").await, [(0, 0, first)]);

    // What is in the storage already is not sent again.
    bench.claim(&kim, &[A]).await.good::<Claims>();
    bench.store(&kim, &[&list("manifest"), &list("new")]).await;
    bench.publish(&kim, &[(A, 1, &list("new"))]).await.good::<Published>();
    assert_eq!(days(&bench, "kim").await, [(0, 0, first + second)]);

    for _ in 0..2 {
        download(&bench, &look, b"pack").await.good::<Downloads>();
    }
    download(&bench, &look, b"unknown").await.refused(404, "not_found");
    download(&bench, OWNER, b"pack").await.good::<Downloads>();
    assert_eq!(days(&bench, "look").await, [(0, 8, 0)]);
    assert_eq!(days(&bench, "kim").await, [(0, 0, first + second)]);
}

#[tokio::test]
async fn an_upload_that_was_not_published_counts_when_it_goes_on() {
    let bench = Bench::new();
    let kim = bench.person("kim", Role::Member).await;
    bench.claim(&kim, &[A]).await.good::<Claims>();
    bench.store(&kim, &[b"pack"]).await;
    for _ in 0..2 {
        assert_eq!(bench.announce(&kim, &[b"pack"]).await.present.len(), 1);
        assert_eq!(days(&bench, "kim").await, [(0, 0, 4)]);
    }
}

#[tokio::test]
async fn the_last_three_days_with_work_are_given() {
    let bench = Bench::new();
    let kim = bench.person("kim", Role::Member).await;
    bench.claim(&kim, &[A]).await.good::<Claims>();
    bench.store(&kim, &[b"pack"]).await;
    let pack = json!({"note": "", "tiles": [
        {"tile": A, "base": 0, "manifest": blob(&list("a")).sha256, "blobs": [blob(b"pack").sha256]},
    ]});
    bench.store(&kim, &[&list("a")]).await;
    bench.post(&kim, "/publish", pack).await.good::<Published>();
    let sent = list("a").len() as u64 + 4;

    // Looking at the page, or an open editor in which nobody works, is no activity.
    bench.wait(DAY);
    bench.get(&kim, "/tiles").await.good::<Value>();
    work(&bench, &kim, HOUR).await;
    assert_eq!(days(&bench, "kim").await, [(0, 0, sent)]);

    bench.wait(DAY);
    work(&bench, &kim, 2).await;
    bench.wait(5 * DAY);
    download(&bench, &kim, b"pack").await.good::<Downloads>();
    work(&bench, &kim, 2).await;
    assert_eq!(days(&bench, "kim").await, [(7, 4, 0), (2, 0, 0), (0, 0, sent)]);
    bench.wait(DAY);
    work(&bench, &kim, 2).await;
    assert_eq!(days(&bench, "kim").await, [(8, 0, 0), (7, 4, 0), (2, 0, 0)]);

    // Work before midnight that is told after it belongs to the day before.
    bench.wait(2 * DAY - START % DAY + 60);
    work(&bench, &kim, 120).await;
    assert_eq!(days(&bench, "kim").await[0], (9, 0, 0));

    let gone = bench.call(OWNER, Method::DELETE, "/people/kim", ()).await;
    gone.good::<Value>();
    bench.person("kim", Role::Member).await;
    assert_eq!(days(&bench, "kim").await, []);
}

#[tokio::test]
async fn every_tile_of_a_publication_is_an_update_and_a_restored_one_is_not() {
    let bench = Bench::new();
    let kim = bench.person("kim", Role::Member).await;
    let ada = bench.person("ada", Role::Admin).await;
    let publish = async |tiles: &[(&str, u32, &[u8])]| {
        let names: Vec<&str> = tiles.iter().map(|t| t.0).collect();
        let contents: Vec<&[u8]> = tiles.iter().map(|t| t.2).collect();
        bench.claim(&kim, &names).await.good::<Claims>();
        bench.store(&kim, &contents).await;
        bench.publish(&kim, tiles).await.good::<Published>();
    };
    publish(&[(A, 0, &list("a")), (B, 0, &list("b"))]).await;
    bench.wait(DAY);
    publish(&[(A, 1, &list("c"))]).await;
    // Nothing new is sent, and it is an update all the same.
    publish(&[(A, 2, &list("a"))]).await;

    download(&bench, &ada, &list("a")).await.good::<Downloads>();
    let wish = json!({"tile": A, "version": 2});
    bench.post(&ada, "/restore", wish).await.good::<Restored>();
    assert_eq!(published(&bench, "kim").await, [2, 2]);
    assert_eq!(published(&bench, "ada").await, [0]);
}
