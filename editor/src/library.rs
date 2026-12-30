//! Where projects live: a folder of this program alone, with one folder per project. The name of that folder is the name of
//! the project, and nobody outside the program needs to know where it is.
//!
//! `projects/<name>/` holds what `store` describes, `backups/<name>/` what `backup` describes, `removed/` what was removed
//! from the list, `last` the project that was open in the window.

use std::fs::{self, File};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};

use crate::model::now;
use crate::store::{Project, copy_tree, hold};
use crate::users;

const LONGEST_NAME: usize = 60;

/// The domain name under which external users reach their server, when a tunnel or proxy forwards it there.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Public {
    /// Empty without one. May end in `:port`.
    pub domain: String,
    pub https: bool,
}

impl Default for Public {
    fn default() -> Self {
        Self {
            domain: String::new(),
            https: true,
        }
    }
}

impl Public {
    /// What was typed. A whole address is taken too, and then says itself whether it is HTTPS.
    pub fn parse(typed: &str, https: bool) -> Result<Self> {
        let typed = typed.trim();
        let (rest, https) = match typed.split_once("://") {
            Some(("https", rest)) => (rest, true),
            Some(("http", rest)) => (rest, false),
            Some(_) => bail!("the address starts with https:// or http://"),
            None => (typed, https),
        };
        let rest = rest.trim_end_matches('/');
        let domain = rest.strip_suffix("/remote/mcp").unwrap_or(rest);
        let (name, port) = match domain.split_once(':') {
            Some((name, port)) => (name, Some(port)),
            None => (domain, None),
        };
        // It goes into a command for a shell: nothing that means something there.
        let fits = |c: char| c.is_ascii_alphanumeric() || ".-".contains(c);
        let port_fits = port.is_none_or(|p| p.parse::<u16>().is_ok_and(|p| p > 0));
        let part_fits = |p: &str| !p.is_empty() && !p.starts_with('-');
        if !domain.is_empty()
            && !(name.chars().all(fits) && name.split('.').all(part_fits) && port_fits)
        {
            bail!("give a domain name, as foo.bar.com");
        }
        Ok(Self {
            domain: domain.to_owned(),
            https,
        })
    }

    /// Where external users connect to; None without a domain.
    pub fn url(&self) -> Option<String> {
        Some(format!("{}remote/mcp", self.web_url()?))
    }

    /// Where they look around in a browser.
    pub fn web_url(&self) -> Option<String> {
        let scheme = if self.https { "https" } else { "http" };
        (!self.domain.is_empty()).then(|| format!("{scheme}://{}/", self.domain))
    }
}

#[derive(Clone)]
pub struct Library {
    root: PathBuf,
}

/// The list of earlier versions, which kept projects wherever the person had put them.
#[derive(Default, Serialize, Deserialize)]
struct Registry {
    projects: Vec<PathBuf>,
    last: Option<PathBuf>,
}

/// Where that list is.
pub fn old_registry() -> PathBuf {
    let base = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")));
    base.unwrap_or_default()
        .join("groningen-map-editor/projects.json")
}

/// A name that can be a folder on every system.
fn clean(wanted: &str) -> String {
    let name: String = wanted
        .chars()
        .map(|c| match c {
            '/' | '\\' | ':' => '_',
            c if c.is_control() => '_',
            c => c,
        })
        .take(LONGEST_NAME)
        .collect();
    match name.trim().trim_start_matches('.').trim() {
        "" => "map".into(),
        name => name.into(),
    }
}

impl Library {
    pub fn at(root: PathBuf) -> Self {
        Self { root }
    }

    /// `$XDG_DATA_HOME/groningen-map-editor`, or the usual place for the data of programs.
    pub fn standard() -> Self {
        let set = std::env::var_os("XDG_DATA_HOME").filter(|d| !d.is_empty());
        let usual = || {
            let below = match cfg!(target_os = "macos") {
                true => "Library/Application Support",
                false => ".local/share",
            };
            std::env::var_os("HOME").map(|h| PathBuf::from(h).join(below))
        };
        let base = set.map(PathBuf::from).or_else(usual).unwrap_or_default();
        Self::at(base.join("groningen-map-editor"))
    }

    fn projects(&self) -> PathBuf {
        self.root.join("projects")
    }

