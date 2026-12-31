//! Who is at work where, and the number that says when to ask for the tiles again.

mod common;

use axum::http::Method;
use common::*;
use serde_json::{Value, json};
use server::tidy;
use shared::api::{Claims, MOST_AGENTS, Presence, Published, Restored, Role};

fn agent(name: &str) -> Value {
    json!({"name": name, "at": [1.5, -20.0, 3.0], "eye": [10.0, 0.0, 30.0], "fov": 60.0, "doing": "roofs", "idle": 2})
}

async fn tell(bench: &Bench, token: &str, agents: Vec<Value>) -> Presence {
    bench
        .post(token, "/presence", json!({"agents": agents}))
        .await
        .good()
}

async fn look(bench: &Bench) -> Presence {
    bench.get(OWNER, "/presence").await.good()
}

fn names(presence: &Presence) -> Vec<(&str, usize)> {
    presence
        .people
        .iter()
        .map(|p| (p.name.as_str(), p.agents.len()))
        .collect()
}

#[tokio::test]
async fn everybody_sees_everybody_for_45_seconds() {
    let bench = Bench::new();
    let kim = bench.person("kim", Role::Member).await;
    let visitor = bench.person("visitor", Role::Viewer).await;
    assert_eq!(look(&bench).await.people, []);
    tell(&bench, &kim, vec![agent("painter"), agent("mason")]).await;
    let seen = tell(&bench, &visitor, vec![]).await;
    assert_eq!(names(&seen), [("kim", 2), ("visitor", 0)]);
    assert_eq!(
        serde_json::to_value(&seen.people[0].agents[0]).unwrap(),
        agent("painter")
    );

    // What is told takes the place of what was told before.
    bench.wait(40);
    tell(&bench, &kim, vec![agent("mason")]).await;
    assert_eq!(names(&look(&bench).await), [("kim", 1), ("visitor", 0)]);
    bench.wait(5);
    assert_eq!(names(&look(&bench).await), [("kim", 1), ("visitor", 0)]);
    bench.wait(1);
    assert_eq!(names(&look(&bench).await), [("kim", 1)]);
    tell(&bench, &kim, vec![]).await;
    assert_eq!(names(&look(&bench).await), [("kim", 0)]);
    bench.wait(46);
    assert_eq!(look(&bench).await.people, []);
}

#[tokio::test]
async fn totals_are_passed_on() {
    let bench = Bench::new();
    let kim = bench.person("kim", Role::Member).await;
    let totals = json!([{"looks": 12, "edits": 3}, {"looks": 0, "edits": 0}]);
    let wish = json!({"agents": [agent("painter"), agent("mason")], "totals": totals});
    bench.post(&kim, "/presence", wish).await.good::<Presence>();
    let seen: Value = bench.get(OWNER, "/presence").await.good();
    assert_eq!(seen["people"][0]["totals"], totals);
    // Editors up to 0.1.1 refuse an agent with a field they do not know.
    assert_eq!(seen["people"][0]["agents"][0], agent("painter"));

    let wish = json!({"agents": [agent("painter")], "totals": totals});
    bench.post(&kim, "/presence", wish).await.refused(400, "bad_request");
    // From such an editor.
    tell(&bench, &kim, vec![agent("painter")]).await;
    let seen: Value = bench.get(OWNER, "/presence").await.good();
    assert_eq!(seen["people"][0].get("totals"), None);
}

#[tokio::test]
async fn who_is_removed_is_gone_at_once() {
    let bench = Bench::new();
    let kim = bench.person("Kim", Role::Member).await;
    tell(&bench, &kim, vec![agent("painter")]).await;
    let gone = bench.call(OWNER, Method::DELETE, "/people/kim", ()).await;
    gone.good::<Value>();
    assert_eq!(look(&bench).await.people, []);
    let wish = json!({"agents": []});
    bench
        .post(&kim, "/presence", wish)
        .await
        .refused(401, "no_access");
    bench.get(&kim, "/presence").await.refused(401, "no_access");
    assert_eq!(look(&bench).await.people, []);
}

#[tokio::test]
async fn what_is_told_is_limited() {
    let bench = Bench::new();
    let kim = bench.person("kim", Role::Member).await;
    let with = |key: &str, value: Value| {
        let mut agent = agent("painter");
        agent[key] = value;
        agent
    };
    for wrong in [
        with("name", json!("x".repeat(41))),
        with("name", json!("a\nb")),
        with("doing", json!("é".repeat(201))),
        with("doing", json!("\u{1b}[2J")),
        with("at", json!([1e39, 0, 0])),
        with("eye", json!([0, -1e39, 0])),
        with("fov", json!(1e39)),
        with("above", json!(1e300)),
        with("at", json!([1, 2])),
        with("idle", json!(-1)),
        with("html", json!("<b>")),
    ] {
        let refused = bench
            .post(&kim, "/presence", json!({"agents": [wrong]}))
            .await;
        refused.refused(400, "bad_request");
    }
    let many = vec![agent("painter"); MOST_AGENTS + 1];
    let refused = bench.post(&kim, "/presence", json!({"agents": many})).await;
    refused.refused(400, "bad_request");
    assert_eq!(look(&bench).await.people, []);

    let mut longest = with("doing", json!("\u{1f3e0}".repeat(200)));
    longest["name"] = json!("é".repeat(40));
    let seen = tell(&bench, &kim, vec![longest; MOST_AGENTS]).await;
    assert_eq!(names(&seen), [("kim", MOST_AGENTS)]);
}

