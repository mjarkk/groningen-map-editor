//! Designs of signs: saved in versions, retired, and heard of through the presence.

mod common;

use axum::http::Method;
use common::*;
use rusqlite::params;
use serde_json::{Value, json};
use server::{db, signs};
use shared::api::{AllSigns, Presence, Role, SignState, SignVersions};
use shared::signs::{Design, LARGEST_DESIGN, MOST_DESIGNS, starters};

fn design(title: &str) -> Value {
    json!({
        "title": title, "size": [600, 150], "sheet": {"shape": "rect", "radius": 10}, "color": "#1a3c8c",
        "inputs": [{"name": "street", "takes": {"kind": "text", "default": "Herestraat"}}],
        "layers": [{"area": [30, 20, 540, 110], "color": "#ffffff", "draw": {"kind": "text", "text": "{street}", "height": 70}}]
    })
}

async fn put(bench: &Bench, token: &str, name: &str, base: u32, design: Value) -> Reply {
    let wish = json!({"base": base, "design": design});
    bench.call(token, Method::PUT, &format!("/signs/{name}"), wish).await
}

async fn retire(bench: &Bench, token: &str, name: &str, retired: bool) -> Reply {
    bench.post(token, &format!("/signs/{name}/retire"), json!({"retired": retired})).await
}

async fn all(bench: &Bench) -> Vec<SignState> {
    bench.get(OWNER, "/signs").await.good::<AllSigns>().signs
}

async fn one(bench: &Bench, name: &str) -> Option<SignState> {
    all(bench).await.into_iter().find(|s| s.name == name)
}

async fn number(bench: &Bench) -> u64 {
    bench.get(OWNER, "/presence").await.good::<Presence>().signs
}

#[tokio::test]
async fn a_member_saves_versions_and_others_hear_of_it() {
    let bench = Bench::new();
    let kim = bench.person("kim", Role::Member).await;
    let look = bench.person("look", Role::Viewer).await;
    let first = number(&bench).await;
    assert!(first > 0, "0 is a server without signs");

    let made: SignState = put(&bench, &kim, "my-street", 0, design("One")).await.good();
    assert_eq!((made.name.as_str(), made.version, made.by.as_str(), made.at, made.retired), ("my-street", 1, "kim", START, false));
    let second = number(&bench).await;
    assert!(second > first);
    // As the server wrote it: what was left out is there, and whole numbers are the same numbers.
    assert_eq!(made.design["depth"], json!(3.0));
    assert_eq!(made.design, serde_json::to_value(Design::read(&design("One")).unwrap()).unwrap());

    bench.wait(5);
    let better: SignState = put(&bench, OWNER, "my-street", 1, design("Two")).await.good();
    assert_eq!((better.version, better.by.as_str(), better.at), (2, "owner", START + 5));
    assert!(number(&bench).await > second);
    assert_eq!(one(&bench, "my-street").await, Some(better.clone()));

    let seen: AllSigns = bench.get(&look, "/signs").await.good();
    assert!(seen.signs.contains(&better) && seen.signs.is_sorted_by_key(|s| s.name.clone()));
    let old: SignVersions = bench.get(&look, "/signs/my-street/versions").await.good();
    let old: Vec<_> = old.versions.iter().map(|v| (v.version, v.design["title"].as_str().unwrap(), v.by.as_str())).collect();
    assert_eq!(old, [(2, "Two", "owner"), (1, "One", "kim")]);
    bench.get(&look, "/signs/other/versions").await.refused(404, "not_found");
}

#[tokio::test]
async fn who_only_looks_changes_nothing() {
    let bench = Bench::new();
    let look = bench.person("look", Role::Viewer).await;
    put(&bench, &look, "my-street", 0, design("One")).await.refused(403, "not_allowed");
    put(&bench, OWNER, "my-street", 0, design("One")).await.good::<SignState>();
    retire(&bench, &look, "my-street", true).await.refused(403, "not_allowed");
    for path in ["/signs", "/signs/my-street/versions"] {
        bench.get("nobody", path).await.refused(401, "no_access");
    }
    put(&bench, "nobody", "my-street", 1, design("Two")).await.refused(401, "no_access");
    assert_eq!(one(&bench, "my-street").await.unwrap().version, 1);
}

