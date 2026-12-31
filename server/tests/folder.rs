//! Addresses that this server signs itself.

mod common;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use common::*;
use serde_json::json;
use shared::api::{Claims, Downloads, Role};

async fn stored(bench: &Bench, content: &[u8]) -> (String, String) {
    let kim = bench.person("kim", Role::Member).await;
    bench.claim(&kim, &[A]).await.good::<Claims>();
    bench.store(&kim, &[content]).await;
    // Announcing again tells the server that it is there.
    assert_eq!(bench.announce(&kim, &[content]).await.present.len(), 1);
    let wish = json!({"blobs": [blob(content).sha256]});
    let downloads: Downloads = bench.post(&kim, "/downloads", wish).await.good();
    (kim, downloads.blobs[0].url.clone())
}

#[tokio::test]
async fn an_address_works_for_an_hour_and_for_one_file() {
    let bench = Bench::with(&[("PUBLIC_URL", "https://map.example.org/")]);
    let (_, url) = stored(&bench, b"content").await;
    assert!(url.starts_with("https://map.example.org/blobs/"), "{url}");
    assert_eq!(bench.fetch(&url).await.body, b"content");

    let sha = blob(b"content").sha256.to_string();
    let altered = [
        url.replace(&sha, blob(b"other").sha256.as_str()),
        url.replace("expires=18", "expires=19"),
        url.replace("signature=", "signature=0")
            .trim_end_matches(char::is_alphanumeric)
            .into(),
        url.split_once('?').unwrap().0.into(),
        {
            let last = if url.ends_with('0') { "1" } else { "0" };
            format!("{}{last}", &url[..url.len() - 1])
        },
    ];
    for wrong in altered {
        assert_ne!(wrong, url);
        bench.fetch(&wrong).await.refused(403, "not_allowed");
    }
    bench
        .fetch("/blobs/../map.db")
        .await
        .refused(404, "not_found");

    bench.wait(3599);
    assert_eq!(bench.fetch(&url).await.status, 200);
    bench.wait(1);
    bench.fetch(&url).await.refused(403, "not_allowed");
}

#[tokio::test]
async fn an_address_works_for_one_method_and_one_size() {
    let bench = Bench::new();
    let (kim, url) = stored(&bench, b"content").await;
    let mut upload = bench.announce(&kim, &[b"more"]).await.blobs.remove(0);
    bench.fetch(&upload.url).await.refused(403, "not_allowed");

    // A download address to write with.
    let down = shared::api::Upload {
        url,
        headers: [
            ("content-length".into(), "7".into()),
            (
                "x-amz-checksum-sha256".into(),
                server::storage::checksum(&blob(b"content").sha256),
            ),
        ]
        .into(),
        sha256: blob(b"content").sha256,
    };
    bench
        .put(&down, b"content")
        .await
        .refused(403, "not_allowed");

    let right = upload.headers.clone();
    upload.headers.insert("content-length".into(), "5".into());
    bench
        .put(&upload, b"more!")
        .await
        .refused(403, "not_allowed");
    upload.headers = right.clone();
    upload.headers.remove("x-amz-checksum-sha256");
    bench
        .put(&upload, b"more")
        .await
        .refused(403, "not_allowed");
    upload.headers = right.clone();
    upload.headers.remove("content-length");
    bench
        .put(&upload, b"more")
        .await
        .refused(400, "bad_request");
    upload.headers = right;
    assert_eq!(bench.put(&upload, b"more").await.status, 200);
    assert_eq!(
        bench.put(&upload, b"more").await.status,
        200,
        "again does no harm"
    );
    bench.wait(3600);
    bench
        .put(&upload, b"more")
        .await
        .refused(403, "not_allowed");
}

