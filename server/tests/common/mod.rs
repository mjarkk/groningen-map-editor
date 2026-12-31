//! A server with a temporary folder and a clock that can be set.
#![allow(dead_code)]

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use axum::Router;
use axum::body::{Body, to_bytes};
use axum::http::{HeaderMap, Method, Request, StatusCode};
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use server::app::App;
use server::config::Config;
use server::sign::sha256;
use shared::api::{Blob, NewToken, Role, Sha, TileState, Tiles, Upload, Uploads};
use tower::ServiceExt;

pub const OWNER: &str = "the-token-of-the-owner-in-the-tests";
pub const START: u64 = 1_800_000_000;
pub const HOUR: u64 = 3600;
pub const DAY: u64 = 24 * HOUR;
pub const A: &str = "16984-10641";
pub const B: &str = "16985-10641";

#[derive(Clone)]
pub struct Bench {
    pub app: App,
    pub router: Router,
    pub time: Arc<AtomicU64>,
    pub folder: Arc<tempfile::TempDir>,
}

pub struct Reply {
    pub status: StatusCode,
    pub headers: HeaderMap,
    pub body: Vec<u8>,
}

impl Reply {
    pub fn json(&self) -> Value {
        serde_json::from_slice(&self.body)
            .unwrap_or_else(|_| panic!("not JSON: {:?}", String::from_utf8_lossy(&self.body)))
    }

    #[track_caller]
    pub fn good<T: DeserializeOwned>(&self) -> T {
        assert_eq!(self.status, 200, "{}", String::from_utf8_lossy(&self.body));
        serde_json::from_slice(&self.body).unwrap()
    }

    #[track_caller]
    pub fn good_text(&self) -> &str {
        assert_eq!(self.status, 200);
        std::str::from_utf8(&self.body).unwrap()
    }

    #[track_caller]
    pub fn refused(&self, status: u16, code: &str) -> Value {
        let answer = self.json();
        assert_eq!(
            (self.status.as_u16(), &answer["code"]),
            (status, &json!(code)),
            "{answer}"
        );
        assert!(answer["error"].as_str().unwrap().len() > 10);
        answer
    }
}

pub fn blob(content: &[u8]) -> Blob {
    Blob {
        sha256: Sha::of_digest(&sha256(content)),
        size: content.len() as u64,
    }
}

/// The list of an empty tile, another one for every name.
pub fn list(name: &str) -> Vec<u8> {
    let list = json!({
        "format": shared::tile::FORMAT, "tile": A, "packs": {}, "objects": [], "shapes": {}, "materials": {}, "files": {}, "loose": {"name.json": name}
    });
    zstd::encode_all(list.to_string().as_bytes(), 1).unwrap()
}

impl Bench {
    pub fn new() -> Self {
        Self::with(&[])
    }

    pub fn with(settings: &[(&str, &str)]) -> Self {
        Self::try_with(settings).unwrap()
    }

    pub fn try_with(settings: &[(&str, &str)]) -> Result<Self, String> {
        Self::reopen(settings, Arc::new(tempfile::tempdir().unwrap()))
    }

    pub fn reopen(
        settings: &[(&str, &str)],
        folder: Arc<tempfile::TempDir>,
    ) -> Result<Self, String> {
        let config = Config::read(|name| match name {
            "DATA_DIR" => Some(folder.path().to_str().unwrap().to_owned()),
            "OWNER_TOKEN" if settings.iter().all(|(n, _)| *n != name) => Some(OWNER.into()),
            _ => {
                let found = settings.iter().find(|(n, _)| *n == name);
                found.map(|(_, value)| value.to_string())
            }
        })?;
        let time = Arc::new(AtomicU64::new(START));
        let clock = time.clone();
        let app = App::open(config, Box::new(move || clock.load(Ordering::SeqCst)))?;
        Ok(Self {
            router: server::api::router(app.clone()),
            app,
            time,
            folder,
        })
    }