#[tokio::test]
async fn nobody_overwrites_what_they_have_not_seen() {
    let bench = Bench::new();
    put(&bench, OWNER, "my-street", 1, design("One")).await.refused(409, "outdated");
    put(&bench, OWNER, "my-street", 0, design("One")).await.good::<SignState>();
    put(&bench, OWNER, "my-street", 0, design("Two")).await.refused(409, "outdated");
    put(&bench, OWNER, "my-street", 1, design("Two")).await.good::<SignState>();
    for base in [0, 1, 3] {
        put(&bench, OWNER, "my-street", base, design("Three")).await.refused(409, "outdated");
    }

    // What is current already stays, also for who did not hear that it was saved.
    let before = number(&bench).await;
    for base in [1, 2] {
        let again: SignState = put(&bench, OWNER, "my-street", base, design("Two")).await.good();
        assert_eq!(again.version, 2);
    }
    assert_eq!(number(&bench).await, before);
    // Going back is a new version.
    let back: SignState = put(&bench, OWNER, "my-street", 2, design("One")).await.good();
    assert_eq!(back.version, 3);
}

#[tokio::test]
async fn what_cannot_be_used_is_refused() {
    let bench = Bench::new();
    for name in ["My-street", "my_street", "my%20street", "..%2Fstreet", &"a".repeat(49)] {
        put(&bench, OWNER, name, 0, design("One")).await.refused(400, "bad_request");
    }
    let mut wrong = design("One");
    wrong["script"] = json!("x");
    let refused = put(&bench, OWNER, "my-street", 0, wrong).await.refused(400, "bad_request");
    assert!(refused["error"].as_str().unwrap().contains("script"), "{refused}");
    put(&bench, OWNER, "my-street", 0, design(" ")).await.refused(400, "bad_request");
    bench.call(OWNER, Method::PUT, "/signs/my-street", json!({"base": 0, "design": design("One"), "by": "sam"})).await.refused(400, "bad_request");

    let about = |n: usize| {
        let mut large = design("One");
        large["layers"] = (0..n).map(|_| json!({"area": [0, 0, 1, 1], "color": "#ffffff", "draw": {
            "kind": "path", "view": [1, 1], "d": format!("M0 0L1 0L1 1{}Z", " ".repeat(15 << 10))
        }})).collect();
        large
    };
    put(&bench, OWNER, "large", 0, about(4)).await.good::<SignState>();
    let refused = put(&bench, OWNER, "larger", 0, about(5)).await.refused(400, "bad_request");
    assert!(refused["error"].as_str().unwrap().contains(&format!("{} KB", LARGEST_DESIGN >> 10)), "{refused}");
    put(&bench, OWNER, "largest", 0, about(9)).await.refused(413, "too_large");
    assert!(all(&bench).await.iter().all(|s| !["my-street", "larger", "largest"].contains(&&*s.name)));
}

#[tokio::test]
async fn there_is_an_end_to_the_list() {
    let bench = Bench::new();
    let fill = bench.app.change(|tx, now| {
        let has: usize = tx.query_row("SELECT COUNT(*) FROM signs", [], |r| r.get(0))?;
        for i in has..MOST_DESIGNS {
            let name = format!("filler-{i}");
            tx.execute("INSERT INTO signs (name, version, retired) VALUES (?, 1, 1)", [&name])?;
            tx.execute("INSERT INTO sign_versions (name, version, design, by, at) VALUES (?, 1, '{}', 'kim', ?)", params![name, now])?;
        }
        Ok(())
    });
    fill.await.unwrap();
    put(&bench, OWNER, "one-more", 0, design("One")).await.refused(400, "bad_request");
    let last = format!("filler-{}", MOST_DESIGNS - 1);
    put(&bench, OWNER, &last, 1, design("One")).await.good::<SignState>();
}

