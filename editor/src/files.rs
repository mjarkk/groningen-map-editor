//! The JSON files that lie loose beside the map, such as `signals.json` and the parking places. The map refers to them
//! and they to the map, so they are in the history too. The folder `level/` of the project has them as they were last saved.

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;
use std::sync::Arc;

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use shared::tile::{is_loose, is_picture};

use crate::model::Fnv;

/// Content of one file, compressed: the history keeps many versions of files of some MB.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct MapFile {
    packed: Vec<u8>,
    hash: u64,
    len: u64,
}

pub type MapFiles = BTreeMap<Arc<str>, Arc<MapFile>>;

impl PartialEq for MapFile {
    fn eq(&self, other: &Self) -> bool {
        (self.hash, self.len) == (other.hash, other.len)
    }
}

impl MapFile {
    pub fn new(bytes: &[u8]) -> Self {
        let mut hash = Fnv::default();
        hash.write(bytes);
        Self {
            packed: lz4_flex::compress_prepend_size(bytes),
            hash: hash.0,
            len: bytes.len() as u64,
        }
    }

    pub fn bytes(&self) -> Result<Vec<u8>> {
        Ok(lz4_flex::decompress_size_prepended(&self.packed)?)
    }

    pub fn version(&self) -> String {
        format!("{:016x}-{}", self.hash, self.len)
    }
}

/// The name of a file as the map has it: with `/` between the folders, on Windows too.
pub fn relative(root: &Path, p: &Path) -> String {
    let parts = p.strip_prefix(root).unwrap_or(p).components();
    let parts: Vec<_> = parts.map(|c| c.as_os_str().to_string_lossy()).collect();
    parts.join("/")
}

/// A path without its extension: a material that names a `.png` also gets the `.dds` beside it.
pub fn stem(path: &str) -> &str {
    match path.rfind('.') {
        Some(dot) if !path[dot..].contains('/') => &path[..dot],
        _ => path,
    }
}

/// Stems of all pictures of the map that a text of JSON names.
pub fn files_in(json: &str) -> impl Iterator<Item = &str> {
    json.split('"').filter(|s| is_picture(s)).map(stem)
}

/// Those of a folder.
pub fn read(folder: &Path) -> Result<MapFiles> {
    let list = match fs::read_dir(folder) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(MapFiles::new()),
        other => other.with_context(|| format!("cannot read {}", folder.display()))?,
    };
    let mut files = MapFiles::new();
    for entry in list {
        let entry = entry?;
        let name = entry.file_name().to_string_lossy().into_owned();
        if is_loose(&name) && entry.path().is_file() {
            let bytes = fs::read(entry.path()).with_context(|| format!("cannot read {name}"))?;
            files.insert(name.into(), Arc::new(MapFile::new(&bytes)));
        }
    }
    Ok(files)
}

/// In a folder that was handed out: which versions they were.
const VERSIONS: &str = ".versions.json";

/// Writes them to a folder of their own, where somebody can change them for [`Edited`].
pub fn hand_out(files: &MapFiles, folder: &Path) -> Result<()> {
    if !folder.is_absolute() {
        bail!("the folder must be a full path");
    }
    let used = folder.exists() && fs::read_dir(folder)?.next().is_some();
    if used && !folder.join(VERSIONS).is_file() {
        bail!("{} is not empty", folder.display());
    }
    fs::create_dir_all(folder)?;
    let mut versions = BTreeMap::new();
    for (name, f) in files {
        fs::write(folder.join(&**name), f.bytes()?)?;
        versions.insert(name, f.version());
    }
    fs::write(folder.join(VERSIONS), serde_json::to_vec_pretty(&versions)?)?;
    Ok(())
}

/// A folder of [`hand_out`] that comes back.
pub struct Edited {
    files: MapFiles,
    versions: BTreeMap<String, String>,
}

impl Edited {
    pub fn read(folder: &Path) -> Result<Self> {
        let versions = fs::read(folder.join(VERSIONS)).with_context(|| {
            format!(
                "{} was not written by `read_files`; do that first and change the files there",
                folder.display()
            )
        })?;
        let files = read(folder)?;
        for (name, f) in &files {
            serde_json::from_slice::<serde::de::IgnoredAny>(&f.bytes()?)
                .with_context(|| format!("{name} is not valid JSON"))?;
        }
        Ok(Self {
            files,
            versions: serde_json::from_slice(&versions)?,
        })
    }