    /// Names of the projects, in order.
    pub fn list(&self) -> Vec<String> {
        let entries = fs::read_dir(self.projects())
            .into_iter()
            .flatten()
            .flatten();
        let mut names: Vec<String> = entries
            .filter(|e| Project::is_project(&e.path()))
            .filter_map(|e| e.file_name().into_string().ok())
            .filter(|n| !n.starts_with('.'))
            .collect();
        names.sort_by_key(|n| n.to_lowercase());
        names
    }

    pub fn dir(&self, name: &str) -> Result<PathBuf> {
        let dir = self.projects().join(name);
        let plain = !name.starts_with('.') && !name.contains(['/', '\\']);
        if !plain || !Project::is_project(&dir) {
            bail!("there is no project {name}");
        }
        Ok(fs::canonicalize(dir)?)
    }

    /// The name of the project in this folder, when it is one of these.
    pub fn name_of(&self, dir: &Path) -> Option<String> {
        let projects = fs::canonicalize(self.projects()).ok()?;
        let dir = fs::canonicalize(dir).ok()?;
        (dir.parent() == Some(&*projects)).then_some(())?;
        dir.file_name()?.to_str().map(str::to_owned)
    }

    /// Where a new project goes: a name like `wanted` that is still free.
    pub fn new_dir(&self, wanted: &str) -> Result<PathBuf> {
        let projects = self.projects();
        fs::create_dir_all(&projects)
            .with_context(|| format!("cannot make {}", projects.display()))?;
        let wanted = clean(wanted);
        let numbered = (2..).map(|n| format!("{wanted} {n}"));
        let mut names = std::iter::once(wanted.clone()).chain(numbered);
        let free = names.find(|n| !projects.join(n).exists());
        Ok(projects.join(free.context("no free name")?))
    }

    pub fn last(&self) -> Option<PathBuf> {
        let name = fs::read_to_string(self.root.join("last")).ok()?;
        self.dir(name.trim()).ok()
    }

    pub fn set_last(&self, name: &str) -> Result<()> {
        fs::create_dir_all(&self.root)?;
        Ok(fs::write(self.root.join("last"), name)?)
    }

    pub fn backups(&self, name: &str) -> PathBuf {
        self.root.join("backups").join(name)
    }

    pub fn public(&self) -> Public {
        let text = fs::read(self.root.join("public.json")).ok();
        let kept = text.and_then(|t| serde_json::from_slice(&t).ok());
        kept.unwrap_or_default()
    }

