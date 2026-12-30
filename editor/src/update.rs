//! Keeps the program up to date. The window looks for a newer release on GitHub and installs it, the way `--install` does. The program that
//! runs is left alone: only the person restarts, when it suits their agents.

use std::fs::{self, File};
use std::io::{self, Read, Write as _};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::str::FromStr;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use parking_lot::Mutex;
use serde::Deserialize;
use sha2::{Digest as _, Sha256};

use crate::desktop;
use crate::remote::is_near;
use crate::system;

/// `GME_VERSION` during the build, such as `0.2.0`: from the environment, or else from `.cargo/config.toml`. Without any the program stays as it is.
pub const VERSION: Option<&str> = match option_env!("GME_VERSION") {
    Some(v) if !v.is_empty() => Some(v),
    _ => None,
};

/// `GME_VERSION=0.2.0;` for `release/package.sh`, which looks for it in programs that do not run on the computer where they are packed. The version
/// alone says nothing: such numbers are also in the paths of other crates.
pub static MARK: [u8; 48] = {
    let (name, version) = (b"GME_VERSION=", match VERSION { Some(v) => v.as_bytes(), None => b"" });
    let mut mark = [b';'; 48];
    let mut i = 0;
    while i < name.len() + version.len() {
        mark[i] = if i < name.len() { name[i] } else { version[i - name.len()] };
        i += 1;
    }
    mark
};

pub fn version() -> &'static str {
    VERSION.unwrap_or(env!("CARGO_PKG_VERSION"))
}

const EVERY: Duration = Duration::from_secs(6 * 60 * 60);
/// After something went wrong: mostly there is no network yet.
const AGAIN: Duration = Duration::from_secs(20 * 60);
const LARGEST_ANSWER: u64 = 4 << 20;
const LARGEST_PACKAGE: u64 = 400 << 20;
const LARGEST_PROGRAM: u64 = 800 << 20;

/// The program in a package. Nothing else is taken out.
const INSIDE: &str = if cfg!(target_os = "macos") {
    "Groningen Map Editor.app/Contents/MacOS/groningen-map-editor"
} else if cfg!(windows) {
    "groningen-map-editor.exe"
} else {
    "groningen-map-editor"
};

/// A test build (`0.2.0-test.7`) comes before the release that it is a test for.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Version {
    numbers: [u32; 3],
    whole: bool,
}

impl FromStr for Version {
    type Err = anyhow::Error;

    fn from_str(text: &str) -> Result<Self> {
        let (numbers, rest) = text.split_once('-').map_or((text, None), |(n, r)| (n, Some(r)));
        let plain = |n: &str| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit());
        let read: Option<Vec<u32>> =
            numbers.split('.').map(|n| n.parse().ok().filter(|_| plain(n))).collect();
        match read.and_then(|n| n.try_into().ok()) {
            Some(numbers) => Ok(Self { numbers, whole: rest.is_none() }),
            None => bail!("{text:?} is no version"),
        }
    }
}

impl std::fmt::Display for Version {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let [a, b, c] = self.numbers;
        write!(f, "{a}.{b}.{c}{}", if self.whole { "" } else { "-test" })
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub enum State {
    #[default]
    Unknown,
    Newest,
    /// How many percent of it are here.
    Fetching(Version, u8),
    /// Installed: it is what the next start gives.
    Ready(Version),
    Failed(String),
}

static STATE: Mutex<State> = Mutex::new(State::Unknown);

pub fn state() -> State {
    STATE.lock().clone()
}

/// What to tell about it on the Config page.
pub fn describe(state: &State) -> String {
    let Some(mine) = VERSION else {
        return "Built from source, so it does not update itself".into();
    };
    let more = match state {
        State::Unknown => "looking for a newer one".into(),
        State::Newest => "this is the newest one".into(),
        State::Fetching(v, percent) => format!("downloading {v}, {percent}%"),
        State::Ready(v) => format!("{v} is installed and starts with the next restart"),
        State::Failed(why) => format!("cannot get a newer one now: {why}"),
    };
    format!("Version {mine}; {more}")
}

/// Where releases are looked for.
pub struct Source {
    latest: String,
    /// The packages of all releases are below this.
    packages: String,
    /// Not on this computer, so only encrypted.
    far: bool,
}

impl Source {
    /// GitHub, or for tests a stand-in on this computer.
    pub fn standard() -> Result<Self> {
        let Ok(test) = std::env::var("GME_RELEASES") else {
            return Ok(Self {
                latest: "https://api.github.com/repos/mjarkk/groningen-map-editor/releases/latest".into(),
                packages: "https://github.com/mjarkk/groningen-map-editor/releases/download/".into(),
                far: true,
            });
        };
        if !is_near(&test) {
            bail!("GME_RELEASES is for tests, and names a server on this computer");
        }
        Ok(Self { latest: format!("{test}/latest"), packages: format!("{test}/"), far: false })
    }