#[tokio::test]
async fn a_retired_design_stays_where_it_is() {
    let bench = Bench::new();
    let kim = bench.person("kim", Role::Member).await;
    put(&bench, OWNER, "my-street", 0, design("One")).await.good::<SignState>();
    let before = number(&bench).await;
    let gone: SignState = retire(&bench, &kim, "my-street", true).await.good();
    // It is no version: that is still the one of who made it.
    assert_eq!((gone.retired, gone.version, gone.by.as_str()), (true, 1, "owner"));
    let after = number(&bench).await;
    assert!(after > before);
    assert_eq!(one(&bench, "my-street").await, Some(gone.clone()));
    let again: SignState = retire(&bench, &kim, "my-street", true).await.good();
    assert_eq!((again, number(&bench).await), (gone, after));

    let better: SignState = put(&bench, &kim, "my-street", 1, design("Two")).await.good();
    assert!(better.retired, "a new version does not bring it back");
    let back: SignState = retire(&bench, &kim, "my-street", false).await.good();
    assert_eq!((back.retired, back.version), (false, 2));
    retire(&bench, &kim, "other", true).await.refused(404, "not_found");
}

#[tokio::test]
async fn it_begins_with_all_starters() {
    let bench = Bench::new();
    let has = all(&bench).await;
    let names: Vec<_> = has.iter().map(|s| s.name.as_str()).collect();
    let mut expected: Vec<_> = starters::all().into_iter().map(|(name, _)| name).collect();
    expected.sort_unstable();
    assert_eq!(names, expected);
    assert!(has.iter().all(|s| s.version == 1 && s.by == "server" && !s.retired));
    assert!(has.iter().all(|s| Design::read(&s.design).is_ok()));
}

#[tokio::test]
async fn a_later_starter_arrives_and_what_people_did_stays() {
    let bench = Bench::new();
    let begin = |names: &'static [&'static str], title: &'static str| {
        bench.app.change(move |tx, now| {
            let one = |name: &&'static str| (*name, Design::read(&design(title)).unwrap());
            Ok(signs::begin(tx, now, names.iter().map(one))?)
        })
    };
    begin(&["test-a", "test-b", "test-c"], "One").await.unwrap();
    put(&bench, OWNER, "test-a", 1, design("Mine")).await.good::<SignState>();
    retire(&bench, OWNER, "test-b", true).await.good::<SignState>();
    put(&bench, OWNER, "test-d", 0, design("Mine too")).await.good::<SignState>();

    begin(&["test-a", "test-b", "test-c", "test-d", "test-e", "Not a name"], "Later").await.unwrap();
    let is = async |name| {
        let s = one(&bench, name).await.unwrap();
        (s.version, s.design["title"].as_str().unwrap().to_owned(), s.by, s.retired)
    };
    assert_eq!(is("test-a").await, (2, "Mine".into(), "owner".into(), false));
    assert_eq!(is("test-b").await, (1, "One".into(), "server".into(), true));
    assert_eq!(is("test-c").await, (1, "One".into(), "server".into(), false));
    assert_eq!(is("test-d").await, (1, "Mine too".into(), "owner".into(), false));
    assert_eq!(is("test-e").await, (1, "Later".into(), "server".into(), false));
    assert_eq!(one(&bench, "Not a name").await, None);
}

#[tokio::test]
async fn all_of_it_is_there_after_a_new_start_under_another_number() {
    let bench = Bench::new();
    put(&bench, OWNER, "my-street", 0, design("One")).await.good::<SignState>();
    put(&bench, OWNER, "my-street", 1, design("Two")).await.good::<SignState>();
    retire(&bench, OWNER, "my-street", true).await.good::<SignState>();
    let (before, had, folder) = (number(&bench).await, all(&bench).await, bench.folder.clone());
    drop(bench);
    let bench = Bench::reopen(&[], folder).unwrap();
    assert_eq!(all(&bench).await, had);
    assert!(number(&bench).await > before);
}

#[tokio::test]
async fn a_database_from_before_gets_them() {
    let bench = Bench::new();
    let had = all(&bench).await;
    let folder = bench.folder.clone();
    drop(bench);
    let path = folder.path().join(server::config::DATABASE);
    let old = rusqlite::Connection::open(&path).unwrap();
    old.execute_batch("DROP TABLE sign_versions; DROP TABLE signs; DROP TABLE signs_changed;").unwrap();
    drop(old);
    let bench = Bench::reopen(&[], folder.clone()).unwrap();
    assert_eq!(all(&bench).await, had);
    assert!(number(&bench).await > 0);
    put(&bench, OWNER, "my-street", 0, design("One")).await.good::<SignState>();
    drop(bench);
    // A server of before opens only this number.
    let format = db::open(&path).unwrap().query_row("PRAGMA user_version", [], |r| r.get::<_, u32>(0));
    assert_eq!(format.unwrap(), 1);
}
