//! The other side of `docs/server.md`: asking the server, and fetching and sending the files that it gives addresses for.

use std::fs;
use std::io::{Read as _, Write as _};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use shared::api::{
    AllFeedback, AllSigns, Blob, Claim, ClaimTiles, Claims, DeleteFeedback, Download, Downloads, Failure, Feedback, MOST_BLOBS, Me,
    NewFeedback, PROTOCOL, Presence, Present, Publish, Published, PutSign, ReleaseTiles, Released, ResolveFeedback, RetireSign, Sha, SignState, SignVersions, TileState,
    Tiles, Upload, Uploads, Versions, WantDownloads, WantUploads,
};
use shared::grid::Place;

use crate::system;
use crate::tile::Blobs;

const AT_ONCE: usize = 8;
const TRIES: usize = 4;
/// An answer of the server itself.
const LARGEST_ANSWER: u64 = 64 << 20;

/// A server on this computer: what goes there does not go over the network.
pub fn is_near(url: &str) -> bool {
    let host = url.strip_prefix("http://").and_then(|rest| rest.split(['/', ':']).next());
    host.is_some_and(|h| h == "localhost" || h == "127.0.0.1")
}

/// Which server, and who we are there.
#[derive(Clone, Serialize, Deserialize)]
pub struct Access {
    pub url: String,
    pub token: String,
}

impl Access {
    /// A token goes over the network, so only encrypted, or to this computer.
    pub fn new(url: &str, token: &str) -> Result<Self> {
        let url = url.trim().trim_end_matches('/');
        if !is_near(url) && !url.starts_with("https://") {
            bail!("the address of the server starts with https://");
        }
        let token = token.trim();
        if token.is_empty() || !token.bytes().all(|b| b.is_ascii_graphic()) {
            bail!("the token has a space or another odd character in it, or is empty");
        }
        Ok(Self {
            url: url.into(),
            token: token.into(),
        })
    }

    pub fn read(file: &Path) -> Result<Option<Self>> {
        match fs::read(file) {
            Ok(b) => {
                Ok(Some(serde_json::from_slice(&b).with_context(|| {
                    format!("cannot read {}", file.display())
                })?))
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e).with_context(|| format!("cannot read {}", file.display())),
        }
    }

    /// Only its owner can read the file.
    pub fn write(&self, file: &Path) -> Result<()> {
        if let Some(folder) = file.parent() {
            fs::create_dir_all(folder)?;
        }
        let temp = file.with_extension("tmp");
        fs::remove_file(&temp).ok();
        let mut new = system::create_private(&temp)?;
        new.write_all(&serde_json::to_vec_pretty(self)?)?;
        Ok(fs::rename(temp, file)?)
    }
}

/// The server said no.
#[derive(Debug)]
pub struct Refused(pub Failure);

impl std::fmt::Display for Refused {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0.error)
    }
}

impl std::error::Error for Refused {}

pub struct Server {
    access: Access,
    agent: ureq::Agent,
}

/// Bytes done and bytes in all.
pub type Progress<'a> = &'a (dyn Fn(u64, u64) + Sync);

impl Server {
    pub fn new(access: Access) -> Self {
        let config = ureq::Agent::config_builder()
            .http_status_as_error(false)
            .timeout_connect(Some(Duration::from_secs(15)))
            .timeout_recv_response(Some(Duration::from_secs(60)))
            .user_agent("groningen-map-editor");
        Self {
            access,
            agent: config.build().into(),
        }
    }

    fn ask<T: DeserializeOwned>(&self, path: &str, body: Option<&impl Serialize>) -> Result<T> {
        self.ask_by(path, body, false)
    }

