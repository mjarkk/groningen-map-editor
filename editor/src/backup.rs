//! Backups. A backup is a whole project folder in `backups/<project>/<when>/`, in which a file that did not change since the
//! backup before is that same file (a hard link), so that only what changed takes room. A changed file is a copy, which on
//! btrfs and APFS shares the unchanged blocks with the project.
//!
//! The newest one can be mirrored to a folder on another computer over SSH, once a day: one copy, for when this disk fails.

use std::fs::{self, File};
use std::io::{Read as _, Write as _};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, SystemTime};

use anyhow::{Context, Result, bail};

use crate::model::now;

/// While somebody works, the newest backup is not older than this.
pub const EVERY: Duration = Duration::from_secs(3600);
/// In the project: tells its backup on the other computer apart from that of another project of the same name.
const ID: &str = "backup-id";
const PARTIAL: &str = ".partial";

/// `2026-12-29_16-04-05` in the time of this computer.
pub(crate) fn stamp(secs: u64) -> String {
    let at = secs as libc::time_t;
    // Sound: a zeroed `tm` is a valid one, and both point to memory of this function.
    let t = unsafe {
        let mut t: libc::tm = std::mem::zeroed();
        libc::localtime_r(&at, &mut t);
        t
    };
    format!(
        "{:04}-{:02}-{:02}_{:02}-{:02}-{:02}",
        t.tm_year + 1900,
        t.tm_mon + 1,
        t.tm_mday,
        t.tm_hour,
        t.tm_min,
        t.tm_sec
    )
}

/// The backups in a folder, the newest first.
pub fn list(folder: &Path) -> Vec<PathBuf> {
    let entries = fs::read_dir(folder).into_iter().flatten().flatten();
    let mut all: Vec<PathBuf> = entries
        .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
        .filter(|e| !e.file_name().to_string_lossy().starts_with('.'))
        .map(|e| e.path())
        .collect();
    all.sort_by(|a, b| b.cmp(a));
    all
}

/// Since this backup was made.
pub fn age(backup: &Path) -> Duration {
    let made = fs::metadata(backup).and_then(|m| m.modified());
    made.ok()
        .and_then(|m| SystemTime::now().duration_since(m).ok())
        .unwrap_or_default()
}

/// Length and time of a file, which change whenever this program writes it.
fn print(file: &Path) -> Option<(u64, SystemTime)> {
    let meta = fs::metadata(file).ok()?;
    Some((meta.len(), meta.modified().ok()?))
}

/// Whether the project was saved since this backup.
pub fn changed(project: &Path, backup: &Path) -> bool {
    print(&project.join("state.bin")) != print(&backup.join("state.bin"))
}

fn id(project: &Path) -> Result<()> {
    let file = project.join(ID);
    if !file.is_file() {
        let mut random = [0; 16];
        File::open("/dev/urandom")?.read_exact(&mut random)?;
        let text: String = random.iter().map(|b| format!("{b:02x}")).collect();
        fs::write(file, text)?;
    }
    Ok(())
}

/// Which week a backup is of, Monday to Sunday.
fn week(name: &str) -> Option<i64> {
    let part = |at| name.get::<std::ops::Range<usize>>(at)?.parse::<i32>().ok();
    // Sound: a zeroed `tm` is a valid one, and it points to memory of this function.
    let secs = unsafe {
        let mut t: libc::tm = std::mem::zeroed();
        t.tm_year = part(0..4)? - 1900;
        t.tm_mon = part(5..7)? - 1;
        t.tm_mday = part(8..10)?;
        libc::timegm(&mut t)
    };
    // 1 January 1970 was a Thursday.
    Some(((secs as i64).div_euclid(86_400) + 3).div_euclid(7))
}

/// Which to keep of backups that are named after when they were made, the newest first. `ago` is what a backup of one
/// hour, four hours, twelve hours and a week ago is named. Younger than an hour, all stay. Older, the last one of each
/// hour stays, then of each two hours, of each day and of each week.
fn kept<'a>(names: impl Iterator<Item = &'a str>, ago: &[String; 4]) -> Vec<bool> {
    let mut last = None;
    let keep = |name: &'a str| {
        let older = ago.iter().take_while(|a| name < a.as_str()).count();
        let first = |to| name.get(..to).unwrap_or(name).to_owned();
        let stretch = match older {
            0 => return true,
            1 => first(13),
            2 => match name.get(11..13).and_then(|h| h.parse::<u32>().ok()) {
                Some(hour) => format!("{} {}", first(10), hour / 2),
                None => name.to_owned(),
            },
            3 => first(10),
            _ => week(name).map_or_else(|| name.to_owned(), |w| w.to_string()),
        };
        let this = Some((older, stretch));
        let newest_of_it = last != this;
        last = this;
        newest_of_it
    };
    names.map(keep).collect()
}