#[tokio::test]
async fn parts_and_heads() {
    let bench = Bench::new();
    let content: Vec<u8> = (0..200_000u32).flat_map(u32::to_le_bytes).collect();
    let (_, url) = stored(&bench, &content).await;
    let path = &url[url.find("/blobs/").unwrap()..];
    let ask = |method: &str, range: &str| {
        let request = Request::builder()
            .method(method)
            .uri(path)
            .header("range", range);
        bench.send(request.body(Body::empty()).unwrap())
    };
    let part = ask("GET", "bytes=70000-199999").await;
    assert_eq!(part.status, StatusCode::PARTIAL_CONTENT);
    assert_eq!(part.headers["content-range"], "bytes 70000-199999/800000");
    assert_eq!(part.headers["content-length"], "130000");
    assert_eq!(part.body, content[70_000..200_000]);
    let beyond = ask("GET", "bytes=800000-").await;
    assert_eq!(
        (beyond.status.as_u16(), &beyond.headers["content-range"]),
        (416, &"bytes */800000".parse().unwrap())
    );
    let head = ask("HEAD", "none").await;
    assert_eq!((head.status.as_u16(), head.body.len()), (200, 0));
    assert_eq!(head.headers["content-length"], "800000");
}

#[tokio::test]
async fn the_page_and_its_protection() {
    let bench = Bench::with(&[("PUBLIC_URL", "https://map.example.org")]);
    let page = bench
        .send(Request::get("/").body(Body::empty()).unwrap())
        .await;
    assert_eq!(page.status, 200);
    assert!(
        page.headers["content-type"]
            .to_str()
            .unwrap()
            .starts_with("text/html")
    );
    let policy = page.headers["content-security-policy"].to_str().unwrap();
    assert!(policy.starts_with("default-src 'none'") && !policy.contains("unsafe"));
    assert!(page.headers.contains_key("strict-transport-security"));
    let health = Request::get("/health").body(Body::empty()).unwrap();
    assert_eq!(bench.send(health).await.good_text(), "ok\n");
    let api = bench.get(OWNER, "/me").await;
    assert_eq!(
        (
            &api.headers["cache-control"],
            &api.headers["x-content-type-options"]
        ),
        (&"no-store".parse().unwrap(), &"nosniff".parse().unwrap())
    );
    assert!(!api.headers.contains_key("access-control-allow-origin"));
    for path in ["/etc/passwd", "/assets/../map.db", "/index.htm"] {
        let request = Request::get(path).body(Body::empty()).unwrap();
        bench.send(request).await.refused(404, "not_found");
    }
}

#[tokio::test]
async fn anybody_can_read_the_checklist() {
    let bench = Bench::new();
    let request = Request::get("/checklist.md").body(Body::empty()).unwrap();
    let list = bench.send(request).await;
    assert_eq!(list.status, 200);
    assert_eq!(list.headers["content-type"], "text/markdown; charset=utf-8");
    assert!(list.good_text().starts_with("# Checklist"));
}

#[tokio::test]
async fn texts_are_compressed_and_files_are_not() {
    let bench = Bench::new();
    let content = [b'a'; 10_000];
    let (_, url) = stored(&bench, &content).await;
    let file = &url[url.find("/blobs/").unwrap()..];
    let ask = |path: &str, accepted: Option<&str>| {
        let mut request = Request::get(path).header("authorization", format!("Bearer {OWNER}"));
        if let Some(accepted) = accepted {
            request = request.header("accept-encoding", accepted);
        }
        bench.send(request.body(Body::empty()).unwrap())
    };
    for path in ["/", "/api/v1/tiles"] {
        let plain = ask(path, None).await;
        assert_eq!(plain.status, 200);
        assert!(!plain.headers.contains_key("content-encoding"), "{path}");
        assert!(plain.good_text().starts_with(['<', '{']));
        for (accepted, used, start) in [
            ("gzip", "gzip", &[0x1f, 0x8b][..]),
            ("zstd", "zstd", &[0x28, 0xb5, 0x2f, 0xfd]),
            ("gzip, deflate, br, zstd", "zstd", &[0x28, 0xb5, 0x2f, 0xfd]),
        ] {
            let packed = ask(path, Some(accepted)).await;
            assert_eq!(packed.status, 200);
            assert_eq!(packed.headers["content-encoding"], used, "{path}");
            assert_eq!(packed.headers["vary"], "accept-encoding");
            assert!(packed.headers.contains_key("content-security-policy"));
            assert!(packed.body.starts_with(start), "{path} {accepted}");
        }
        let other = ask(path, Some("br")).await;
        assert!(!other.headers.contains_key("content-encoding"), "{path}");
    }
    for accepted in [None, Some("gzip, zstd")] {
        let whole = ask(file, accepted).await;
        assert!(!whole.headers.contains_key("content-encoding"));
        assert_eq!(whole.headers["content-length"], "10000");
        assert!(whole.body == content);
    }
}
