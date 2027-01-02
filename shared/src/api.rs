//! The messages between the editor and the server, see `docs/server.md`.

use std::fmt;

use serde::{Deserialize, Deserializer, Serialize, de};

use crate::grid::Place;

/// Also another one when the format of the tiles changes: a program that does not know it stops here, instead of at the first tile.
pub const PROTOCOL: u32 = 4;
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
    TooMany,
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
    /// Later when its owner went on working; [`Presence`] has the current time.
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
    /// The version of which this one is a conversion to the current format: both have the same content.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub converted_from: Option<u32>,
    /// It is in the format of before. Everybody can look at it, but nobody can claim or publish it until the server has converted it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub unconverted: bool,
    /// Why the server cannot convert it. Only admins hear the reason itself.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub problem: Option<String>,
}

/// First and last column and row.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Area {
    pub x: [u32; 2],
    pub y: [u32; 2],
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Tiles {
    /// The rectangle around `rows`. Editors up to 0.1.1 know only this.
    pub area: Area,
    /// Which tiles may be claimed: row, first column, last column.
    #[serde(default)]
    pub rows: Vec<[u32; 3]>,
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
    /// As in [`TileState`]. Then `by`, `at` and `note` are those of that version.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub converted_from: Option<u32>,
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
    /// The last [`LAST_DAYS`] on which their agents worked or files went to or from them, newest first.
    #[serde(default)]
    pub days: Vec<ActiveDay>,
}

pub const LAST_DAYS: usize = 3;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ActiveDay {
    /// Its start, in UTC.
    pub day: u64,
    /// Versions of tiles, without those that were restored.
    pub published: u64,
    /// Bytes.
    pub downloaded: u64,
    pub uploaded: u64,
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

/// Tiles that one person may have claimed at once.
pub const MOST_CLAIMS: usize = 16;
/// The claims of a person end so many seconds after their agents last did something.
pub const CLAIM_LASTS: u64 = 3600;

/// Who said nothing for so many seconds is no longer shown.
pub const PRESENT: u64 = 45;
/// Of one person, in [`Present`].
pub const MOST_AGENTS: usize = 64;
/// Characters of the name of an agent and of what it does.
pub const LONGEST_NAME: usize = 40;
pub const LONGEST_DOING: usize = 200;

/// Characters of one piece of feedback, and of what is said when it is resolved.
pub const LONGEST_FEEDBACK: usize = 1000;
/// Unresolved pieces of one person.
pub const MOST_OPEN_FEEDBACK: usize = 1000;

/// What somebody thinks of a place in the map. It belongs to no tile: anybody leaves it anywhere, without a claim.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Feedback {
    /// Never used again, also after this one is deleted.
    pub id: u64,
    /// In coordinates of the map.
    pub at: [f32; 3],
    pub text: String,
    pub by: String,
    pub made: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resolved: Option<Resolved>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Resolved {
    pub by: String,
    pub at: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct AllFeedback {
    /// The clock of the server.
    pub now: u64,
    /// Oldest first.
    pub feedback: Vec<Feedback>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NewFeedback {
    pub at: [f32; 3],
    pub text: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ResolveFeedback {
    /// False opens it again.
    pub resolved: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DeleteFeedback {}

/// A design of signs as it is now. It is never deleted, because signs in tiles ask for it by name.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SignState {
    /// Never changes.
    pub name: String,
    /// The first is 1.
    pub version: u32,
    /// A [`crate::signs::Design`]. Not read along with the list, so that one that is newer than this program does not hide the others.
    pub design: serde_json::Value,
    /// Who made this version, and when.
    pub by: String,
    pub at: u64,
    /// Not for new signs. Those that have it still show it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub retired: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct AllSigns {
    /// The clock of the server.
    pub now: u64,
    /// In the order of their names, also those that are retired.
    pub signs: Vec<SignState>,
}

/// A new version of a design, or a new design.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PutSign {
    /// The version it was made from; 0 for a new design.
    pub base: u32,
    pub design: serde_json::Value,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RetireSign {
    /// False takes it back.
    pub retired: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SignVersion {
    pub version: u32,
    pub design: serde_json::Value,
    pub by: String,
    pub at: u64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SignVersions {
    /// Newest first.
    pub versions: Vec<SignVersion>,
}

/// Where an agent is at work: its last picture, or the place of its last edit.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AgentAt {
    pub name: String,
    /// In coordinates of the map.
    pub at: [f32; 3],
    /// From where it looks at that; None when it only worked there.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub eye: Option<[f32; 3]>,
    /// Degrees from bottom to top.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fov: Option<f32>,
    /// For a picture from straight above: metres from bottom to top.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub above: Option<f32>,
    #[serde(default)]
    pub doing: String,
    /// Seconds since it last did something.
    #[serde(default)]
    pub idle: u32,
}

/// What an agent did since its editor was started.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Totals {
    /// Pictures of the map it got.
    pub looks: u32,
    pub edits: u32,
}

/// All agents of one person that are at work now; this takes the place of what was sent before.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Present {
    pub agents: Vec<AgentAt>,
    /// Of each of `agents`, in the same order; empty from an editor up to 0.1.1. Not in [`AgentAt`]: those editors refuse an answer in
    /// which that has a field they do not know.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub totals: Vec<Totals>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PersonAt {
    pub name: String,
    pub agents: Vec<AgentAt>,
    /// As in [`Present`].
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub totals: Vec<Totals>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Presence {
    /// Another number than before means that a claim or a version changed: time to ask for `/tiles` again.
    pub changed: u64,
    /// Another number than before means that `/feedback` changed. 0 from a server that has none.
    #[serde(default)]
    pub feedback: u64,
    /// The same for `/signs`.
    #[serde(default)]
    pub signs: u64,
    /// The clock of the server.
    pub now: u64,
    /// When the claims of everybody who has any will end. This moves on while their agents work, without a change of `changed`.
    #[serde(default)]
    pub until: std::collections::BTreeMap<String, u64>,
    /// Everybody whose editor is open, also without agents, and also who asks.
    pub people: Vec<PersonAt>,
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