    /// The version to compare with. In a test a program from source is older than all.
    fn mine(&self) -> Option<Version> {
        let oldest = Version { numbers: [0; 3], whole: false };
        VERSION.and_then(|v| v.parse().ok()).or((!self.far).then_some(oldest))
    }
}

#[derive(Deserialize)]
struct Release {
    tag_name: String,
    #[serde(default)]
    draft: bool,
    #[serde(default)]
    prerelease: bool,
    #[serde(default)]
    assets: Vec<Package>,
}

#[derive(Clone, Debug, Deserialize)]
struct Package {
    name: String,
    size: u64,
    /// `sha256:<hex>`
    digest: Option<String>,
    browser_download_url: String,
}

impl Release {
    fn version(&self) -> Option<Version> {
        let v: Version = self.tag_name.strip_prefix('v')?.parse().ok()?;
        (v.whole && !self.draft && !self.prerelease).then_some(v)
    }

    /// The names are given by `release/package.sh`.
    fn package(&self, version: Version, system: &str, arch: &str) -> Result<&Package> {
        let name = format!("groningen-map-editor-{version}-{system}-{arch}.zip");
        let found = self.assets.iter().find(|p| p.name == name);
        found.with_context(|| format!("release {version} has no package for {system} on {arch}"))
    }
}

fn agent(source: &Source) -> ureq::Agent {
    let config = ureq::Agent::config_builder()
        .http_status_as_error(false)
        .https_only(source.far)
        .timeout_connect(Some(Duration::from_secs(15)))
        .timeout_recv_response(Some(Duration::from_secs(60)))
        .timeout_recv_body(Some(Duration::from_secs(60 * 60)))
        // Nothing about who asks.
        .user_agent("groningen-map-editor");
    config.build().into()
}

/// None when there is no release yet.
fn latest(agent: &ureq::Agent, source: &Source) -> Result<Option<Release>> {
    let ask = agent.get(&source.latest).header("accept", "application/vnd.github+json");
    let mut answer = ask.call().context("GitHub does not answer")?;
    match answer.status().as_u16() {
        404 => return Ok(None),
        200 => {}
        other => bail!("GitHub answers with {other}"),
    }
    let text = answer.body_mut().with_config().limit(LARGEST_ANSWER).read_to_vec()?;
    Ok(Some(serde_json::from_slice(&text).context("GitHub gave another answer than expected")?))
}

/// Writes the package to `to`, and refuses it unless it is exactly what GitHub says that it is.
fn fetch(agent: &ureq::Agent, source: &Source, package: &Package, to: &Path, seen: &dyn Fn(u8)) -> Result<()> {
    let Package { name, size, digest, browser_download_url: url } = package;
    let digest = digest.as_deref().and_then(|d| d.strip_prefix("sha256:"));
    let digest = digest.with_context(|| format!("GitHub gives no SHA-256 of {name}"))?;
    if !url.starts_with(&source.packages) {
        bail!("{name} is in another place than the releases");
    }
    if *size > LARGEST_PACKAGE {
        bail!("{name} is too large");
    }
    let mut answer = agent.get(url).call().with_context(|| format!("cannot download {name}"))?;
    if answer.status() != 200 {
        bail!("cannot download {name}: {}", answer.status());
    }
    // One byte more shows that it is longer than it should be.
    let mut from = answer.body_mut().with_config().limit(size + 1).reader();
    let (mut file, mut hash) = (File::create(to)?, Sha256::new());
    let (mut done, mut told, mut part) = (0, 0, vec![0; 1 << 16]);
    loop {
        let n = from.read(&mut part).with_context(|| format!("the download of {name} broke off"))?;
        if n == 0 {
            break;
        }
        hash.update(&part[..n]);
        file.write_all(&part[..n])?;
        done += n as u64;
        let percent = (done.min(*size) * 100 / (*size).max(1)) as u8;
        if percent != told {
            told = percent;
            seen(percent);
        }
    }
    let found: String = hash.finalize().iter().map(|b| format!("{b:02x}")).collect();
    if done != *size || !found.eq_ignore_ascii_case(digest) {
        bail!("{name} did not arrive as it was published; it was thrown away");
    }
    Ok(())
}

/// Takes only the program out of the package. No name in the package decides where anything is written.
fn unpack(package: &Path, to: &Path) -> Result<()> {
    let mut all = zip::ZipArchive::new(File::open(package)?).context("the package cannot be read")?;
    let program = all.by_name(INSIDE).context("the program is not in the package")?;
    if !program.is_file() || program.size() > LARGEST_PROGRAM {
        bail!("the program in the package is no program");
    }
    let mut file = File::create(to)?;
    // The size in front may be a lie.
    let written = io::copy(&mut program.take(LARGEST_PROGRAM + 1), &mut file)?;
    if written > LARGEST_PROGRAM {
        bail!("the program in the package is too large");
    }
    drop(file);
    Ok(system::allow_to_run(to)?)
}

/// What a program answers. One that was just written cannot always be started at once: another thread that starts something holds it.
fn ask(program: &Path, what: &str) -> Result<String> {
    let mut tries = 0;
    let done = loop {
        let mut command = Command::new(program);
        match command.arg(what).stdin(Stdio::null()).output() {
            Err(e) if e.kind() == io::ErrorKind::ExecutableFileBusy && tries < 20 => {
                tries += 1;
                std::thread::sleep(Duration::from_millis(100));
            }
            other => break other.with_context(|| format!("cannot start {}", program.display()))?,
        }
    };
    if !done.status.success() {
        bail!("{} {what} failed: {}", program.display(), String::from_utf8_lossy(&done.stderr).trim());
    }
    Ok(String::from_utf8_lossy(&done.stdout).trim().to_owned())
}

/// Also when this one was started from another place than where it is installed.
fn installed() -> Option<Version> {
    ask(&desktop::installed().ok()?, "--version").ok()?.parse().ok()
}

/// Installs the latest release when it is newer than this program. Gives the version that a restart would bring.
pub fn look(source: &Source, folder: &Path, say: &dyn Fn(State)) -> Result<Option<Version>> {
    let Some(mine) = source.mine() else { return Ok(None) };
    let agent = agent(source);
    let Some(release) = latest(&agent, source)? else { return Ok(None) };
    let Some(new) = release.version().filter(|v| *v > mine) else { return Ok(None) };
    if let Some(there) = installed().filter(|v| *v >= new) {
        return Ok(Some(there));
    }
    let package = release.package(new, std::env::consts::OS, std::env::consts::ARCH)?;
    say(State::Fetching(new, 0));
    fs::remove_dir_all(folder).ok();
    fs::create_dir_all(folder)?;
    let done = install(&agent, source, package, folder, &|percent| say(State::Fetching(new, percent)));
    fs::remove_dir_all(folder).ok();
    done.map(|()| Some(new))
}

fn install(agent: &ureq::Agent, source: &Source, package: &Package, folder: &Path, seen: &dyn Fn(u8)) -> Result<()> {
    let (packed, program) = (folder.join("package.zip"), folder.join(Path::new(INSIDE).file_name().unwrap_or_default()));
    fetch(agent, source, package, &packed, seen)?;
    unpack(&packed, &program)?;
    // The new one knows best what belongs to it.
    ask(&program, "--install").map(|_| ())
}

/// Looks now and then, for as long as the program runs. `folder` is for what is being downloaded.
pub fn keep_up(folder: PathBuf) {
    let work = move || {
        loop {
            let before = state();
            let done = Source::standard().and_then(|source| {
                source.mine().map(|_| look(&source, &folder, &|s| *STATE.lock() = s)).transpose()
            });
            let (state, pause) = match done {
                Ok(None) => return,
                Ok(Some(Some(v))) => (State::Ready(v), EVERY),
                Ok(Some(None)) => (State::Newest, EVERY),
                // What is installed stays installed.
                Err(_) if matches!(before, State::Ready(_)) => (before, AGAIN),
                Err(e) => (State::Failed(format!("{e:#}")), AGAIN),
            };
            *STATE.lock() = state;
            std::thread::sleep(pause);
        }
    };
    // Without it the program works as well.
    std::thread::Builder::new().name("update".into()).spawn(work).ok();
}

#[cfg(test)]
mod tests {
    use super::*;
    use zip::write::SimpleFileOptions;

