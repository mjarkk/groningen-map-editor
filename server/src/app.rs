//! What all requests share.

use std::sync::{Arc, Mutex, PoisonError};
use std::time::SystemTime;

use rusqlite::{Connection, Transaction};
use shared::api::Role;
use shared::signs::starters;

use crate::api::Fault;
use crate::claims::Ends;
use crate::config::{Config, DATABASE};
use crate::convert::Problems;
use crate::db;
use crate::people::{self, Caller};
use crate::presence::Everybody;
use crate::sign;
use crate::signs;
use crate::storage::{Folder, Storage};

pub type Clock = Box<dyn Fn() -> u64 + Send + Sync>;

#[derive(Clone)]
pub struct App(Arc<Inner>);

pub struct Inner {
    db: Mutex<Connection>,
    pub storage: Storage,
    pub clock: Clock,
    /// SHA-256 of the token of the owner.
    pub owner: [u8; 32],
    pub ends: Ends,
    pub present: Everybody,
    pub problems: Problems,
    /// The page is reached with https.
    pub https: bool,
}

impl std::ops::Deref for App {
    type Target = Inner;

    fn deref(&self) -> &Inner {
        &self.0
    }
}

pub fn clock() -> Clock {
    Box::new(|| {
        SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .map_or(0, |d| d.as_secs())
    })
}

pub fn random() -> [u8; 32] {
    let mut bytes = [0; 32];
    getrandom::fill(&mut bytes).expect("the system gives random numbers");
    bytes
}

impl App {
    pub fn open(config: Config, clock: Clock) -> Result<Self, String> {
        let within = |e: &dyn std::fmt::Display| format!("{}: {e}", config.data.display());
        std::fs::create_dir_all(&config.data).map_err(|e| within(&e))?;
        let mut connection = db::open(&config.data.join(DATABASE)).map_err(|e| within(&e))?;
        let tx = db::begin(&mut connection).map_err(|e| within(&e))?;

        let storage = match config.r2 {
            Some(s3) => Storage::R2(s3),
            None => {
                let key = folder_key(&tx).map_err(|e| within(&e))?;
                let folder =
                    Folder::open(config.data.join("blobs"), config.public_url.clone(), key)
                        .map_err(|e| within(&e))?;
                Storage::Folder(folder)
            }
        };
        let prepare = || -> rusqlite::Result<Result<(), String>> {
            let name = storage.name();
            match db::setting(&tx, "storage")? {
                None => db::set(&tx, "storage", &name)?,
                Some(known) if known == name => {}
                Some(known) => {
                    return Ok(Err(format!(
                        "the files of this map are in \"{known}\", but the settings say \"{name}\". \
                         Use another DATA_DIR, or see \"Moving the files\" in server/README.md"
                    )));
                }
            }
            signs::begin(&tx, clock(), starters::all())?;
            db::leap(&tx, clock())?;
            Ok(Ok(()))
        };
        prepare().map_err(|e| within(&e))??;
        tx.commit().map_err(|e| within(&e))?;

        Ok(Self(Arc::new(Inner {
            db: Mutex::new(connection),
            storage,
            clock,
            owner: sign::sha256(config.owner_token.as_bytes()),
            ends: Ends::default(),
            present: Everybody::default(),
            problems: Problems::default(),
            https: config.public_url.starts_with("https://"),
        })))
    }

    pub fn now(&self) -> u64 {
        (self.clock)()
    }

    /// Does `work` in one transaction that others wait for. A fault undoes all of it. As `work` cannot wait for the network, no
    /// transaction ever does.
    pub async fn change<T: Send + 'static>(
        &self,
        work: impl FnOnce(&Transaction, u64) -> Result<T, Fault> + Send + 'static,
    ) -> Result<T, Fault> {
        let app = self.clone();
        let done = tokio::task::spawn_blocking(move || {
            // A panic undid its transaction, so the connection is still good.
            let mut db = app.db.lock().unwrap_or_else(PoisonError::into_inner);
            let tx = db::begin(&mut db)?;
            let answer = work(&tx, app.now())?;
            tx.commit()?;
            Ok(answer)
        });
        done.await
            .unwrap_or_else(|e| Err(Fault::internal(&format!("a request ended early: {e}"))))
    }

    /// The same for somebody who must have at least this role. That is looked up in the same transaction, so whoever was removed
    /// a moment ago changes nothing any more.
    pub async fn change_as<T: Send + 'static>(
        &self,
        token: Token,
        least: Role,
        work: impl FnOnce(&Transaction, &Caller, u64) -> Result<T, Fault> + Send + 'static,
    ) -> Result<T, Fault> {
        let owner = self.owner;
        self.change(move |tx, now| {
            let caller = people::caller(tx, &token, owner, now)?;
            if caller.role < least {
                return Err(Fault::not_allowed(match least {
                    Role::Admin => "Only an admin may do that.",
                    _ => "You may look and download, but not change the map or its signs. Ask an admin.",
                }));
            }
            work(tx, &caller, now)
        })
        .await
    }
}

/// SHA-256 of what somebody sent.
#[derive(Clone, Copy)]
pub struct Token(pub [u8; 32]);

fn folder_key(tx: &Transaction) -> rusqlite::Result<[u8; 32]> {
    use shared::api::Sha;
    if let Some(key) = db::setting(tx, "folder_key")?.and_then(|text| Sha::new(&text)) {
        return Ok(key.digest());
    }
    let key = random();
    db::set(tx, "folder_key", Sha::of_digest(&key).as_str())?;
    Ok(key)
}
