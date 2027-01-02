//! Where the program keeps its things: one folder for this person, with the map they work on in `map/` (what `store` describes, and `checkout`),
//! files of the server in `blobs/`, and in `server.json` where that is and with which token.

use std::fs::{self, File};
use std::path::{Path, PathBuf};

use anyhow::{Result, bail};

use crate::checkout;
use crate::model::World;
use crate::store::{PackWriter, Project};
use crate::tile::Blobs;

const SERVER: &str = "https://groningen-map.unknownclouds.com";

#[derive(Clone)]
pub struct Library {
    root: PathBuf,
}

fn folder(name: &str) -> Option<PathBuf> {
    std::env::var_os(name).filter(|d| !d.is_empty()).map(PathBuf::from)
}

/// The server of the map. Another one is for tests.
pub fn server() -> String {
    std::env::var("GME_SERVER").unwrap_or_else(|_| SERVER.to_owned())
}

/// The folder of this person.
pub fn home() -> Option<PathBuf> {
    folder(if cfg!(windows) { "USERPROFILE" } else { "HOME" })
}

impl Library {
    pub fn at(root: PathBuf) -> Self {
        Self { root }
    }

    /// `$XDG_DATA_HOME/groningen-map-editor`, or the usual place for the data of programs. On Windows not the one that goes along to other
    /// computers: the map is gigabytes.
    pub fn standard() -> Self {
        let usual = || match cfg!(windows) {
            true => folder("LOCALAPPDATA"),
            false => home().map(|h| match cfg!(target_os = "macos") {
                true => h.join("Library/Application Support"),
                false => h.join(".local/share"),
            }),
        };
        let base = folder("XDG_DATA_HOME").or_else(usual).unwrap_or_default();
        Self::at(base.join("groningen-map-editor"))
    }

    pub fn map(&self) -> PathBuf {
        self.root.join("map")
    }

    /// Of the working copy in `dir`. Beside it, so that a test on a copy leaves those of the person alone.
    pub fn blobs(&self) -> Blobs {
        Blobs::at(self.root.join("blobs"))
    }

    pub fn access(&self) -> PathBuf {
        self.root.join("server.json")
    }

    /// The designs of signs as the server last gave them, so that signs show without it.
    pub fn signs(&self) -> PathBuf {
        self.root.join("signs.json")
    }

    /// For a new version of the program, while it is being fetched.
    pub fn update(&self) -> PathBuf {
        self.root.join("update")
    }

    /// The map, made when there is none yet: empty, and filled with what comes from the server.
    pub fn prepare(&self, me: &str) -> Result<PathBuf> {
        let dir = self.map();
        if !Project::is_project(&dir) {
            // Half of one, from a start that failed. The project file comes last.
            if dir.exists() {
                let aside = self.root.join(format!("map-{}", crate::model::now()));
                fs::rename(&dir, aside)?;
            }
            new_map(&dir, me)?;
        }
        Ok(dir)
    }

    /// Keeps a second window of the program from starting.
    pub fn only_window(&self) -> Result<File> {
        fs::create_dir_all(&self.root)?;
        let file = File::create(self.root.join(".lock"))?;
        if file.try_lock().is_err() {
            bail!("the program is open already");
        }
        Ok(file)
    }
}

fn new_map(dir: &Path, me: &str) -> Result<()> {
    fs::create_dir_all(dir.join("level"))?;
    checkout::begin(dir, me)?;
    let world = World::default();
    Project::create(dir, "Groningen", PackWriter::create(dir)?, &world)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_map_is_made_once() {
        let root = std::env::temp_dir().join(format!("gme-library-{}", std::process::id()));
        fs::remove_dir_all(&root).ok();
        let library = Library::at(root.clone());
        let dir = library.prepare("kim").unwrap();
        assert!(checkout::is_one(&dir));
        fs::write(dir.join("level/mark"), "x").unwrap();
        assert_eq!(library.prepare("kim").unwrap(), dir);
        assert!(dir.join("level/mark").exists(), "what is there stays");

        fs::remove_file(dir.join("project.json")).unwrap();
        library.prepare("kim").unwrap();
        assert!(!dir.join("level/mark").exists());
        let kept = fs::read_dir(&root).unwrap().flatten().any(|e| e.path().join("level/mark").exists());
        assert!(kept, "half a map is put aside, not deleted");

        let window = library.only_window().unwrap();
        assert!(library.only_window().is_err());
        drop(window);
        library.only_window().unwrap();
        fs::remove_dir_all(root).unwrap();
    }
}