    fn version(text: &str) -> Version {
        text.parse().unwrap()
    }

    #[test]
    fn versions_are_compared_by_number() {
        let order = ["0.0.1", "0.1.0-test.7", "0.1.0", "0.1.9", "0.1.10-test.1", "0.1.10", "0.2.0", "1.0.0"];
        assert!(order.windows(2).all(|w| version(w[0]) < version(w[1])));
        assert_eq!(version("0.1.10").to_string(), "0.1.10");
        for bad in ["", "1", "1.2", "1.2.3.4", "v1.2.3", "1.2.x", "1..3", "+1.2.3", "1.2.99999999999"] {
            assert!(bad.parse::<Version>().is_err(), "{bad}");
        }
    }

    fn release(tag: &str, more: &str) -> Release {
        let package = |system: &str| {
            format!(r#"{{"name": "groningen-map-editor-0.2.0-{system}.zip", "size": 1, "browser_download_url": "https://x/{system}"}}"#)
        };
        let all = ["linux-x86_64", "windows-x86_64", "macos-aarch64"].map(package).join(",");
        serde_json::from_str(&format!(r#"{{"tag_name": "{tag}", "assets": [{all}]{more}, "id": 7}}"#)).unwrap()
    }

    #[test]
    fn only_whole_releases_count() {
        assert_eq!(release("v0.2.0", "").version(), Some(version("0.2.0")));
        for (tag, more) in [
            ("0.2.0", ""),
            ("v0.2.0-test.3", ""),
            ("nightly", ""),
            ("v0.2.0", r#", "draft": true"#),
            ("v0.2.0", r#", "prerelease": true"#),
        ] {
            assert_eq!(release(tag, more).version(), None, "{tag}{more}");
        }
    }

    #[test]
    fn each_system_gets_its_own_package() {
        let (r, v) = (release("v0.2.0", ""), version("0.2.0"));
        let url = |system, arch| r.package(v, system, arch).map(|p| p.browser_download_url.clone());
        assert_eq!(url("linux", "x86_64").unwrap(), "https://x/linux-x86_64");
        assert_eq!(url("macos", "aarch64").unwrap(), "https://x/macos-aarch64");
        // Nothing is made for these, so they are offered nothing.
        assert!(url("linux", "aarch64").is_err() && url("macos", "x86_64").is_err());
        assert!(r.package(version("0.3.0"), "linux", "x86_64").is_err());
    }

    fn folder(name: &str) -> PathBuf {
        let folder = std::env::temp_dir().join(format!("gme-update-{name}-{}", std::process::id()));
        fs::remove_dir_all(&folder).ok();
        fs::create_dir_all(&folder).unwrap();
        folder
    }

    #[test]
    fn a_package_writes_nothing_but_the_program() {
        let top = folder("unpack");
        let (package, out) = (top.join("package.zip"), top.join("in"));
        fs::create_dir(&out).unwrap();
        let plain = SimpleFileOptions::default();
        let make = |with_program: bool| {
            let mut zip = zip::ZipWriter::new(File::create(&package).unwrap());
            for odd in ["../outside", "/tmp/gme-update-absolute", "a/../../outside", "C:\\outside", "..\\outside"] {
                zip.start_file(odd, plain).unwrap();
                zip.write_all(b"bad").unwrap();
            }
            if with_program {
                zip.start_file(INSIDE, plain).unwrap();
                zip.write_all(b"good").unwrap();
            } else {
                zip.add_symlink(INSIDE, "/etc/passwd", plain).unwrap();
            }
            zip.finish().unwrap();
        };
        make(true);
        unpack(&package, &out.join("program")).unwrap();
        assert_eq!(fs::read(out.join("program")).unwrap(), b"good");
        assert_eq!((fs::read_dir(&out).unwrap().count(), fs::read_dir(&top).unwrap().count()), (1, 2));
        make(false);
        assert!(unpack(&package, &out.join("link")).is_err());
        assert!(!Path::new("/tmp/gme-update-absolute").exists());
        fs::remove_dir_all(top).unwrap();
    }

    #[test]
    fn nothing_is_asked_of_another_computer_in_a_test() {
        for (url, near) in [
            ("http://127.0.0.1:1234", true),
            ("http://localhost:1234", true),
            ("http://127.0.0.1.example.com", false),
            ("http://localhost@example.com", false),
            ("https://example.com", false),
        ] {
            assert_eq!(is_near(url), near, "{url}");
        }
    }
}