#[tokio::test]
async fn the_number_changes_with_the_tiles_and_with_nothing_else() {
    let bench = Bench::new();
    let kim = bench.person("kim", Role::Member).await;
    let mut before = vec![look(&bench).await.changed];
    macro_rules! differs {
        ($what:expr) => {
            let now = look(&bench).await.changed;
            assert!(!before.contains(&now), "{}", $what);
            assert_eq!(look(&bench).await.changed, now);
            before.push(now);
        };
    }
    macro_rules! same {
        ($what:expr) => {
            assert_eq!(
                Some(&look(&bench).await.changed),
                before.last(),
                "{}",
                $what
            );
        };
    }
    bench.claim(&kim, &[A, B]).await.good::<Claims>();
    differs!("a claim");
    bench.wait(HOUR / 2);
    bench.claim(&kim, &[A]).await.good::<Claims>();
    same!("a claim that lasts longer");
    bench
        .post(&kim, "/claims", json!({"tiles": [A], "note": "roofs"}))
        .await
        .good::<Claims>();
    differs!("another note");
    bench.claim(OWNER, &[A]).await.refused(409, "taken");
    same!("a refusal");
    bench.store(&kim, &[&list("x"), &list("y")]).await;
    tell(&bench, &kim, vec![agent("painter")]).await;
    bench.person("noor", Role::Member).await;
    same!("uploads, presence and people");
    bench
        .publish_more(&kim, &[(A, 0, &list("x"))], json!({"keep": true}))
        .await
        .good::<Published>();
    differs!("a version");
    bench
        .post(OWNER, "/claims/release", json!({"tiles": [A]}))
        .await
        .good::<Value>();
    differs!("a claim that an admin ended");
    bench.claim(OWNER, &[A]).await.good::<Claims>();
    differs!("a claim");
    bench
        .publish(OWNER, &[(A, 1, &list("y"))])
        .await
        .good::<Published>();
    differs!("a version");
    bench
        .post(OWNER, "/restore", json!({"tile": A, "version": 1}))
        .await
        .good::<Restored>();
    differs!("a restored version");

    bench.wait(HOUR - 1);
    same!("nothing");
    bench.wait(1);
    differs!("a claim that is over");
    bench.claim(&kim, &[B]).await.good::<Claims>();
    differs!("a claim");
    bench.wait(HOUR);
    tidy::once(&bench.app).await.unwrap();
    differs!("a claim that was tidied up");
    bench.claim(&kim, &[B]).await.good::<Claims>();
    differs!("a claim");
    bench
        .call(OWNER, Method::DELETE, "/people/kim", ())
        .await
        .good::<Value>();
    differs!("the claim of who was removed");
    before
        .iter()
        .for_each(|n| assert!(*n < 1 << 53, "JavaScript cannot count further"));
}

#[tokio::test]
async fn the_number_never_comes_back_after_a_restart() {
    let bench = Bench::new();
    let copy = std::sync::Arc::new(tempfile::tempdir().unwrap());
    server::db::backup(
        &bench.folder.path().join("map.db"),
        &copy.path().join("map.db"),
    )
    .unwrap();
    let mut before = vec![look(&bench).await.changed];
    for tile in [A, B, "base"] {
        bench.claim(OWNER, &[tile]).await.good::<Claims>();
        before.push(look(&bench).await.changed);
    }
    // At the same second.
    let same = Bench::reopen(&[], bench.folder.clone()).unwrap();
    assert!(!before.contains(&look(&same).await.changed));
    // An older copy of the database, later.
    let config = |name: &str| match name {
        "DATA_DIR" => Some(copy.path().to_str().unwrap().to_owned()),
        "OWNER_TOKEN" => Some(OWNER.to_owned()),
        _ => None,
    };
    let config = server::config::Config::read(config).unwrap();
    let app = server::app::App::open(config, Box::new(|| START + 60)).unwrap();
    let old = Bench {
        router: server::api::router(app.clone()),
        app,
        ..bench.clone()
    };
    for tile in ["base", B, A] {
        old.claim(OWNER, &[tile]).await.good::<Claims>();
        assert!(!before.contains(&look(&old).await.changed));
    }
}