    /// The files that differ. Refuses when others changed one of them since it was handed out.
    pub fn changes(&self, now: &MapFiles) -> Result<Vec<(Arc<str>, Option<MapFile>)>> {
        let mut out = vec![];
        for (name, new) in &self.files {
            let there = now.get(name);
            let was = self.versions.get(&**name);
            if there == Some(new) || was == Some(&new.version()) {
                continue;
            }
            if there.map(|f| f.version()).as_ref() != was {
                bail!("others changed {name} since you read it; do `read_files` again");
            }
            out.push((name.clone(), Some((**new).clone())));
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Draft, World};
    use crate::store::{PackWriter, Project, Snapshot};
    use parking_lot::RwLock;
    use std::path::PathBuf;

    /// Folder that goes away with the test.
    struct Temp(PathBuf);

    impl Temp {
        fn new(name: &str) -> Self {
            let dir = std::env::temp_dir().join(format!("agentic-{name}-{}", std::process::id()));
            fs::remove_dir_all(&dir).ok();
            fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }

        /// A saved project with one file.
        fn project(&self) -> PathBuf {
            let dir = self.0.join("project");
            fs::create_dir_all(dir.join("level")).unwrap();
            fs::write(dir.join("level/signals.json"), "[1]").unwrap();
            let pack = PackWriter::create(&dir).unwrap();
            Project::create(&dir, "p", pack, &World::default()).unwrap();
            dir
        }

        /// What an edit in a folder that was handed out changes.
        fn edited(&self, w: &World, name: &str, content: &str) -> Draft {
            let folder = self.0.join("own");
            hand_out(&w.files, &folder).unwrap();
            fs::write(folder.join(name), content).unwrap();
            Draft {
                files: Edited::read(&folder).unwrap().changes(&w.files).unwrap(),
                ..Default::default()
            }
        }
    }

    impl Drop for Temp {
        fn drop(&mut self) {
            fs::remove_dir_all(&self.0).ok();
        }
    }

    #[test]
    fn files_are_undone_and_saved_with_the_map() {
        let t = Temp::new("files");
        let dir = t.project();
        let signals = dir.join("level/signals.json");
        let on_disk = || fs::read_to_string(&signals).unwrap();
        let (mut p, mut w) = Project::open(&dir).unwrap();
        let draft = t.edited(&w, "signals.json", "[2]");
        assert_eq!(draft.files.len(), 1);
        let two = w.commit("a", "two", draft).rev;
        let new = w.commit("a", "sites", t.edited(&w, "sites.json", "{}")).rev;
        assert_eq!(on_disk(), "[1]", "not before the save");
        p.save(Snapshot::of(&w)).unwrap();
        assert_eq!(on_disk(), "[2]");

        let (mut p, mut w) = Project::open(&dir).unwrap();
        let three = w.commit("b", "three", t.edited(&w, "signals.json", "[3]"));
        let refused = w.undo(two, "a").err().unwrap().to_string();
        assert!(refused.contains("signals.json was changed again by b"));
        w.undo(three.rev, "b").unwrap();
        w.undo(two, "a").unwrap();
        w.undo(new, "a").unwrap();
        p.save(Snapshot::of(&w)).unwrap();
        assert_eq!(on_disk(), "[1]");
        assert!(!dir.join("level/sites.json").exists());
    }

    #[test]
    fn a_change_of_others_is_not_overwritten() {
        let t = Temp::new("files-late");
        let (_, mut w) = Project::open(&t.project()).unwrap();
        let folder = t.0.join("mine");
        hand_out(&w.files, &folder).unwrap();
        fs::write(folder.join("signals.json"), "[2]").unwrap();
        let mine = Edited::read(&folder).unwrap();
        w.commit("b", "theirs", t.edited(&w, "signals.json", "[3]"));
        assert!(mine.changes(&w.files).is_err());
        fs::write(folder.join("signals.json"), "[2").unwrap();
        assert!(Edited::read(&folder).is_err(), "not JSON");
        assert!(Edited::read(&t.0).is_err(), "not handed out");
        assert!(hand_out(&w.files, &t.0).is_err(), "not empty");
    }

    #[test]
    fn what_another_program_writes_becomes_a_change() {
        let t = Temp::new("files-outside");
        let dir = t.project();
        let (mut p, w) = Project::open(&dir).unwrap();
        let w = RwLock::new(w);
        assert!(p.look_outside(&w).unwrap().is_empty());
        assert_eq!(w.read().rev, 0);
        fs::write(dir.join("level/signals.json"), "[5]").unwrap();
        assert!(p.look_outside(&w).unwrap().is_empty());
        let rev = w.read().rev;
        assert_eq!(w.read().files["signals.json"].bytes().unwrap(), b"[5]");
        w.write().undo(rev, "a").unwrap();

        fs::write(dir.join("level/signals.json"), "[6]").unwrap();
        assert_eq!(p.look_outside(&w).unwrap(), ["signals.json"]);
        p.save(Snapshot::of(&w.read())).unwrap();
        let kept = |name: &str| {
            fs::read_dir(&dir).unwrap().any(|e| {
                let e = e.unwrap();
                e.file_name().to_string_lossy().starts_with(name)
                    && fs::read(e.path()).unwrap() == b"[6]"
            })
        };
        assert!(kept("outside-"));
        assert_eq!(fs::read(dir.join("level/signals.json")).unwrap(), b"[1]");
    }
}