/// How many files of the project a backup has. Reading one (to open a copy of it) leaves a lock behind.
fn files(dir: &Path) -> usize {
    let entries = fs::read_dir(dir).into_iter().flatten().flatten();
    entries
        .filter(|e| e.file_name() != ".lock")
        .map(|e| match e.file_type().is_ok_and(|t| t.is_dir()) {
            true => files(&e.path()),
            false => 1,
        })
        .sum()
}

#[derive(Debug, Default)]
pub struct Made {
    pub dir: PathBuf,
    /// Files that changed, and their bytes.
    pub copied: usize,
    pub bytes: u64,
    /// Files shared with the backup before.
    pub shared: usize,
}

fn copy_changed(from: &Path, to: &Path, before: Option<&Path>, made: &mut Made) -> Result<()> {
    fs::create_dir(to)?;
    for entry in fs::read_dir(from)? {
        let entry = entry?;
        let name = entry.file_name();
        let text = name.to_string_lossy();
        // The lock, files that are only half written, and the tokens and traffic of external users, which nobody needs from a
        // backup: a project made from one starts without users.
        let of_users = text == "users.json" || text == "traffic.json";
        if text == ".lock" || of_users || text.ends_with(".tmp") {
            continue;
        }
        let (source, to) = (entry.path(), to.join(&name));
        let before = before.map(|b| b.join(&name));
        if entry.file_type()?.is_dir() {
            copy_changed(&source, &to, before.as_deref(), made)?;
            continue;
        }
        let now = print(&source).with_context(|| format!("cannot read {}", source.display()))?;
        if let Some(before) = before.filter(|b| print(b) == Some(now))
            // A disk without hard links gets a copy.
            && fs::hard_link(before, &to).is_ok()
        {
            made.shared += 1;
            continue;
        }
        fs::copy(&source, &to).with_context(|| format!("cannot copy {}", source.display()))?;
        File::options().write(true).open(&to)?.set_modified(now.1)?;
        made.copied += 1;
        made.bytes += now.0;
    }
    Ok(())
}

/// Makes a backup of the project folder in `folder`; when nothing changed since the newest one, that one is given.
/// Nothing may save the project meanwhile.
pub fn make(project: &Path, folder: &Path) -> Result<Made> {
    id(project)?;
    fs::create_dir_all(folder)?;
    let before = list(folder).into_iter().next();
    let partial = folder.join(PARTIAL);
    if partial.exists() {
        fs::remove_dir_all(&partial)?;
    }
    let mut made = Made::default();
    copy_changed(project, &partial, before.as_deref(), &mut made)?;
    if let Some(before) = before.filter(|b| made.copied == 0 && made.shared == files(b)) {
        fs::remove_dir_all(&partial)?;
        made.dir = before;
        return Ok(made);
    }
    let name = stamp(now());
    let numbered = (2..).map(|n| folder.join(format!("{name}-{n}")));
    let mut names = std::iter::once(folder.join(&name)).chain(numbered);
    made.dir = names.find(|n| !n.exists()).context("no free name")?;
    // It has its name only when it is complete.
    fs::rename(&partial, &made.dir)?;
    let all = list(folder);
    let names: Vec<_> = all
        .iter()
        .map(|d| d.file_name().unwrap_or_default().to_string_lossy())
        .collect();
    let ago = [1, 4, 12, 7 * 24].map(|hours| stamp(now().saturating_sub(hours * 3600)));
    for (old, keep) in all.iter().zip(kept(names.iter().map(|n| &**n), &ago)) {
        if !keep {
            fs::remove_dir_all(old)?;
        }
    }
    Ok(made)
}

/// `user@host:/folder`, as scp writes it.
#[derive(Clone, Debug, PartialEq)]
pub struct Destination {
    host: String,
    path: String,
}

impl std::str::FromStr for Destination {
    type Err = anyhow::Error;

