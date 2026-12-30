//! External users of one project: whoever may let agents work on it from elsewhere, with a token of their own. They are
//! made and removed in the window only. `users.json` of the project has their tokens, so that the window can show them again;
//! only its owner can read it, and it is not part of backups. `traffic.json` has how much each of them sent and received
//! per day.

use std::collections::BTreeMap;
use std::fs;
use std::io::{Read as _, Write as _};
use std::os::unix::fs::OpenOptionsExt as _;
use std::path::Path;

use anyhow::{Context, Result, bail};
use base64::Engine as _;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::model::now;

const FILE: &str = "users.json";
const TRAFFIC: &str = "traffic.json";
/// In front of every token, so that one is recognised where it should not be.
const PREFIX: &str = "abm_";

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct User {
    pub name: String,
    /// None for one made before tokens were kept.
    #[serde(default)]
    pub token: Option<String>,
    token_sha256: String,
    /// Seconds since 1970 when the token was made.
    pub since: u64,
}

/// What a user's requests and their answers held, seen from the user.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Bytes {
    pub sent: u64,
    pub received: u64,
}

/// For each user, the bytes of each day (`2026-12-29`) on which there were any.
pub type Traffic = BTreeMap<String, BTreeMap<String, Bytes>>;

pub fn traffic(project: &Path) -> Traffic {
    let read = fs::read(project.join(TRAFFIC)).ok();
    read.and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default()
}

fn write_traffic(project: &Path, traffic: &Traffic) -> Result<()> {
    let temp = project.join("traffic.tmp");
    fs::write(&temp, serde_json::to_vec(traffic)?)?;
    Ok(fs::rename(temp, project.join(TRAFFIC))?)
}

/// Counts `more` on top. Those who are no user of the project are left out.
pub fn add_traffic(project: &Path, mut more: Traffic) -> Result<()> {
    let users = list(project)?;
    more.retain(|name, _| users.iter().any(|u| u.name == *name));
    if more.is_empty() {
        return Ok(());
    }
    let mut all = traffic(project);
    for (name, days) in more {
        let of = all.entry(name).or_default();
        for (day, bytes) in days {
            let total = of.entry(day).or_default();
            total.sent += bytes.sent;
            total.received += bytes.received;
        }
    }
    write_traffic(project, &all)
}

pub fn list(project: &Path) -> Result<Vec<User>> {
    match fs::read(project.join(FILE)) {
        Ok(b) => serde_json::from_slice(&b).context(FILE),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(vec![]),
        Err(e) => Err(e).context(FILE),
    }
}

fn write(project: &Path, users: &[User]) -> Result<()> {
    let (file, temp) = (project.join(FILE), project.join("users.tmp"));
    // One left by a crash keeps the rights it has.
    fs::remove_file(&temp).ok();
    let mut options = fs::OpenOptions::new();
    let mut new = options
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&temp)?;
    new.write_all(&serde_json::to_vec_pretty(users)?)?;
    Ok(fs::rename(temp, file)?)
}

fn hash(token: &str) -> String {
    let digest = Sha256::digest(token.as_bytes());
    digest.iter().map(|b| format!("{b:02x}")).collect()
}

fn new_token() -> Result<String> {
    let mut random = [0; 32];
    fs::File::open("/dev/urandom")?.read_exact(&mut random)?;
    let text = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(random);
    Ok(format!("{PREFIX}{text}"))
}

/// The name comes in front of the names of the user's agents, with a `/` between.
fn check_name(name: &str) -> Result<()> {
    let fits = |c: char| c.is_alphanumeric() || "-_.".contains(c);
    if name.is_empty() || name.chars().count() > 32 || !name.chars().all(fits) {
        bail!("a name has 1 to 32 letters, digits, - _ or . and no spaces");
    }
    Ok(())
}

/// Gives the token.
pub fn add(project: &Path, name: &str) -> Result<String> {
    check_name(name)?;
    let mut users = list(project)?;
    if users.iter().any(|u| u.name.eq_ignore_ascii_case(name)) {
        bail!("there is a user {name} already");
    }
    let token = new_token()?;
    users.push(User {
        name: name.to_owned(),
        token: Some(token.clone()),
        token_sha256: hash(&token),
        since: now(),
    });
    write(project, &users)?;
    Ok(token)
}

