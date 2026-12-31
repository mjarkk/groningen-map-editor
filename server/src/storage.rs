//! Where the files are: in R2, or in a folder of this computer.

use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

use base64::Engine;
use base64::prelude::BASE64_STANDARD;
use hmac::Mac;
use reqwest::{Method, Response, StatusCode, header};
use sha2::{Digest, Sha256};
use shared::api::{Blob, Sha, Upload};

use crate::sign::{self, Headers, Keys, Request};

/// How long an address works.
pub const WORKS_FOR: u64 = 3600;
/// Requests to the storage at the same time, for one request of a person.
pub const AT_ONCE: usize = 8;

pub enum Storage {
    R2(S3),
    Folder(Folder),
}

/// What a look at the storage tells without reading the file.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Found {
    Right,
    Wrong,
    /// It is there with the right size, but its checksum is not told.
    Unsure,
}

pub fn checksum(sha: &Sha) -> String {
    BASE64_STANDARD.encode(sha.digest())
}

impl Storage {
    /// Files of one storage are not in another, so the database remembers which one it is about.
    pub fn name(&self) -> String {
        match self {
            Self::R2(s3) => format!("r2 {}/{}", s3.endpoint, s3.bucket),
            Self::Folder(_) => "folder".into(),
        }
    }

    pub fn download(&self, sha: &Sha, now: u64) -> String {
        match self {
            Self::R2(s3) => s3.presign("GET", sha, &Headers::new(), now),
            Self::Folder(folder) => folder.address("GET", sha, 0, now + WORKS_FOR),
        }
    }

    pub fn upload(&self, blob: &Blob, now: u64) -> Upload {
        let headers = Headers::from([
            ("content-length".into(), blob.size.to_string()),
            ("x-amz-checksum-sha256".into(), checksum(&blob.sha256)),
        ]);
        let url = match self {
            Self::R2(s3) => s3.presign("PUT", &blob.sha256, &headers, now),
            Self::Folder(folder) => folder.address("PUT", &blob.sha256, blob.size, now + WORKS_FOR),
        };
        Upload {
            sha256: blob.sha256.clone(),
            url,
            headers,
        }
    }

    pub async fn look(&self, blob: &Blob, now: u64) -> Result<Found, String> {
        match self {
            Self::R2(s3) => s3.look(blob, now).await,
            Self::Folder(folder) => folder.look(blob).await,
        }
    }

    /// Whether exactly this file is there, by reading it when nothing less will do.
    pub async fn holds(&self, blob: &Blob, now: u64) -> Result<bool, String> {
        match (self.look(blob, now).await?, self) {
            (Found::Unsure, Self::R2(s3)) => s3.has_content(blob, now).await,
            (found, _) => Ok(found == Found::Right),
        }
    }

    pub async fn read(&self, sha: &Sha, now: u64) -> Result<Vec<u8>, String> {
        match self {
            Self::R2(s3) => s3.read(sha, now).await,
            Self::Folder(folder) => tokio::fs::read(folder.path(sha))
                .await
                .map_err(|e| e.to_string()),
        }
    }

    /// Stores a file that the server itself made.
    pub async fn write(&self, blob: &Blob, bytes: Vec<u8>, now: u64) -> Result<(), String> {
        match self {
            Self::R2(s3) => s3.write(self.upload(blob, now), bytes).await,
            Self::Folder(folder) => {
                let (unfinished, path) = (folder.unfinished(), folder.path(&blob.sha256));
                let write = move || {
                    let mut file = tempfile::NamedTempFile::new_in(unfinished)?;
                    file.write_all(&bytes)?;
                    keep(file, &path)
                };
                tokio::task::spawn_blocking(write)
                    .await
                    .map_err(|e| e.to_string())?
                    .map_err(|e: io::Error| e.to_string())
            }
        }
    }

    pub async fn delete(&self, sha: &Sha, now: u64) -> Result<(), String> {
        match self {
            Self::R2(s3) => s3.delete(sha, now).await,
            Self::Folder(folder) => match tokio::fs::remove_file(folder.path(sha)).await {
                Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e.to_string()),
                _ => Ok(()),
            },
        }
    }
}

/// A bucket behind the S3 protocol, with its name as the first part of the path.
pub struct S3 {
    http: reqwest::Client,
    endpoint: String,
    host: String,
    bucket: String,
    keys: Keys,
}

impl S3 {
    pub fn new(endpoint: String, bucket: String, keys: Keys) -> Self {
        let http = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(Duration::from_secs(10))
            .read_timeout(Duration::from_secs(60))
            .timeout(Duration::from_secs(600))
            .build()
            .expect("the settings of the client are right");
        let host = endpoint
            .split_once("://")
            .map_or(endpoint.as_str(), |(_, host)| host)
            .to_owned();
        Self {
            http,
            endpoint,
            host,
            bucket,
            keys,
        }
    }

    fn path(&self, sha: &Sha) -> String {
        format!("/{}/blobs/{sha}", self.bucket)
    }