    fn from_str(text: &str) -> Result<Self> {
        let wrong = || "give a folder on another computer, as user@server:/folder";
        let (host, path) = text.trim().split_once(':').with_context(wrong)?;
        // One that starts with `-` would be read as an option of ssh.
        let odd = |c: char| c.is_whitespace() || c.is_control() || "/'\"".contains(c);
        if host.is_empty() || host.starts_with('-') || host.contains(odd) {
            bail!(wrong());
        }
        // Without `~/` the folder is below the home folder all the same.
        let path = path.strip_prefix("~/").unwrap_or(path);
        let path = path.trim_end_matches('/');
        if ["", "~", "."].contains(&path) || path.contains(char::is_control) {
            bail!("name a folder there for the backups, not the root or the home folder itself");
        }
        Ok(Self {
            host: host.into(),
            path: path.into(),
        })
    }
}

impl std::fmt::Display for Destination {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        write!(f, "{}:{}", self.host, self.path)
    }
}

/// For the shell on the other computer.
fn quoted(text: &str) -> String {
    format!("'{}'", text.replace('\'', r"'\''"))
}

/// The command that reaches other computers. It must never ask anything: nobody would see the question.
pub fn ssh() -> Vec<String> {
    let own = std::env::var("AGENTIC_SSH").ok();
    let usual = "ssh -o BatchMode=yes -o ConnectTimeout=15 -o ServerAliveInterval=15";
    let words = own.as_deref().unwrap_or(usual).split_whitespace();
    words.map(str::to_owned).collect()
}

/// Runs to the end, unless `running` is stopped. Gives what it printed.
fn run(mut command: Command, input: &str, running: &AtomicU32) -> Result<String> {
    let program = command.get_program().to_string_lossy().into_owned();
    let mut child = command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .with_context(|| format!("cannot start {program}"))?;
    running.store(child.id(), Ordering::SeqCst);
    if let Some(mut to) = child.stdin.take() {
        // It may be gone already; what it said tells why.
        to.write_all(input.as_bytes()).ok();
    }
    let done = child.wait_with_output();
    running.store(0, Ordering::SeqCst);
    let done = done?;
    if !done.status.success() {
        let said = String::from_utf8_lossy(&done.stderr);
        let last: Vec<&str> = said.lines().rev().take(3).collect();
        let last: Vec<&str> = last.into_iter().rev().collect();
        bail!("{program} failed ({}): {}", done.status, last.join(" "));
    }
    Ok(String::from_utf8_lossy(&done.stdout).into_owned())
}

/// Stops what `send` runs at the moment.
pub fn stop(running: &AtomicU32) {
    let id = running.swap(0, Ordering::SeqCst);
    if id > 0 {
        // Sound: a plain call; the process is a child of this one that was not waited for.
        unsafe { libc::kill(id as libc::pid_t, libc::SIGTERM) };
    }
}