/// A new token for a user; the old one stops working.
pub fn renew(project: &Path, name: &str) -> Result<String> {
    let mut users = list(project)?;
    let user = users.iter_mut().find(|u| u.name == name);
    let user = user.with_context(|| format!("there is no user {name}"))?;
    let token = new_token()?;
    (user.token, user.token_sha256, user.since) = (Some(token.clone()), hash(&token), now());
    write(project, &users)?;
    Ok(token)
}

pub fn remove(project: &Path, name: &str) -> Result<()> {
    let mut users = list(project)?;
    users.retain(|u| u.name != name);
    write(project, &users)?;
    // One who gets the same name later starts from nothing.
    let mut traffic = traffic(project);
    if traffic.remove(name).is_some() {
        write_traffic(project, &traffic)?;
    }
    Ok(())
}

pub fn forget_all(project: &Path) -> Result<()> {
    for file in [FILE, TRAFFIC] {
        match fs::remove_file(project.join(file)) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e).context(file),
            _ => {}
        }
    }
    Ok(())
}

/// Who of this project has that token.
pub fn find(project: &Path, token: &str) -> Option<String> {
    let wanted = hash(token);
    let users = list(project).ok()?;
    let user = users.into_iter().find(|u| u.token_sha256 == wanted)?;
    Some(user.name)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt as _;

    #[test]
    fn traffic_adds_up_per_day_and_goes_with_its_user() {
        let dir = std::env::temp_dir().join(format!("agentic-traffic-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        add(&dir, "alice").unwrap();
        let more = |user: &str, day: &str, sent, received| {
            let bytes = Bytes { sent, received };
            let days = BTreeMap::from([(day.to_owned(), bytes)]);
            add_traffic(&dir, BTreeMap::from([(user.to_owned(), days)])).unwrap();
        };
        more("alice", "2026-12-28", 1, 2);
        more("alice", "2026-12-29", 10, 20);
        more("alice", "2026-12-29", 100, 200);
        more("nobody", "2026-12-29", 5, 5);
        let all = traffic(&dir);
        assert_eq!(all.len(), 1, "only users");
        let today = Bytes {
            sent: 110,
            received: 220,
        };
        assert_eq!(all["alice"]["2026-12-29"], today);
        assert_eq!(all["alice"].len(), 2);
        remove(&dir, "alice").unwrap();
        assert!(traffic(&dir).is_empty());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_token_works_until_it_is_renewed_or_the_user_is_removed() {
        let dir = std::env::temp_dir().join(format!("agentic-users-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let first = add(&dir, "alice").unwrap();
        assert!(first.starts_with(PREFIX) && first.len() > 40);
        assert!(add(&dir, "Alice").is_err(), "the name is taken");
        assert!(add(&dir, "a/b").is_err() && add(&dir, "").is_err());
        assert_eq!(find(&dir, &first).as_deref(), Some("alice"));
        assert_eq!(find(&dir, "abm_wrong"), None);
        assert_eq!(list(&dir).unwrap()[0].token.as_ref(), Some(&first));
        let rights = fs::metadata(dir.join(FILE)).unwrap().permissions();
        assert_eq!(rights.mode() & 0o777, 0o600, "nobody else reads them");
        let second = renew(&dir, "alice").unwrap();
        assert_eq!(find(&dir, &first), None);
        assert_eq!(find(&dir, &second).as_deref(), Some("alice"));
        remove(&dir, "alice").unwrap();
        assert_eq!(find(&dir, &second), None);

        // From before tokens were kept: the hash still lets them in.
        let old = format!(
            r#"[{{"name":"bob","token_sha256":"{}","since":1}}]"#,
            hash("abm_old")
        );
        fs::write(dir.join(FILE), old).unwrap();
        assert_eq!(find(&dir, "abm_old").as_deref(), Some("bob"));
        assert_eq!(list(&dir).unwrap()[0].token, None);
        fs::remove_dir_all(dir).unwrap();
    }
}