    pub fn wait(&self, seconds: u64) {
        self.time.fetch_add(seconds, Ordering::SeqCst);
    }

    pub async fn send(&self, request: Request<Body>) -> Reply {
        let answer = self.router.clone().oneshot(request).await.unwrap();
        let (parts, body) = answer.into_parts();
        Reply {
            status: parts.status,
            headers: parts.headers,
            body: to_bytes(body, usize::MAX).await.unwrap().to_vec(),
        }
    }

    pub async fn call(
        &self,
        token: &str,
        method: Method,
        path: &str,
        body: impl Serialize,
    ) -> Reply {
        let request = Request::builder()
            .method(method)
            .uri(format!("/api/v1{path}"))
            .header("authorization", format!("Bearer {token}"))
            .body(Body::from(serde_json::to_vec(&body).unwrap()))
            .unwrap();
        self.send(request).await
    }

    pub async fn get(&self, token: &str, path: &str) -> Reply {
        self.call(token, Method::GET, path, ()).await
    }

    pub async fn post(&self, token: &str, path: &str, body: impl Serialize) -> Reply {
        self.call(token, Method::POST, path, body).await
    }

    pub async fn person(&self, name: &str, role: Role) -> String {
        let new = json!({"name": name, "role": role});
        let made: NewToken = self.post(OWNER, "/people", new).await.good();
        made.token
    }

    pub async fn claim(&self, token: &str, tiles: &[&str]) -> Reply {
        self.post(token, "/claims", json!({"tiles": tiles})).await
    }

    /// Sends to an address of this server, as a program does.
    pub async fn put(&self, upload: &Upload, content: &[u8]) -> Reply {
        let path = upload.url.split_once("/blobs/").unwrap().1;
        let mut request = Request::put(format!("/blobs/{path}"));
        for (name, value) in &upload.headers {
            request = request.header(name, value);
        }
        self.send(request.body(Body::from(content.to_vec())).unwrap())
            .await
    }

    pub async fn fetch(&self, url: &str) -> Reply {
        let path = url.split_once("/blobs/").unwrap().1;
        let request = Request::get(format!("/blobs/{path}"));
        self.send(request.body(Body::empty()).unwrap()).await
    }

    pub async fn announce(&self, token: &str, contents: &[&[u8]]) -> Uploads {
        let blobs: Vec<Blob> = contents.iter().map(|c| blob(c)).collect();
        self.post(token, "/uploads", json!({"blobs": blobs}))
            .await
            .good()
    }

    /// Announces and uploads.
    pub async fn store(&self, token: &str, contents: &[&[u8]]) {
        for upload in self.announce(token, contents).await.blobs {
            let content = contents
                .iter()
                .find(|c| blob(c).sha256 == upload.sha256)
                .unwrap();
            assert_eq!(self.put(&upload, content).await.status, 200);
        }
    }

    pub async fn publish(&self, token: &str, tiles: &[(&str, u32, &[u8])]) -> Reply {
        self.publish_more(token, tiles, json!({})).await
    }

    pub async fn publish_more(
        &self,
        token: &str,
        tiles: &[(&str, u32, &[u8])],
        more: Value,
    ) -> Reply {
        let tiles: Vec<Value> = tiles
            .iter()
            .map(|(tile, base, manifest)| {
                json!({"tile": tile, "base": base, "manifest": blob(manifest).sha256, "blobs": []})
            })
            .collect();
        let mut wish = json!({"tiles": tiles, "note": "a note"});
        wish.as_object_mut()
            .unwrap()
            .extend(more.as_object().unwrap().clone());
        self.post(token, "/publish", wish).await
    }

    pub async fn tiles(&self) -> Tiles {
        self.get(OWNER, "/tiles").await.good()
    }

    pub async fn tile(&self, id: &str) -> Option<TileState> {
        let tiles = self.tiles().await.tiles;
        tiles.into_iter().find(|t| t.id.to_string() == id)
    }
}