    pub fn presign(&self, method: &str, sha: &Sha, headers: &Headers, now: u64) -> String {
        let path = self.path(sha);
        let mut headers = headers.clone();
        headers.insert("host".into(), self.host.clone());
        let request = Request {
            method,
            path: &path,
            headers: &headers,
        };
        let query = self.keys.presign(&sign::stamp(now), &request, WORKS_FOR);
        format!("{}{path}?{query}", self.endpoint)
    }

    /// Tries again when the storage is busy or cannot be reached.
    async fn send(
        &self,
        method: Method,
        sha: &Sha,
        more: &[(&str, &str)],
        now: u64,
    ) -> Result<Response, String> {
        let path = self.path(sha);
        let payload = sign::hex(&sign::sha256(b""));
        let time = sign::stamp(now);
        let mut headers: Headers = more
            .iter()
            .map(|(name, value)| (name.to_string(), value.to_string()))
            .collect();
        headers.insert("host".into(), self.host.clone());
        headers.insert("x-amz-content-sha256".into(), payload.clone());
        headers.insert("x-amz-date".into(), time.clone());
        let request = Request {
            method: method.as_str(),
            path: &path,
            headers: &headers,
        };
        let authorization = self.keys.authorization(&time, &request, &payload);

        let mut pause = Duration::from_millis(250);
        for last in [false, false, true] {
            let mut request = self
                .http
                .request(method.clone(), format!("{}{path}", self.endpoint))
                .header(header::AUTHORIZATION, &authorization);
            for (name, value) in headers.iter().filter(|(name, _)| *name != "host") {
                request = request.header(name, value);
            }
            match request.send().await {
                Ok(answer) if !busy(answer.status()) => return Ok(answer),
                Ok(answer) if last => {
                    return Err(format!("{method} of {sha}: {}", answer.status()));
                }
                // The address is left out: errors end up in the log.
                Err(e) if last => return Err(format!("{method} of {sha}: {}", e.without_url())),
                _ => {}
            }
            tokio::time::sleep(pause).await;
            pause *= 4;
        }
        unreachable!("the last attempt returns")
    }

    async fn look(&self, blob: &Blob, now: u64) -> Result<Found, String> {
        let sha = &blob.sha256;
        let more = [("x-amz-checksum-mode", "ENABLED")];
        let answer = self.send(Method::HEAD, sha, &more, now).await?;
        if answer.status() == StatusCode::NOT_FOUND {
            return Ok(Found::Wrong);
        }
        let answer = fine(answer, "HEAD", sha)?;
        let text = |name: &str| answer.headers().get(name).and_then(|v| v.to_str().ok());
        if text("content-length") != Some(blob.size.to_string().as_str()) {
            return Ok(Found::Wrong);
        }
        Ok(match text("x-amz-checksum-sha256") {
            Some(told) if told == checksum(sha) => Found::Right,
            // One with `-` is made of the checksums of parts.
            Some(told) if !told.contains('-') => Found::Wrong,
            _ => Found::Unsure,
        })
    }

    /// Reads the whole file to see whether it is this one.
    async fn has_content(&self, blob: &Blob, now: u64) -> Result<bool, String> {
        let sha = &blob.sha256;
        let answer = self.send(Method::GET, sha, &[], now).await?;
        if answer.status() == StatusCode::NOT_FOUND {
            return Ok(false);
        }
        let mut answer = fine(answer, "GET", sha)?;
        let mut hasher = Sha256::new();
        while let Some(piece) = answer
            .chunk()
            .await
            .map_err(|e| format!("GET of {sha}: {}", e.without_url()))?
        {
            hasher.update(&piece);
        }
        Ok(Sha::of_digest(&hasher.finalize().into()) == *sha)
    }

    async fn read(&self, sha: &Sha, now: u64) -> Result<Vec<u8>, String> {
        let answer = self.send(Method::GET, sha, &[], now).await?;
        let bytes = fine(answer, "GET", sha)?.bytes().await;
        bytes
            .map(|b| b.to_vec())
            .map_err(|e| format!("GET of {sha}: {}", e.without_url()))
    }

    /// As people do it, with the checksum that the storage compares.
    async fn write(&self, to: Upload, bytes: Vec<u8>) -> Result<(), String> {
        let sha = &to.sha256;
        let mut request = self.http.put(&to.url).body(bytes);
        for (name, value) in &to.headers {
            request = request.header(name, value);
        }
        let answer = request.send().await;
        let answer = answer.map_err(|e| format!("PUT of {sha}: {}", e.without_url()))?;
        fine(answer, "PUT", sha).map(drop)
    }

    async fn delete(&self, sha: &Sha, now: u64) -> Result<(), String> {
        let answer = self.send(Method::DELETE, sha, &[], now).await?;
        if answer.status() == StatusCode::NOT_FOUND {
            return Ok(());
        }
        fine(answer, "DELETE", sha).map(drop)
    }
}