    fn ask_by<T: DeserializeOwned>(&self, path: &str, body: Option<&impl Serialize>, put: bool) -> Result<T> {
        let url = format!("{}/api/v1{path}", self.access.url);
        let token = format!("Bearer {}", self.access.token);
        let sent = match body {
            None => self.agent.get(&url).header("authorization", &token).call(),
            Some(b) => {
                let ask = if put { self.agent.put(&url) } else { self.agent.post(&url) };
                let ask = ask.header("authorization", &token);
                ask.header("content-type", "application/json")
                    .send(&serde_json::to_vec(b)?[..])
            }
        };
        let mut answer =
            sent.with_context(|| format!("cannot reach the server {}", self.access.url))?;
        let status = answer.status();
        let bytes = answer
            .body_mut()
            .with_config()
            .limit(LARGEST_ANSWER)
            .read_to_vec()?;
        if status.is_success() {
            return serde_json::from_slice(&bytes)
                .context("the server gave an answer that this program does not know");
        }
        match serde_json::from_slice::<Failure>(&bytes) {
            Ok(f) => Err(Refused(f).into()),
            Err(_) => bail!("the server answered with {status}"),
        }
    }

    fn get<T: DeserializeOwned>(&self, path: &str) -> Result<T> {
        self.ask(path, None::<&()>)
    }

    /// An older server is fine for looking, see [`Me::protocol`] and `Lock`.
    pub fn me(&self) -> Result<Me> {
        let me: Me = self.get("/me")?;
        if me.protocol > PROTOCOL {
            bail!("the server speaks version {} and this program {PROTOCOL}; update this program", me.protocol);
        }
        Ok(me)
    }

    /// All versions of a tile, newest first.
    pub fn versions(&self, tile: Place) -> Result<Versions> {
        self.get(&format!("/tiles/{tile}/versions"))
    }

    /// For what makes new versions of tiles.
    pub fn me_to_write(&self) -> Result<Me> {
        let me = self.me()?;
        if me.protocol < PROTOCOL {
            bail!("the server is older than this program: tiles can be changed again when it was updated");
        }
        Ok(me)
    }

    pub fn tiles(&self) -> Result<Tiles> {
        self.get("/tiles")
    }

    /// Tells where the agents here are, and gives those of everybody.
    pub fn meet(&self, here: &Present) -> Result<Presence> {
        self.ask("/presence", Some(here))
    }

    pub fn claim(&self, tiles: &[Place], note: Option<&str>) -> Result<Vec<Claim>> {
        let note = note.map(str::to_owned);
        let done: Claims = self.ask(
            "/claims",
            Some(&ClaimTiles {
                tiles: tiles.to_vec(),
                note,
            }),
        )?;
        Ok(done.claims)
    }

    pub fn release(&self, tiles: &[Place]) -> Result<Vec<Place>> {
        let done: Released = self.ask(
            "/claims/release",
            Some(&ReleaseTiles {
                tiles: tiles.to_vec(),
            }),
        )?;
        Ok(done.released)
    }

    pub fn publish(&self, what: &Publish) -> Result<Vec<TileState>> {
        let done: Published = self.ask("/publish", Some(what))?;
        Ok(done.tiles)
    }

    pub fn feedback(&self) -> Result<AllFeedback> {
        self.get("/feedback")
    }

    pub fn add_feedback(&self, new: &NewFeedback) -> Result<Feedback> {
        self.ask("/feedback", Some(new))
    }

    pub fn resolve_feedback(&self, id: u64, wish: &ResolveFeedback) -> Result<Feedback> {
        self.ask(&format!("/feedback/{id}/resolve"), Some(wish))
    }

    pub fn delete_feedback(&self, id: u64) -> Result<()> {
        let done = self.ask(&format!("/feedback/{id}/delete"), Some(&DeleteFeedback {}));
        done.map(|_: serde_json::Value| ())
    }

    pub fn signs(&self) -> Result<AllSigns> {
        self.get("/signs")
    }

    pub fn sign_versions(&self, name: &str) -> Result<SignVersions> {
        self.get(&format!("/signs/{name}/versions"))
    }

    pub fn put_sign(&self, name: &str, new: &PutSign) -> Result<SignState> {
        self.ask_by(&format!("/signs/{name}"), Some(new), true)
    }

