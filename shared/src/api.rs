//! The messages between the editor and the server, see `docs/server.md`.

use std::fmt;

use serde::{Deserialize, Deserializer, Serialize, de};

use crate::grid::Place;

pub const PROTOCOL: u32 = 1;
/// Of one file in the storage.
pub const LARGEST_BLOB: u64 = 64 << 20;
/// In one request for addresses.
pub const MOST_BLOBS: usize = 200;
pub const TOKEN_PREFIX: &str = "gme_";

/// SHA-256 of a file, as 64 small hexadecimal digits. This is also its name in the storage.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
pub struct Sha(String);

impl Sha {
    pub fn new(text: &str) -> Option<Self> {
        let fits = |b: u8| b.is_ascii_digit() || (b'a'..=b'f').contains(&b);
        (text.len() == 64 && text.bytes().all(fits)).then(|| Self(text.to_owned()))
    }

    pub fn of_digest(digest: &[u8; 32]) -> Self {
        Self(digest.iter().map(|b| format!("{b:02x}")).collect())
    }

    pub fn digest(&self) -> [u8; 32] {
        let digit = |b: u8| if b < b'a' { b - b'0' } else { b - b'a' + 10 };
        let text = self.0.as_bytes();
        std::array::from_fn(|i| digit(text[2 * i]) << 4 | digit(text[2 * i + 1]))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for Sha {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl<'de> Deserialize<'de> for Sha {
    fn deserialize<D: Deserializer<'de>>(from: D) -> Result<Self, D::Error> {
        let text = std::borrow::Cow::<str>::deserialize(from)?;
        Self::new(&text)
            .ok_or_else(|| de::Error::custom("not a SHA-256 in small hexadecimal digits"))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    /// Downloads.
    Viewer,
    /// Also claims and publishes.
    Member,
    /// Also manages people, ends claims of others and restores versions.
    Admin,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Code {
    BadRequest,
    NoAccess,
    NotAllowed,
    NotFound,
    Taken,
    NotYours,
    Outdated,
    MissingBlobs,
    TooLarge,
    Failed,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Failure {
    /// A sentence for people.
    pub error: String,
    pub code: Code,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub taken: Vec<Claim>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tiles: Vec<TileState>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub missing: Vec<Sha>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Me {
    pub name: String,
    pub role: Role,
    pub protocol: u32,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Blob {
    pub sha256: Sha,
    pub size: u64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Claim {
    pub tile: Place,
    pub by: String,
    pub since: u64,
    pub until: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct TileState {
    pub id: Place,
    /// 0 when nothing was ever published.
    pub version: u32,
    pub manifest: Option<Blob>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub by: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub at: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    pub claim: Option<Claim>,
}

/// Which tiles may be claimed: first and last column and row.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Area {
    pub x: [u32; 2],
    pub y: [u32; 2],
}

impl Area {
    pub fn holds(&self, place: Place) -> bool {
        let within = |v: u32, [a, b]: [u32; 2]| a <= v && v <= b;
        match place {
            Place::Base => true,
            Place::At(t) => within(t.x, self.x) && within(t.y, self.y),
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Tiles {
    pub area: Area,
    /// The clock of the server.
    pub now: u64,
    pub tiles: Vec<TileState>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Version {
    pub version: u32,
    pub manifest: Blob,
    pub by: String,
    pub at: u64,
    #[serde(default)]
    pub note: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub restored_from: Option<u32>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Versions {
    pub versions: Vec<Version>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ClaimTiles {
    pub tiles: Vec<Place>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Claims {
    pub claims: Vec<Claim>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReleaseTiles {
    pub tiles: Vec<Place>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Released {
    pub released: Vec<Place>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WantDownloads {
    pub blobs: Vec<Sha>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Download {
    pub sha256: Sha,
    pub size: u64,
    pub url: String,
    /// Where the same file is public. Try this first.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mirror: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Downloads {
    pub expires: u64,
    pub blobs: Vec<Download>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WantUploads {
    pub blobs: Vec<Blob>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Upload {
    pub sha256: Sha,
    pub url: String,
    /// To send along exactly like this.
    pub headers: std::collections::BTreeMap<String, String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Uploads {
    pub expires: u64,
    /// In the storage already.
    pub present: Vec<Sha>,
    pub blobs: Vec<Upload>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NewVersion {
    pub tile: Place,
    /// The version it was made from.
    pub base: u32,
    pub manifest: Sha,
    /// All that the manifest needs.
    pub blobs: Vec<Sha>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Publish {
    pub tiles: Vec<NewVersion>,
    pub note: String,
    /// Go on working on them.
    #[serde(default)]
    pub keep: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Published {
    pub tiles: Vec<TileState>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Restore {
    pub tile: Place,
    pub version: u32,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Restored {
    pub tile: TileState,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Person {
    pub name: String,
    pub role: Role,
    pub since: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_seen: Option<u64>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct People {
    pub people: Vec<Person>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NewPerson {
    pub name: String,
    pub role: Role,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NewRole {
    pub role: Role,
}

/// Shown once.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct NewToken {
    pub name: String,
    pub role: Role,
    pub token: String,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_hash_is_checked_and_reads_back() {
        let sha = Sha::of_digest(&std::array::from_fn(|i| (i * 7) as u8));
        assert_eq!(Sha::of_digest(&sha.digest()), sha);
        assert_eq!(Sha::new(sha.as_str()), Some(sha.clone()));
        for wrong in [
            "",
            "../etc/passwd",
            &sha.as_str().to_uppercase(),
            &sha.as_str()[1..],
        ] {
            assert_eq!(Sha::new(wrong), None);
        }
    }

    #[test]
    fn unknown_fields_are_a_mistake() {
        assert!(serde_json::from_str::<ClaimTiles>(r#"{"tiles": ["base", "1-2"]}"#).is_ok());
        assert!(serde_json::from_str::<ClaimTiles>(r#"{"tiles": [], "force": true}"#).is_err());
    }
}