fn busy(status: StatusCode) -> bool {
    status.is_server_error() || status == StatusCode::TOO_MANY_REQUESTS
}

fn fine(answer: Response, method: &str, sha: &Sha) -> Result<Response, String> {
    let status = answer.status();
    if status.is_success() {
        Ok(answer)
    } else {
        Err(format!("{method} of {sha}: {status}"))
    }
}

/// Files under their own name, given out by this server itself.
pub struct Folder {
    root: PathBuf,
    public_url: String,
    key: [u8; 32],
}

impl Folder {
    pub fn open(root: PathBuf, public_url: String, key: [u8; 32]) -> io::Result<Self> {
        let folder = Self {
            root,
            public_url,
            key,
        };
        // What uploads left behind when the server ended.
        match std::fs::remove_dir_all(folder.unfinished()) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
            _ => std::fs::create_dir_all(folder.unfinished())?,
        }
        Ok(folder)
    }

    /// One that is only read, also while a server uses it.
    pub fn to_look(root: PathBuf) -> Self {
        Self {
            root,
            public_url: String::new(),
            key: [0; 32],
        }
    }

    pub fn path(&self, sha: &Sha) -> PathBuf {
        self.root.join(&sha.as_str()[..2]).join(sha.as_str())
    }

    pub fn unfinished(&self) -> PathBuf {
        self.root.join("unfinished")
    }

    fn seal(&self, method: &str, sha: &Sha, size: u64, expires: u64) -> hmac::Hmac<Sha256> {
        let mut mac = sign::mac(&self.key);
        mac.update(format!("{method}\n{sha}\n{size}\n{expires}").as_bytes());
        mac
    }

    fn address(&self, method: &str, sha: &Sha, size: u64, expires: u64) -> String {
        let signature = self.seal(method, sha, size, expires).finalize();
        format!(
            "{}/blobs/{sha}?expires={expires}&signature={}",
            self.public_url,
            sign::hex(&signature.into_bytes())
        )
    }

    /// `size` is 0 for a download.
    pub fn allows(&self, method: &str, blob: &Blob, expires: u64, signature: &Sha) -> bool {
        self.seal(method, &blob.sha256, blob.size, expires)
            .verify_slice(&signature.digest())
            .is_ok()
    }

    async fn look(&self, blob: &Blob) -> Result<Found, String> {
        // The content was checked when it was written.
        match tokio::fs::metadata(self.path(&blob.sha256)).await {
            Ok(file) if file.len() == blob.size => Ok(Found::Right),
            Ok(_) => Ok(Found::Wrong),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(Found::Wrong),
            Err(e) => Err(e.to_string()),
        }
    }
}

/// Moves an uploaded file to its place, so that it is there completely or not at all.
pub fn keep(file: tempfile::NamedTempFile, path: &Path) -> io::Result<()> {
    file.as_file().sync_all()?;
    if let Some(folder) = path.parent() {
        std::fs::create_dir_all(folder)?;
    }
    file.persist(path)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn r2() -> S3 {
        let keys = Keys {
            id: "AKIAIOSFODNN7EXAMPLE".into(),
            secret: "wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKEY".into(),
            region: "auto".into(),
        };
        let endpoint = "https://account.r2.cloudflarestorage.com".into();
        S3::new(endpoint, "map".into(), keys)
    }

    /// The signatures are those of botocore for the same requests at the same moment.
    #[test]
    fn addresses_for_people_are_what_the_client_of_amazon_makes() {
        let storage = Storage::R2(r2());
        let blob = Blob {
            sha256: Sha::of_digest(&sign::sha256(b"Welcome to Amazon S3.")),
            size: 21,
        };
        let start = format!(
            "https://account.r2.cloudflarestorage.com/map/blobs/{}?X-Amz-Algorithm=AWS4-HMAC-SHA256\
             &X-Amz-Credential=AKIAIOSFODNN7EXAMPLE%2F20130524%2Fauto%2Fs3%2Faws4_request\
             &X-Amz-Date=20130524T000000Z&X-Amz-Expires=3600",
            blob.sha256
        );
        let now = 1_369_353_600;
        assert_eq!(
            storage.download(&blob.sha256, now),
            format!(
                "{start}&X-Amz-SignedHeaders=host\
                 &X-Amz-Signature=f2ea0c684f51e2be9bd471a4335c6148e5d2a9686b42c8e7c7f5609a7e62e006"
            )
        );
        let upload = storage.upload(&blob, now);
        assert_eq!(
            upload.url,
            format!(
                "{start}&X-Amz-SignedHeaders=content-length%3Bhost%3Bx-amz-checksum-sha256\
                 &X-Amz-Signature=d759529371854ff92851ad868dd7d1c041a81729d843172a3630eed52552b2f2"
            )
        );
        assert_eq!(upload.headers["content-length"], "21");
        assert_eq!(upload.headers.len(), 2);
    }
}