    pub fn set_public(&self, public: &Public) -> Result<()> {
        fs::create_dir_all(&self.root)?;
        let file = self.root.join("public.json");
        Ok(fs::write(file, serde_json::to_vec_pretty(public)?)?)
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

    /// The window starts again in this project instead of asking which one.
    pub fn set_reopen(&self, name: &str) -> Result<()> {
        fs::create_dir_all(&self.root)?;
        Ok(fs::write(self.root.join("reopen"), name)?)
    }

    pub fn take_reopen(&self) -> Option<String> {
        let file = self.root.join("reopen");
        let name = fs::read_to_string(&file).ok()?;
        fs::remove_file(file).ok();
        Some(name.trim().to_owned())
    }

    /// Takes a copy of a project folder from elsewhere in; that folder stays as it is. Gives the folder of the copy.
    pub fn adopt(&self, from: &Path) -> Result<PathBuf> {
        let name = from.file_name().map(|n| n.to_string_lossy().into_owned());
        self.adopt_as(from, &name.unwrap_or_default())
    }

    pub fn adopt_as(&self, from: &Path, name: &str) -> Result<PathBuf> {
        if !Project::is_project(from) {
            bail!("{} is not a project folder", from.display());
        }
        if self.name_of(from).is_some() {
            bail!("this project is in the list already");
        }
        // Nobody may write in it meanwhile.
        let _held = hold(from)?;
        let to = self.new_dir(name)?;
        self.copy_in(from, &to)?;
        Ok(to)
    }

    /// The copy has its final name only when it is complete.
    fn copy_in(&self, from: &Path, to: &Path) -> Result<()> {
        let temp = self.projects().join(format!(".adding-{}", now()));
        let copied = copy_tree(from, &temp).and_then(|()| {
            // Access that was given to one project does not come along to another one.
            users::forget_all(&temp)?;
            fs::remove_file(temp.join(".lock")).ok();
            take_name(&temp, to)?;
            Ok(fs::rename(&temp, to)?)
        });
        if copied.is_err() {
            fs::remove_dir_all(&temp).ok();
        }
        copied
    }

    /// Takes a project off the list. Its files go to `removed/`, from where they can be taken back by hand.
    pub fn remove(&self, name: &str) -> Result<PathBuf> {
        let dir = self.dir(name)?;
        let _held = hold(&dir)?;
        let removed = self.root.join("removed");
        fs::create_dir_all(&removed)?;
        let to = removed.join(format!("{name}-{}", now()));
        fs::rename(&dir, &to)?;
        // Or a new project of this name would get them.
        if self.backups(name).is_dir() {
            let beside = format!("{name}-{} backups", now());
            fs::rename(self.backups(name), removed.join(beside))?;
        }
        Ok(to)
    }

    /// Moves the projects of an earlier version here, once. Gives what to tell about it.
    pub fn migrate(&self, registry: &Path) -> Vec<String> {
        let Ok(bytes) = fs::read(registry) else {
            return vec![];
        };
        let Ok(mut old) = serde_json::from_slice::<Registry>(&bytes) else {
            return vec![format!("cannot read {}", registry.display())];
        };
        let mut said = vec![];
        let last = old.last.take();
        old.projects.retain(|from| {
            if !Project::is_project(from) {
                said.push(format!("{} is not there any more", from.display()));
                return false;
            }
            if self.name_of(from).is_some() {
                return false;
            }
            match self.move_in(from) {
                Ok((to, moved)) => {
                    if last.as_ref() == Some(from)
                        && let Some(name) = self.name_of(&to)
                    {
                        self.set_last(&name).ok();
                    }
                    let how = if moved { "moved" } else { "copied" };
                    said.push(format!("{how} {} to {}", from.display(), to.display()));
                    false
                }
                Err(e) => {
                    said.push(format!("{} stays where it is: {e:#}", from.display()));
                    true
                }
            }
        });
        let done = if old.projects.is_empty() {
            fs::remove_file(registry)
        } else {
            old.last = last;
            let bytes = serde_json::to_vec_pretty(&old).unwrap_or_default();
            fs::write(registry, bytes)
        };
        if let Err(e) = done {
            said.push(format!("cannot write {}: {e}", registry.display()));
        }
        said
    }

    /// Moves within one disk, which takes no time; between disks it copies and leaves the original. True when it moved.
    fn move_in(&self, from: &Path) -> Result<(PathBuf, bool)> {
        let _held = hold(from)?;
        let name = from.file_name().map(|n| n.to_string_lossy().into_owned());
        let to = self.new_dir(&name.unwrap_or_default())?;
        match fs::rename(from, &to) {
            Ok(()) => {
                take_name(&to, &to)?;
                Ok((to, true))
            }
            Err(e) if e.kind() == std::io::ErrorKind::CrossesDevices => {
                self.copy_in(from, &to)?;
                Ok((to, false))
            }
            Err(e) => Err(e.into()),
        }
    }
}

/// Gives the project in `dir` the name of the folder `of`.
fn take_name(dir: &Path, of: &Path) -> Result<()> {
    let mut settings = Project::settings_at(dir)?;
    settings.name = of
        .file_name()
        .context("no name")?
        .to_string_lossy()
        .into_owned();
    Project::write_settings_at(dir, &settings)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backup;
    use crate::model::World;
    use crate::store::PackWriter;

    struct Temp(PathBuf);

    impl Drop for Temp {
        fn drop(&mut self) {
            fs::remove_dir_all(&self.0).ok();
        }
    }

    fn temp(name: &str) -> Temp {
        let dir = std::env::temp_dir().join(format!("agentic-{name}-{}", std::process::id()));
        fs::remove_dir_all(&dir).ok();
        fs::create_dir_all(&dir).unwrap();
        Temp(dir)
    }

    fn project(dir: &Path) {
        fs::create_dir_all(dir.join("level")).unwrap();
        let pack = PackWriter::create(dir).unwrap();
        Project::create(dir, "other", "l", pack, &World::default()).unwrap();
    }

    #[test]
    fn the_domain_of_external_users_is_checked_and_kept() {
        let url = |typed: &str, https| Public::parse(typed, https).unwrap().url();
        let at = |u: &str| Some(u.to_owned());
        assert_eq!(
            url(" foo.bar.com ", true),
            at("https://foo.bar.com/remote/mcp")
        );
        assert_eq!(
            url("foo.bar.com:8080", false),
            at("http://foo.bar.com:8080/remote/mcp")
        );
        assert_eq!(
            url("http://foo.bar.com/", true),
            at("http://foo.bar.com/remote/mcp")
        );
        assert_eq!(
            url("https://a.b/remote/mcp", false),
            at("https://a.b/remote/mcp")
        );
        assert_eq!(url("", true), None);
        for wrong in [
            "a b", "a;rm", "a/b", "ftp://a", "-a.b", "a..b", "a:x", "a:0", "$(x).com",
        ] {
            assert!(Public::parse(wrong, true).is_err(), "{wrong}");
        }
        let t = temp("library-public");
        let library = Library::at(t.0.join("data"));
        assert_eq!(library.public(), Public::default());
        let chosen = Public::parse("foo.bar.com", false).unwrap();
        library.set_public(&chosen).unwrap();
        assert_eq!(library.public(), chosen);
    }

    #[test]
    fn a_name_cannot_leave_the_folder() {
        assert_eq!(clean("../../etc"), "_.._etc");
        assert_eq!(clean(" .hidden "), "hidden");
        assert_eq!(clean(""), "map");
        let t = temp("library-names");
        let library = Library::at(t.0.clone());
        assert!(library.dir("..").is_err());
        assert!(library.dir("a/b").is_err());
    }

    #[test]
    fn the_projects_of_before_move_in() {
        let t = temp("library-move");
        let library = Library::at(t.0.join("data"));
        let (a, b, gone) = (t.0.join("a"), t.0.join("x/a"), t.0.join("gone"));
        project(&a);
        project(&b);
        let registry = t.0.join("projects.json");
        let old = Registry {
            projects: vec![a.clone(), b.clone(), gone],
            last: Some(b.clone()),
        };
        fs::write(&registry, serde_json::to_vec(&old).unwrap()).unwrap();
        assert_eq!(library.migrate(&registry).len(), 3);
        assert_eq!(library.list(), ["a", "a 2"]);
        assert!(!a.exists() && !b.exists() && !registry.exists());
        let last = library.last().unwrap();
        assert_eq!(library.name_of(&last).as_deref(), Some("a 2"));
        assert_eq!(Project::settings_at(&last).unwrap().name, "a 2");
        assert!(library.migrate(&registry).is_empty());
    }

    #[test]
    fn a_folder_is_added_as_a_copy_without_its_users_and_can_be_removed() {
        let t = temp("library-add");
        let library = Library::at(t.0.join("data"));
        let from = t.0.join("mine");
        project(&from);
        users::add(&from, "alice").unwrap();
        let to = library.adopt(&from).unwrap();
        assert!(from.join("project.json").is_file(), "the original stays");
        assert!(users::list(&to).unwrap().is_empty());
        assert_eq!(library.list(), ["mine"]);
        assert!(library.adopt(&to).is_err(), "it is here already");
        let removed = library.remove("mine").unwrap();
        assert!(library.list().is_empty());
        assert!(removed.join("project.json").is_file());
    }

    #[test]
    fn a_backup_opens_as_a_project_and_leaves_with_its_own() {
        let t = temp("library-backup");
        let library = Library::at(t.0.join("data"));
        let from = t.0.join("mine");
        project(&from);
        let dir = library.adopt(&from).unwrap();
        let made = backup::make(&dir, &library.backups("mine")).unwrap();

        let copy = library.adopt_as(&made.dir, "mine from then").unwrap();
        Project::open(&copy).unwrap();
        assert_eq!(library.list(), ["mine", "mine from then"]);
        let again = backup::make(&dir, &library.backups("mine")).unwrap();
        assert_eq!(again.dir, made.dir, "restoring did not change the backup");

        library.remove("mine").unwrap();
        assert!(backup::list(&library.backups("mine")).is_empty());
    }
}