/// Puts a copy of `backup` in `to`/`name`, in the place of the one that was there. Only what differs goes over the network,
/// and the old copy stays whole until the new one is complete. Needs rsync on both sides.
pub fn send(
    backup: &Path,
    name: &str,
    to: &Destination,
    ssh: &[String],
    running: &AtomicU32,
) -> Result<()> {
    let id = fs::read_to_string(backup.join(ID)).context("this backup has no id")?;
    let shell = |script: String| {
        let mut command = Command::new(ssh.first().context("no ssh command")?);
        // Whatever the login shell there is, `sh` reads the script.
        command.args(&ssh[1..]).arg(&to.host).arg("sh -s");
        run(command, &script, running)
    };
    let (path, own) = (quoted(&to.path), quoted(&format!("./{name}")));
    let (new, old) = (
        quoted(&format!("./.{name}.new")),
        quoted(&format!("./.{name}.old")),
    );
    let there = shell(format!(
        "set -e\nmkdir -p -- {path}\ncd -- {path}\n\
         if [ -f {own}/{ID} ]; then cat -- {own}/{ID}; elif [ -e {own} ]; then echo something else; fi\n"
    ))?;
    if !there.is_empty() && there.trim() != id.trim() {
        bail!(
            "{to}/{name} there is not a backup of this project; move it away, so that it is not overwritten"
        );
    }
    let mut command = Command::new("rsync");
    command
        // `-s`: the other side takes the names as they are, spaces and all.
        .args(["-a", "-s", "--delete"])
        .arg(format!("--link-dest=../{name}"))
        .arg("-e")
        .arg(ssh.join(" "))
        .arg(format!("{}/", backup.display()))
        .arg(format!("{}:{}/.{name}.new/", to.host, to.path));
    run(command, "", running)?;
    shell(format!(
        "set -e\ncd -- {path}\nrm -rf -- {old}\n\
         if [ -e {own} ]; then mv -- {own} {old}; fi\nmv -- {new} {own}\nrm -rf -- {old}\n"
    ))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _};

    struct Temp(PathBuf);

    impl Drop for Temp {
        fn drop(&mut self) {
            fs::remove_dir_all(&self.0).ok();
        }
    }

    fn temp(name: &str) -> Temp {
        let dir = std::env::temp_dir().join(format!("agentic-{name}-{}", std::process::id()));
        fs::remove_dir_all(&dir).ok();
        fs::create_dir_all(dir.join("project/level")).unwrap();
        fs::write(dir.join("project/state.bin"), "one").unwrap();
        fs::write(dir.join("project/level/a.png"), "picture").unwrap();
        fs::write(dir.join("project/.lock"), "").unwrap();
        fs::write(dir.join("project/users.json"), "secret").unwrap();
        Temp(dir)
    }

    fn inode(file: PathBuf) -> u64 {
        fs::metadata(file).unwrap().ino()
    }

    #[test]
    fn only_changed_files_are_stored_again() {
        let t = temp("backup");
        let (project, folder) = (t.0.join("project"), t.0.join("backups"));
        let first = make(&project, &folder).unwrap();
        assert_eq!((first.copied, first.shared), (3, 0), "two files and the id");
        assert!(!first.dir.join(".lock").exists());
        assert!(!first.dir.join("users.json").exists(), "no tokens");
        assert!(!changed(&project, &first.dir));

        fs::write(project.join("state.bin"), "two!").unwrap();
        assert!(changed(&project, &first.dir));
        let second = make(&project, &folder).unwrap();
        assert_eq!((second.copied, second.shared, second.bytes), (1, 2, 4));
        assert_eq!(list(&folder), [second.dir.clone(), first.dir.clone()]);
        let of = |dir: &Path, f: &str| inode(dir.join(f));
        assert_eq!(
            of(&first.dir, "level/a.png"),
            of(&second.dir, "level/a.png")
        );
        assert_ne!(of(&first.dir, "state.bin"), of(&second.dir, "state.bin"));
        assert_ne!(of(&project, "level/a.png"), of(&first.dir, "level/a.png"));
        assert_eq!(fs::read(first.dir.join("state.bin")).unwrap(), b"one");

        assert_eq!(make(&project, &folder).unwrap().dir, second.dir);
        assert_eq!(list(&folder).len(), 2, "nothing changed");
        fs::remove_file(project.join("level/a.png")).unwrap();
        assert_ne!(make(&project, &folder).unwrap().dir, second.dir);
    }

    #[test]
    fn old_backups_thin_out_to_one_a_week() {
        // As at 2026-12-29 18:30, a Tuesday.
        let ago = [
            "2026-12-29_17-30-00",
            "2026-12-29_14-30-00",
            "2026-12-29_06-30-00",
            "2026-12-22_18-30-00",
        ]
        .map(String::from);
        let names = [
            // Younger than an hour: all stay.
            "2026-12-29_18-20-00",
            "2026-12-29_18-10-00",
            // One an hour.
            "2026-12-29_17-10-00",
            "2026-12-29_17-00-00",
            "2026-12-29_16-40-00",
            // One each two hours.
            "2026-12-29_13-00-00",
            "2026-12-29_12-00-00",
            "2026-12-29_11-00-00",
            // One a day.
            "2026-12-29_05-00-00",
            "2026-12-29_03-00-00",
            "2026-12-28_20-00-00",
            "2026-12-28_09-00-00",
            // One a week: Monday 14 to Sunday 20, and the week before.
            "2026-12-20_12-00-00",
            "2026-12-14_12-00-00",
            "2026-12-13_12-00-00",
            "2025-01-01_12-00-00",
        ];
        let keep = kept(names.into_iter(), &ago);
        let gone: Vec<&str> = names
            .iter()
            .zip(keep)
            .filter_map(|(n, keep)| (!keep).then_some(&n[8..16]))
            .collect();
        assert_eq!(
            gone,
            ["29_17-00", "29_12-00", "29_03-00", "28_09-00", "14_12-00"]
        );
    }

    /// Thinning again and again, as it happens, leaves what thinning once would.
    #[test]
    fn a_month_of_hourly_backups_leaves_few_and_no_holes() {
        let start = 1_795_000_000;
        let mut names: Vec<String> = Vec::new();
        for hour in 0..30 * 24 {
            let now = start + hour * 3600;
            names.insert(0, stamp(now));
            let ago = [1, 4, 12, 7 * 24].map(|h| stamp(now - h * 3600));
            let keep = kept(names.iter().map(String::as_str), &ago);
            let mut keep = keep.into_iter();
            names.retain(|_| keep.next().unwrap());
        }
        // Some 4 of the last hours, 4 of two hours, 7 days and 4 weeks.
        assert!((16..=24).contains(&names.len()), "{names:?}");
        let oldest = names.last().unwrap();
        assert!(*oldest < stamp(start + 7 * 24 * 3600), "{oldest}");
    }

    #[test]
    fn a_destination_is_a_folder_on_another_computer() {
        let ok = |t: &str| t.parse::<Destination>().unwrap().to_string();
        assert_eq!(ok(" me@host:/srv/maps/ "), "me@host:/srv/maps");
        assert_eq!(ok("host:~/my maps"), "host:my maps");
        for wrong in [
            "/srv/maps",
            "host:",
            "host:/",
            "host:~",
            "-oProxyCommand=x:/a",
            "a b:/x",
            ":/x",
        ] {
            assert!(wrong.parse::<Destination>().is_err(), "{wrong}");
        }
    }

    /// With a stand-in for ssh that runs everything on this computer.
    #[test]
    fn the_other_computer_keeps_one_copy_and_only_of_this_project() {
        if Command::new("rsync").arg("--version").output().is_err() {
            return;
        }
        let t = temp("backup send");
        let ssh = t.0.join("ssh.sh");
        fs::write(&ssh, "#!/bin/sh\nshift\nexec sh -c \"$*\"\n").unwrap();
        fs::set_permissions(&ssh, fs::Permissions::from_mode(0o755)).unwrap();
        // The temporary folder has a space in its name; the command to reach the other side may not.
        let link = std::env::temp_dir().join(format!("agentic-ssh-{}", std::process::id()));
        fs::remove_file(&link).ok();
        std::os::unix::fs::symlink(&ssh, &link).unwrap();
        let ssh = vec![link.to_string_lossy().into_owned()];
        let (project, folder) = (t.0.join("project"), t.0.join("backups"));
        let there = t.0.join("o'there");
        let to: Destination = format!("host:{}", there.display()).parse().unwrap();
        let running = AtomicU32::new(0);
        let name = "my map";
        let go = |backup: &Path| send(backup, name, &to, &ssh, &running);

        let first = make(&project, &folder).unwrap();
        go(&first.dir).unwrap();
        let kept = there.join(name);
        let picture = inode(kept.join("level/a.png"));
        fs::write(project.join("state.bin"), "two!").unwrap();
        fs::remove_file(project.join("level/a.png")).unwrap();
        fs::write(project.join("level/b.png"), "other").unwrap();
        go(&make(&project, &folder).unwrap().dir).unwrap();
        assert_eq!(fs::read(kept.join("state.bin")).unwrap(), b"two!");
        assert!(kept.join("level/b.png").exists() && !kept.join("level/a.png").exists());
        let names: Vec<_> = fs::read_dir(&there)
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(names, [name], "one copy and nothing else");
        // What did not change was not sent again.
        fs::write(project.join("state.bin"), "three").unwrap();
        let unchanged = inode(kept.join("level/b.png"));
        go(&make(&project, &folder).unwrap().dir).unwrap();
        assert_eq!(inode(kept.join("level/b.png")), unchanged);
        assert_ne!(unchanged, picture);

        fs::write(kept.join(ID), "another project").unwrap();
        let refused = go(&first.dir).err().unwrap().to_string();
        assert!(
            refused.contains("is not a backup of this project"),
            "{refused}"
        );
        assert_eq!(fs::read(kept.join("state.bin")).unwrap(), b"three");
        fs::remove_file(link).ok();
    }
}