    pub fn retire_sign(&self, name: &str, retired: bool) -> Result<SignState> {
        self.ask(&format!("/signs/{name}/retire"), Some(&RetireSign { retired }))
    }

    /// Fetches what is not here yet.
    pub fn fetch(&self, want: &[Blob], blobs: &Blobs, progress: Progress) -> Result<()> {
        let missing = || -> Vec<&Blob> { want.iter().filter(|b| !blobs.has(b)).collect() };
        let all: u64 = missing().iter().map(|b| b.size).sum();
        let done = AtomicU64::new(0);
        progress(0, all);
        self.again(missing, |list| {
            let names: Vec<Sha> = list.iter().map(|b| b.sha256.clone()).collect();
            let at: Downloads = self.ask("/downloads", Some(&WantDownloads { blobs: names }))?;
            let find = |b: &Blob| at.blobs.iter().find(|d| d.sha256 == b.sha256);
            side_by_side(list, |b| {
                let from = find(b)
                    .with_context(|| format!("the server gave no address for {}", b.sha256))?;
                let mut came = 0;
                let fetched = self.fetch_one(b, from, blobs, &mut |n| {
                    came += n;
                    progress(done.fetch_add(n, Ordering::Relaxed) + n, all);
                });
                if fetched.is_err() {
                    // It comes again from its beginning.
                    progress(done.fetch_sub(came, Ordering::Relaxed) - came, all);
                }
                fetched
            })
        })
    }

    fn fetch_one(&self, b: &Blob, from: &Download, blobs: &Blobs, came: &mut dyn FnMut(u64)) -> Result<()> {
        // The address holds a signature, so it stays out of messages. The token goes to nobody but the server.
        let mut got = || -> Result<()> {
            let mut answer = self.agent.get(&from.url).call()?;
            if !answer.status().is_success() {
                bail!("the storage answered with {}", answer.status());
            }
            let mut body = answer.body_mut().with_config().limit(b.size + 1).reader();
            let (mut bytes, mut part) = (vec![], vec![0; 1 << 16]);
            loop {
                match body.read(&mut part)? {
                    0 => break,
                    n => {
                        bytes.extend_from_slice(&part[..n]);
                        came(n as u64);
                    }
                }
            }
            blobs.take(b, &bytes)
        };
        got().with_context(|| format!("cannot fetch {}", b.sha256))
    }

    /// Sends what the storage does not have yet.
    pub fn send(&self, have: &[Blob], blobs: &Blobs, progress: Progress) -> Result<()> {
        let sent = parking_lot::Mutex::new(std::collections::BTreeSet::new());
        let missing = || -> Vec<&Blob> {
            let sent = sent.lock();
            have.iter().filter(|b| !sent.contains(&b.sha256)).collect()
        };
        let all: u64 = have.iter().map(|b| b.size).sum();
        let done = AtomicU64::new(0);
        let note = |b: &Blob| {
            sent.lock().insert(b.sha256.clone());
            progress(done.fetch_add(b.size, Ordering::Relaxed) + b.size, all);
        };
        self.again(missing, |list| {
            let want = WantUploads {
                blobs: list.iter().map(|b| (*b).clone()).collect(),
            };
            let at: Uploads = self.ask("/uploads", Some(&want))?;
            let (there, to_send): (Vec<&Blob>, Vec<&Blob>) =
                list.iter().partition(|b| at.present.contains(&b.sha256));
            there.into_iter().for_each(note);
            let find = |b: &Blob| at.blobs.iter().find(|u| u.sha256 == b.sha256);
            side_by_side(&to_send, |b| {
                let to = find(b)
                    .with_context(|| format!("the server gave no address for {}", b.sha256))?;
                self.send_one(b, to, blobs)?;
                note(b);
                Ok(())
            })
        })
    }

