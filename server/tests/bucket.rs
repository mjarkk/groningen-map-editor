//! R2, against a small server that checks signatures as S3 does.

mod common;

use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::Router;
use axum::body::Bytes;
use axum::extract::State;
use axum::http::{HeaderMap, Method, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use common::*;
use serde_json::json;
use server::sign::{Headers, Keys, Request, hex, sha256};
use server::storage::checksum;
use server::tidy;
use shared::api::{Claims, Downloads, Published, Role, Upload};

#[derive(Default)]
struct Content {
    files: HashMap<String, Vec<u8>>,
    /// Does not tell checksums.
    silent: bool,
    /// Tells this one for every file.
    lie: Option<String>,
    /// Answers 503 so many times.
    busy: u32,
    /// Refuses everything.
    broken: bool,
    slow_delete: Duration,
    log: Vec<String>,
}

#[derive(Clone)]
struct Fake {
    content: Arc<Mutex<Content>>,
    url: String,
}

impl Fake {
    async fn start() -> Self {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let fake = Self {
            content: Arc::default(),
            url: format!("http://{}", listener.local_addr().unwrap()),
        };
        let router = Router::new().fallback(answer).with_state(fake.clone());
        tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        fake
    }

    fn set(&self, change: impl FnOnce(&mut Content)) {
        change(&mut self.content.lock().unwrap());
    }

    fn count(&self, method: &str) -> usize {
        let content = self.content.lock().unwrap();
        content.log.iter().filter(|m| *m == method).count()
    }

    fn holds(&self, bucket: &str, content: &[u8]) -> bool {
        let path = format!("/{bucket}/blobs/{}", blob(content).sha256);
        self.content
            .lock()
            .unwrap()
            .files
            .get(&path)
            .is_some_and(|c| c == content)
    }

    fn signed(&self, method: &Method, uri: &Uri, headers: &HeaderMap) -> bool {
        let keys = Keys {
            id: "the-id".into(),
            secret: "the-secret".into(),
            region: "auto".into(),
        };
        let text = |name: &str| {
            headers
                .get(name)
                .and_then(|v| v.to_str().ok())
                .map(str::to_owned)
        };
        let named = |names: &str, separator: &str| -> Option<Headers> {
            let names = names.split(separator);
            names.map(|n| Some((n.to_owned(), text(n)?))).collect()
        };
        let request = |headers| Request {
            method: method.as_str(),
            path: uri.path(),
            headers,
        };
        if let Some(query) = uri.query() {
            let parts: BTreeMap<_, _> =
                query.split('&').filter_map(|p| p.split_once('=')).collect();
            let Some(headers) = named(parts["X-Amz-SignedHeaders"], "%3B") else {
                return false;
            };
            let seconds = parts["X-Amz-Expires"].parse().unwrap();
            return headers.contains_key("host")
                && keys.presign(parts["X-Amz-Date"], &request(&headers), seconds) == query;
        }
        let Some(authorization) = text("authorization") else {
            return false;
        };
        let names = authorization.split("SignedHeaders=").nth(1).unwrap();
        let headers = named(names.split(',').next().unwrap(), ";").unwrap();
        let payload = &headers["x-amz-content-sha256"];
        keys.authorization(&headers["x-amz-date"], &request(&headers), payload) == authorization
    }
}

async fn answer(
    State(fake): State<Fake>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let good = fake.signed(&method, &uri, &headers);
    fake.set(|c| c.log.push(method.to_string()));
    let pause = fake.content.lock().unwrap().slow_delete;
    if method == Method::DELETE {
        tokio::time::sleep(pause).await;
    }
    let mut content = fake.content.lock().unwrap();
    if !good {
        return StatusCode::FORBIDDEN.into_response();
    }
    if content.busy > 0 || content.broken {
        content.busy = content.busy.saturating_sub(1);
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    }
    let path = uri.path().to_owned();
    match method {
        Method::PUT => {
            let told = |name: &str| headers.get(name).and_then(|v| v.to_str().ok());
            let sha = blob(&body).sha256;
            let wrong = |told: Option<&str>, is: String| told.is_some_and(|t| t != is);
            if wrong(told("x-amz-checksum-sha256"), checksum(&sha))
                || wrong(told("x-amz-content-sha256"), hex(&sha256(&body)))
            {
                return StatusCode::BAD_REQUEST.into_response();
            }
            content.files.insert(path, body.to_vec());
            StatusCode::OK.into_response()
        }
        Method::DELETE => {
            content.files.remove(&path);
            StatusCode::NO_CONTENT.into_response()
        }
        _ => {
            let Some(file) = content.files.get(&path) else {
                return StatusCode::NOT_FOUND.into_response();
            };
            let mut answer = file.clone().into_response();
            let asked = headers
                .get("x-amz-checksum-mode")
                .is_some_and(|m| m == "ENABLED");
            if asked && !content.silent {
                let sum = content
                    .lie
                    .clone()
                    .unwrap_or_else(|| checksum(&blob(file).sha256));
                answer
                    .headers_mut()
                    .insert("x-amz-checksum-sha256", sum.parse().unwrap());
            }
            answer
        }
    }
}

const R2: [(&str, &str); 4] = [
    ("R2_ACCOUNT_ID", "account"),
    ("R2_BUCKET", "map"),
    ("R2_ACCESS_KEY_ID", "the-id"),
    ("R2_SECRET_ACCESS_KEY", "the-secret"),
];

async fn with_r2() -> (Bench, Fake, String) {
    let fake = Fake::start().await;
    let bench = Bench::with(&[&R2[..], &[("R2_ENDPOINT", &fake.url)]].concat());
    let kim = bench.person("kim", Role::Member).await;
    bench.claim(&kim, &[A]).await.good::<Claims>();
    (bench, fake, kim)
}

async fn put(upload: &Upload, content: &[u8]) -> u16 {
    let mut request = reqwest::Client::new()
        .put(&upload.url)
        .body(content.to_vec());
    for (name, value) in &upload.headers {
        request = request.header(name, value);
    }
    request.send().await.unwrap().status().as_u16()
}

#[tokio::test]
async fn people_talk_to_r2_themselves() {
    let (bench, fake, kim) = with_r2().await;
    let uploads = bench.announce(&kim, &[&list("manifest"), b"pack"]).await;
    assert_eq!(uploads.blobs.len(), 2);
    for upload in &uploads.blobs {
        let right: &[u8] = if upload.sha256 == blob(b"pack").sha256 {
            b"pack"
        } else {
            &list("manifest")
        };
        let wrong: Vec<u8> = right.iter().rev().copied().collect();
        assert_eq!(put(upload, &wrong).await, 400);
        let mut other = upload.clone();
        other.headers.insert(
            "x-amz-checksum-sha256".into(),
            checksum(&blob(&wrong).sha256),
        );
        assert_eq!(put(&other, &wrong).await, 403, "the checksum is signed");
        let mut longer = upload.clone();
        longer.headers.insert("content-length".into(), "9".into());
        assert_eq!(put(&longer, b"123456789").await, 403, "the size is signed");
        assert_eq!(put(upload, right).await, 200);
    }
    let sha = [blob(&list("manifest")).sha256, blob(b"pack").sha256];
    let wish = json!({"note": "", "tiles": [{"tile": A, "base": 0, "manifest": sha[0], "blobs": [sha[1]]}]});
    bench.post(&kim, "/publish", wish).await.good::<Published>();
    // Once before the upload and once after it; the list of the tile is read for its format.
    assert_eq!((fake.count("HEAD"), fake.count("GET")), (4, 1));

    let downloads: Downloads = bench
        .post(&kim, "/downloads", json!({"blobs": sha}))
        .await
        .good();
    for download in &downloads.blobs {
        assert!(download.url.starts_with(&fake.url));
        let bytes = reqwest::get(&download.url)
            .await
            .unwrap()
            .bytes()
            .await
            .unwrap();
        assert_eq!(blob(&bytes).sha256, download.sha256);
    }

    // What was looked at once is not looked at again.
    bench.claim(&kim, &[A]).await.good::<Claims>();
    bench
        .publish(&kim, &[(A, 1, &list("manifest"))])
        .await
        .good::<Published>();
    assert_eq!(fake.count("HEAD"), 4);
}

#[tokio::test]
async fn what_was_put_in_the_bucket_beforehand_is_not_sent_again() {
    let (bench, fake, kim) = with_r2().await;
    let path = |content: &[u8]| format!("/map/blobs/{}", blob(content).sha256);
    fake.set(|c| {
        c.files.insert(path(&list("there")), list("there"));
        c.files.insert(path(b"other"), b"wrong".to_vec());
    });
    let uploads = bench.announce(&kim, &[&list("there"), b"other", b"new"]).await;
    assert_eq!(uploads.present, [blob(&list("there")).sha256]);
    assert_eq!(uploads.blobs.len(), 2);
    bench
        .publish(&kim, &[(A, 0, &list("there"))])
        .await
        .good::<Published>();
}

#[tokio::test]
async fn the_server_reads_what_r2_tells_no_checksum_of() {
    let (bench, fake, kim) = with_r2().await;
    fake.set(|c| c.silent = true);
    let upload = bench.announce(&kim, &[&list("content")]).await.blobs.remove(0);
    bench
        .publish(&kim, &[(A, 0, &list("content"))])
        .await
        .refused(409, "missing_blobs");
    let path = format!("/map/blobs/{}", upload.sha256);
    let turned: Vec<u8> = list("content").into_iter().rev().collect();
    for wrong in [&turned[..], b"short", &[&turned[..], b"!"].concat()] {
        fake.set(|c| drop(c.files.insert(path.clone(), wrong.to_vec())));
        bench
            .publish(&kim, &[(A, 0, &list("content"))])
            .await
            .refused(409, "missing_blobs");
    }
    // Only the one with the right size was read.
    assert_eq!(fake.count("GET"), 1);
    assert_eq!(put(&upload, &list("content")).await, 200);
    bench
        .publish(&kim, &[(A, 0, &list("content"))])
        .await
        .good::<Published>();
    // Once for its checksum and once for its format.
    assert_eq!(fake.count("GET"), 3);
}

#[tokio::test]
async fn ground_leaves_base_by_the_lists_in_r2() {
    let (bench, fake, kim) = with_r2().await;
    let list = |shapes, objects| {
        let list = json!({"format": shared::tile::FORMAT, "packs": {}, "shapes": shapes, "objects": objects});
        zstd::encode_all(list.to_string().as_bytes(), 1).unwrap()
    };
    let name = format!("ground.{A}.dae");
    let full = list(json!({&name: {}}), json!([{"shape": &name}]));
    let empty = list(json!({}), json!([]));
    let send = async |token: &str, contents: &[&[u8]]| {
        for upload in bench.announce(token, contents).await.blobs {
            let content = contents.iter().find(|c| blob(c).sha256 == upload.sha256);
            assert_eq!(put(&upload, content.unwrap()).await, 200);
        }
    };
    bench.claim(OWNER, &["base"]).await.good::<Claims>();
    send(OWNER, &[&full]).await;
    bench
        .publish(OWNER, &[("base", 0, &full)])
        .await
        .good::<Published>();
    bench.claim(&kim, &[A]).await.good::<Claims>();
    send(&kim, &[&empty]).await;
    let new = |own| [(A, 0, own), ("base", 1, &empty[..])];
    bench
        .publish(&kim, &new(&empty))
        .await
        .refused(403, "not_allowed");
    fake.set(|c| c.broken = true);
    bench
        .publish(&kim, &new(&full))
        .await
        .refused(500, "failed");
    fake.set(|c| c.broken = false);
    bench.publish(&kim, &new(&full)).await.good::<Published>();
}

#[tokio::test]
async fn a_checksum_that_r2_tells_is_compared() {
    let (bench, fake, kim) = with_r2().await;
    let upload = bench.announce(&kim, &[&list("content")]).await.blobs.remove(0);
    assert_eq!(put(&upload, &list("content")).await, 200);
    fake.set(|c| c.lie = Some(checksum(&blob(b"other").sha256)));
    bench
        .publish(&kim, &[(A, 0, &list("content"))])
        .await
        .refused(409, "missing_blobs");
    assert_eq!(fake.count("GET"), 0);
    // The checksum of an upload in parts says nothing about the whole.
    fake.set(|c| c.lie = Some("abc=-3".into()));
    bench
        .publish(&kim, &[(A, 0, &list("content"))])
        .await
        .good::<Published>();
    assert_eq!(fake.count("GET"), 2);
}

#[tokio::test]
async fn trouble_with_r2_changes_nothing() {
    let (bench, fake, kim) = with_r2().await;
    let upload = bench.announce(&kim, &[&list("content")]).await.blobs.remove(0);
    assert_eq!(put(&upload, &list("content")).await, 200);
    fake.set(|c| c.broken = true);
    let refused = bench
        .publish(&kim, &[(A, 0, &list("content"))])
        .await
        .refused(500, "failed");
    assert!(!refused.to_string().contains("127.0.0.1"), "{refused}");
    assert!(bench.tile(A).await.unwrap().claim.is_some());
    // Twice busy is tried again by itself.
    fake.set(|c| (c.broken, c.busy) = (false, 2));
    bench
        .publish(&kim, &[(A, 0, &list("content"))])
        .await
        .good::<Published>();
}

#[tokio::test]
async fn an_upload_waits_for_the_deletion_of_the_same_file() {
    let (bench, fake, kim) = with_r2().await;
    let upload = bench.announce(&kim, &[&list("content")]).await.blobs.remove(0);
    assert_eq!(put(&upload, &list("content")).await, 200);
    bench.wait(7 * DAY + 1);
    bench.claim(&kim, &[A]).await.good::<Claims>();
    fake.set(|c| c.slow_delete = Duration::from_millis(600));
    let app = bench.app.clone();
    let tidying = tokio::spawn(async move { tidy::once(&app).await });
    while fake.count("DELETE") == 0 {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    bench
        .publish(&kim, &[(A, 0, &list("content"))])
        .await
        .refused(409, "missing_blobs");
    let again = bench.announce(&kim, &[&list("content")]).await;
    assert!(
        !fake.holds("map", &list("content")),
        "deleted before the new address was given"
    );
    assert_eq!((again.present.len(), again.blobs.len()), (0, 1));
    assert_eq!(put(&again.blobs[0], &list("content")).await, 200);
    tidying.await.unwrap().unwrap();
    bench
        .publish(&kim, &[(A, 0, &list("content"))])
        .await
        .good::<Published>();
    assert!(fake.holds("map", &list("content")));
}

#[tokio::test]
async fn a_failed_deletion_is_tried_again() {
    let (bench, fake, kim) = with_r2().await;
    let upload = bench.announce(&kim, &[&list("content")]).await.blobs.remove(0);
    assert_eq!(put(&upload, &list("content")).await, 200);
    bench.wait(7 * DAY + 1);
    fake.set(|c| c.broken = true);
    assert!(tidy::once(&bench.app).await.is_err());
    fake.set(|c| c.broken = false);
    assert!(fake.holds("map", &list("content")));
    tidy::once(&bench.app).await.unwrap();
    assert!(!fake.holds("map", &list("content")));
}
