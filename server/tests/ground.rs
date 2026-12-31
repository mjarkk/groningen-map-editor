//! Taking the ground of a tile out of `base`, without being an admin.

mod common;

use axum::http::Method;
use common::*;
use serde_json::{Value, json};
use shared::api::{Claims, Published, Role};

const C: &str = "16986-10641";

fn part(tile: &str) -> String {
    format!("art/ground.{tile}.dae")
}

fn sha(pack: &str) -> String {
    blob(pack.as_bytes()).sha256.to_string()
}

fn ground(tile: &str) -> Value {
    let id: u64 = tile[..5].parse().unwrap();
    json!({"id": id, "kind": "model", "pos": [1.5, 2.0, 0.0], "shape": part(tile), "fields": {}})
}

/// A list with the ground of these tiles, and the pack in which each is.
fn list(tile: &str, parts: &[(&str, &str)]) -> Value {
    let mut all = json!({
        "format": shared::tile::FORMAT,
        "tile": tile,
        "packs": {},
        "objects": [{"id": 1, "kind": "sky", "pos": [0.0, 0.0, 0.0], "fields": {"brightness": 40.1}}],
        "shapes": {},
        "materials": {"grass": {"surface": "grass"}},
        "files": {},
        "loose": {},
    });
    for (tile, pack) in parts {
        all["packs"][sha(pack)] = json!({"size": pack.len(), "raw": 100});
        all["shapes"][part(tile)] =
            json!({"blob": sha(pack), "at": 0, "vertices": 4, "indices": 6, "parts": []});
        all["objects"].as_array_mut().unwrap().push(ground(tile));
    }
    all
}

fn pack(list: &str) -> Vec<u8> {
    zstd::encode_all(list.as_bytes(), 1).unwrap()
}

/// Kim has A claimed and sam B. In `base` lies the ground of three tiles, that of A and B in one pack.
async fn start() -> (Bench, String, String) {
    let bench = Bench::new();
    let base = list("base", &[(A, "ab"), (B, "ab"), (C, "c")]);
    let (base, empty) = (pack(&base.to_string()), pack(&list(A, &[]).to_string()));
    let all = [
        ("base", 0, &base[..]),
        (A, 0, &empty),
        (B, 0, &empty),
        (C, 0, &empty),
    ];
    bench.claim(OWNER, &all.map(|t| t.0)).await.good::<Claims>();
    bench.store(OWNER, &[&base, &empty]).await;
    bench.publish(OWNER, &all).await.good::<Published>();
    let kim = bench.person("kim", Role::Member).await;
    let sam = bench.person("sam", Role::Member).await;
    bench.claim(&kim, &[A]).await.good::<Claims>();
    bench.claim(&sam, &[B]).await.good::<Claims>();
    (bench, kim, sam)
}

/// Publishes a next version of a tile together with one of `base`.
async fn take(bench: &Bench, token: &str, tile: (&str, Value), base: (u32, &str)) -> Reply {
    let (own, rest) = (pack(&tile.1.to_string()), pack(base.1));
    bench.store(token, &[&own, &rest]).await;
    let new = [(tile.0, 1, &own[..]), ("base", base.0, &rest)];
    bench.publish_more(token, &new, json!({"keep": true})).await
}