    fn send_one(&self, b: &Blob, to: &Upload, blobs: &Blobs) -> Result<()> {
        let bytes = fs::read(blobs.path(&b.sha256))?;
        let mut put = self.agent.put(&to.url);
        // The length comes from the bytes themselves.
        for (k, v) in to
            .headers
            .iter()
            .filter(|(k, _)| !k.eq_ignore_ascii_case("content-length"))
        {
            put = put.header(k, v);
        }
        let mut answer = put
            .send(&bytes[..])
            .with_context(|| format!("cannot send {}", b.sha256))?;
        if !answer.status().is_success() {
            let why = answer
                .body_mut()
                .with_config()
                .limit(2000)
                .read_to_string()
                .unwrap_or_default();
            bail!(
                "the storage did not take {}: {} {why}",
                b.sha256,
                answer.status()
            );
        }
        Ok(())
    }

    /// Works through a list in requests of the allowed size. What fails is tried again with new addresses, unless the server itself
    /// says no.
    fn again<'a>(
        &self,
        missing: impl Fn() -> Vec<&'a Blob>,
        work: impl Fn(&[&'a Blob]) -> Result<()>,
    ) -> Result<()> {
        let mut tried = 0;
        loop {
            let left = missing();
            if left.is_empty() {
                return Ok(());
            }
            let failed = left.chunks(MOST_BLOBS).find_map(|part| work(part).err());
            let Some(e) = failed else { continue };
            tried = if missing().len() < left.len() {
                1
            } else {
                tried + 1
            };
            if tried >= TRIES || e.downcast_ref::<Refused>().is_some() {
                return Err(e);
            }
            std::thread::sleep(Duration::from_millis(500 << tried));
        }
    }
}

/// Some at a time; all are tried, and the first error is given.
fn side_by_side<T: Sync>(list: &[T], work: impl Fn(&T) -> Result<()> + Sync) -> Result<()> {
    let next = std::sync::atomic::AtomicUsize::new(0);
    let run = || {
        let mut failed = None;
        while let Some(one) = list.get(next.fetch_add(1, Ordering::Relaxed)) {
            failed = failed.or(work(one).err());
        }
        failed
    };
    std::thread::scope(|s| {
        let running: Vec<_> = (0..AT_ONCE.min(list.len())).map(|_| s.spawn(run)).collect();
        let done = running.into_iter().map(|t| {
            t.join()
                .unwrap_or_else(|_| Some(anyhow!("a transfer crashed")))
        });
        // Waits for all of them.
        let failed: Vec<_> = done.collect();
        failed.into_iter().flatten().next().map_or(Ok(()), Err)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_token_is_only_sent_where_nobody_listens_in() {
        for good in [
            "https://map.example.org/",
            "http://127.0.0.1:47900",
            "http://localhost:1",
        ] {
            assert!(Access::new(good, " gme_x ").is_ok(), "{good}");
        }
        for bad in [
            "http://map.example.org",
            "map.example.org",
            "http://localhost.example.org",
            "http://127.0.0.1.example.org",
            "",
        ] {
            assert!(Access::new(bad, "gme_x").is_err(), "{bad}");
        }
        assert!(Access::new("https://a", "gme x").is_err());
    }

    #[test]
    fn only_the_owner_reads_the_token() {
        let file =
            std::env::temp_dir().join(format!("gme-access-{}/server.json", std::process::id()));
        assert!(Access::read(&file).unwrap().is_none());
        Access::new("https://a", "gme_x")
            .unwrap()
            .write(&file)
            .unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let mode = fs::metadata(&file).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
        }
        assert_eq!(Access::read(&file).unwrap().unwrap().token, "gme_x");
        fs::remove_dir_all(file.parent().unwrap()).unwrap();
    }

    #[test]
    fn all_of_a_list_is_tried_also_after_an_error() {
        let done = AtomicU64::new(0);
        let list: Vec<u32> = (0..100).collect();
        let failed = side_by_side(&list, |i| {
            done.fetch_add(1, Ordering::Relaxed);
            if *i == 3 { bail!("three") } else { Ok(()) }
        });
        assert_eq!(
            (failed.unwrap_err().to_string(), done.into_inner()),
            ("three".into(), 100)
        );
    }
}
