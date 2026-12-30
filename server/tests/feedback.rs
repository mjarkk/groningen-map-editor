//! Feedback: left without a claim, resolved, and heard of through the presence.

mod common;

use common::*;
use serde_json::{Value, json};
use shared::api::{AllFeedback, Feedback, Presence, Role};

async fn leave(bench: &Bench, token: &str, text: &str) -> Feedback {
    let new = json!({"at": [1.5, -20.0, 3.0], "text": text});
    bench.post(token, "/feedback", new).await.good()
}

async fn all(bench: &Bench) -> Vec<Feedback> {
    bench.get(OWNER, "/feedback").await.good::<AllFeedback>().feedback
}

async fn number(bench: &Bench) -> u64 {
    bench.get(OWNER, "/presence").await.good::<Presence>().feedback
}

async fn resolve(bench: &Bench, token: &str, id: u64, resolved: bool) -> Reply {
    let wish = json!({"resolved": resolved, "note": "done"});
    bench.post(token, &format!("/feedback/{id}/resolve"), wish).await
}

#[tokio::test]
async fn anybody_leaves_it_and_others_hear_of_it() {
    let bench = Bench::new();
    let visitor = bench.person("visitor", Role::Viewer).await;
    let before = number(&bench).await;
    assert!(before > 0, "0 is a server without feedback");
    let left = leave(&bench, &visitor, "  the roof is flat\nit is not  ").await;
    assert_eq!((left.by.as_str(), left.made, left.at), ("visitor", START, [1.5, -20.0, 3.0]));
    assert_eq!(left.text, "the roof is flat\nit is not");
    assert!(number(&bench).await > before);
    assert_eq!(all(&bench).await, [left]);
}

#[tokio::test]
async fn resolving_and_deleting_is_not_for_everybody() {
    let bench = Bench::new();
    let kim = bench.person("kim", Role::Member).await;
    let visitor = bench.person("visitor", Role::Viewer).await;
    let other = bench.person("other", Role::Viewer).await;
    let first = leave(&bench, &visitor, "one").await.id;

    resolve(&bench, &other, first, true).await.refused(403, "not_allowed");
    let done: Feedback = resolve(&bench, &kim, first, true).await.good();
    let known = done.resolved.clone().unwrap();
    assert_eq!((known.by.as_str(), known.note.as_deref()), ("kim", Some("done")));
    let before = number(&bench).await;
    let again: Feedback = resolve(&bench, OWNER, first, true).await.good();
    assert_eq!((again, number(&bench).await), (done, before));
    let open: Feedback = resolve(&bench, &visitor, first, false).await.good();
    assert_eq!(open.resolved, None);

    let delete = format!("/feedback/{first}/delete");
    bench.post(&kim, &delete, json!({})).await.refused(403, "not_allowed");
    bench.post(&visitor, &delete, json!({})).await.good::<Value>();
    assert_eq!(all(&bench).await, []);
    bench.post(&visitor, &delete, json!({})).await.refused(404, "not_found");
    assert!(leave(&bench, &kim, "two").await.id > first, "numbers are not used again");
}

#[tokio::test]
async fn what_is_left_is_checked() {
    let bench = Bench::new();
    for new in [
        json!({"at": [0.0, 0.0, 0.0], "text": "  "}),
        json!({"at": [0.0, 0.0, 0.0], "text": "a\u{1b}[2J"}),
        json!({"at": [0.0, 0.0, 0.0], "text": "x".repeat(1001)}),
        json!({"at": [1e300, 0.0, 0.0], "text": "far"}),
        json!({"at": [0.0, 0.0, 0.0], "text": "x", "by": "somebody"}),
    ] {
        bench.post(OWNER, "/feedback", new).await.refused(400, "bad_request");
    }
    resolve(&bench, OWNER, u64::MAX, true).await.refused(404, "not_found");
}

#[tokio::test]
async fn a_database_from_before_gets_it() {
    let bench = Bench::new();
    let folder = bench.folder.clone();
    drop(bench);
    let db = rusqlite::Connection::open(folder.path().join(server::config::DATABASE)).unwrap();
    db.execute_batch("DROP TABLE feedback; DROP TABLE feedback_changed;").unwrap();
    drop(db);
    let bench = Bench::reopen(&[], folder).unwrap();
    assert_eq!(all(&bench).await, []);
    leave(&bench, OWNER, "there").await;
}