#[tokio::test]
async fn who_has_a_tile_claimed_takes_its_ground() {
    let (bench, kim, sam) = start().await;
    let rest = list("base", &[(B, "ab"), (C, "c")]).to_string();
    let done = take(&bench, &kim, (A, list(A, &[(A, "ab")])), (1, &rest)).await;
    let tiles = done.good::<Published>().tiles.into_iter();
    let tiles: Vec<_> = tiles
        .map(|t| (t.id.to_string(), t.version, t.claim.is_some()))
        .collect();
    assert_eq!(tiles, [(A.into(), 2, true), ("base".into(), 2, false)]);

    // It is gone from `base`, so this would change nothing there.
    let again = pack(&rest);
    let new = [(A, 2, &again[..]), ("base", 2, &again)];
    bench.publish(&kim, &new).await.refused(403, "not_allowed");

    // Sam made this from the version before.
    let own = || (B, list(B, &[(B, "ab")]));
    let old = list("base", &[(A, "ab"), (C, "c")]).to_string();
    take(&bench, &sam, own(), (1, &old))
        .await
        .refused(409, "outdated");
    // Now that nothing in `base` uses the pack any more, it goes too.
    let rest = list("base", &[(C, "c")]).to_string();
    take(&bench, &sam, own(), (2, &rest))
        .await
        .good::<Published>();
    assert_eq!(bench.tile("base").await.unwrap().version, 3);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn of_two_at_once_one_is_first() {
    for _ in 0..10 {
        let (bench, kim, sam) = start().await;
        let (for_kim, for_sam) = (
            list("base", &[(B, "ab"), (C, "c")]).to_string(),
            list("base", &[(A, "ab"), (C, "c")]).to_string(),
        );
        let (a, b) = tokio::join!(
            take(&bench, &kim, (A, list(A, &[(A, "ab")])), (1, &for_kim)),
            take(&bench, &sam, (B, list(B, &[(B, "ab")])), (1, &for_sam)),
        );
        let mut both = [a.status.as_u16(), b.status.as_u16()];
        both.sort_unstable();
        assert_eq!(both, [200, 409]);
        let (a, b) = (bench.tile(A).await.unwrap(), bench.tile(B).await.unwrap());
        assert_eq!(
            a.version + b.version,
            3,
            "the tile of the other did not change either"
        );
    }
}

#[tokio::test]
async fn nothing_else_in_base_changes() {
    let (bench, kim, _) = start().await;
    let right = list("base", &[(B, "ab"), (C, "c")]);
    let with = |change: &dyn Fn(&mut Value)| {
        let mut list = right.clone();
        change(&mut list);
        list.to_string()
    };
    let text = right.to_string();
    for (what, base) in [
        ("a field that nobody knows", with(&|l| l["more"] = json!(1))),
        (
            "one in an object",
            with(&|l| l["objects"][0]["more"] = json!(1)),
        ),
        ("a field twice", text.replacen('{', r#"{"objects":[],"#, 1)),
        ("a space", text.replacen('{', "{ ", 1)),
        (
            "the sky",
            with(&|l| l["objects"][0]["fields"]["brightness"] = json!(40.2)),
        ),
        (
            "a new object",
            with(&|l| l["objects"].as_array_mut().unwrap().push(ground(A))),
        ),
        (
            "another order",
            with(&|l| l["objects"].as_array_mut().unwrap().reverse()),
        ),
        ("no material", with(&|l| l["materials"] = json!({}))),
        (
            "a picture",
            with(&|l| l["files"]["art/a.png"] = json!({"blob": sha("a"), "size": 1})),
        ),
        (
            "another model",
            with(&|l| l["shapes"][part(B)]["at"] = json!(8)),
        ),
        (
            "a pack that is still used",
            with(&|l| l["packs"] = json!({})),
        ),
        (
            "a pack more",
            with(&|l| l["packs"][sha("a")] = json!({"size": 1, "raw": 1})),
        ),
        (
            "the ground of another tile",
            list("base", &[(C, "c")]).to_string(),
        ),
        (
            "only that of another tile",
            list("base", &[(A, "ab"), (C, "c")]).to_string(),
        ),
        (
            "nothing",
            list("base", &[(A, "ab"), (B, "ab"), (C, "c")]).to_string(),
        ),
    ] {
        let reply = take(&bench, &kim, (A, list(A, &[(A, "ab")])), (1, &base)).await;
        assert_eq!(reply.status, 403, "{what}");
        reply.refused(403, "not_allowed");
    }
    take(&bench, &kim, (A, list(A, &[(A, "ab")])), (1, "no list"))
        .await
        .refused(400, "bad_request");
    assert_eq!(bench.tile("base").await.unwrap().version, 1);
    assert_eq!(bench.tile(A).await.unwrap().version, 1);
    take(&bench, &kim, (A, list(A, &[(A, "ab")])), (1, &text))
        .await
        .good::<Published>();
}

#[tokio::test]
async fn it_must_be_free_to_take_and_get_somewhere() {
    let (bench, kim, sam) = start().await;
    let rest = list("base", &[(B, "ab"), (C, "c")]).to_string();
    let own = || (A, list(A, &[(A, "ab")]));
    let said = take(&bench, &kim, (A, list(A, &[])), (1, &rest)).await;
    let said = said.refused(403, "not_allowed").to_string();
    assert!(said.contains("no ground"), "{said}");
    take(&bench, &sam, own(), (1, &rest))
        .await
        .refused(409, "not_yours");

    bench.claim(OWNER, &["base"]).await.good::<Claims>();
    let said = take(&bench, &kim, own(), (1, &rest))
        .await
        .refused(409, "not_yours");
    assert_eq!(said["taken"][0]["tile"], "base");
    // Who has it claimed changes what they like.
    let more = list("base", &[]).to_string();
    bench
        .post(&kim, "/claims/release", json!({"tiles": [A]}))
        .await
        .good::<Value>();
    bench.claim(OWNER, &[A]).await.good::<Claims>();
    take(&bench, OWNER, (A, list(A, &[])), (1, &more))
        .await
        .good::<Published>();
}

#[tokio::test]
async fn who_is_no_admin_any_more_does_not_keep_base() {
    let (bench, _, _) = start().await;
    let ada = bench.person("ada", Role::Admin).await;
    bench.claim(&ada, &[C, "base"]).await.good::<Claims>();
    let role = json!({"role": "member"});
    bench
        .call(OWNER, Method::PUT, "/people/ada", role)
        .await
        .good::<Value>();
    let none = list("base", &[]).to_string();
    take(&bench, &ada, (C, list(C, &[])), (1, &none))
        .await
        .refused(409, "not_yours");

    let base = [("base", 1, &pack(&none)[..])];
    bench.publish(&ada, &base).await.refused(403, "not_allowed");
    bench
        .post(OWNER, "/claims/release", json!({"tiles": ["base"]}))
        .await
        .good::<Value>();
    bench.publish(OWNER, &base).await.refused(409, "not_yours");
}

#[tokio::test]
async fn a_list_that_unpacks_to_too_much_is_refused() {
    let (bench, kim, _) = start().await;
    let rest = list("base", &[(B, "ab"), (C, "c")]).to_string();
    let mut own = list(A, &[(A, "ab")]);
    own["loose"]["much"] = "a".repeat(64 << 20).into();
    take(&bench, &kim, (A, own), (1, &rest))
        .await
        .refused(413, "too_large");
}
