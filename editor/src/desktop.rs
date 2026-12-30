use std::fs;
use std::io::{Read as _, Write as _};
use std::os::fd::{AsRawFd as _, IntoRawFd as _};
use std::os::unix::process::CommandExt as _;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicI32, Ordering};
use std::sync::{Arc, mpsc};
use std::time::Duration;

use anyhow::{Context as _, Result, anyhow, bail};

use crate::render::Role;
use crate::session::Session;

pub const APP_ID: &str = "app.groningenmap.Editor";
#[cfg(not(target_os = "macos"))]
const ICON: &str = include_str!("../assets/icon.svg");
#[cfg(target_os = "macos")]
const ICON: &[u8] = include_bytes!("../assets/icon.icns");

fn home() -> Result<PathBuf> {
    let home = std::env::var_os("HOME").context("HOME is not set")?;
    Ok(PathBuf::from(home))
}

#[cfg(not(target_os = "macos"))]
fn program() -> Result<PathBuf> {
    Ok(home()?.join(".local/bin/groningen-map-editor"))
}

#[cfg(target_os = "macos")]
pub fn bundle() -> Result<PathBuf> {
    Ok(home()?.join("Applications/Groningen Map Editor.app"))
}

#[cfg(target_os = "macos")]
fn program() -> Result<PathBuf> {
    Ok(bundle()?.join("Contents/MacOS/groningen-map-editor"))
}

/// Copies the program to its place for this user and puts it in the application menu, on macOS in ~/Applications.
pub fn install() -> Result<PathBuf> {
    let program = program()?;
    let current = std::env::current_exe()?;
    if current != program {
        // A running program cannot be overwritten, but it can be replaced.
        let temp = program.with_extension("new");
        fs::create_dir_all(program.parent().context("no folder to install to")?)?;
        fs::copy(&current, &temp)
            .and_then(|_| fs::rename(&temp, &program))
            .with_context(|| format!("cannot write {}", program.display()))?;
    }
    add_to_menu(&program)?;
    Ok(program)
}

fn write(path: &Path, content: &[u8]) -> Result<()> {
    path.parent()
        .map_or(Ok(()), fs::create_dir_all)
        .and_then(|()| fs::write(path, content))
        .with_context(|| format!("cannot write {}", path.display()))
}

#[cfg(target_os = "macos")]
fn add_to_menu(_: &Path) -> Result<()> {
    // Without LSAppNapIsDisabled macOS slows the server for agents down while the window is out of sight.
    let info = format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>CFBundleIdentifier</key><string>{APP_ID}</string>
    <key>CFBundleName</key><string>Groningen Map Editor</string>
    <key>CFBundleExecutable</key><string>groningen-map-editor</string>
    <key>CFBundleIconFile</key><string>icon</string>
    <key>CFBundlePackageType</key><string>APPL</string>
    <key>CFBundleShortVersionString</key><string>{version}</string>
    <key>CFBundleVersion</key><string>{version}</string>
    <key>LSApplicationCategoryType</key><string>public.app-category.developer-tools</string>
    <key>LSAppNapIsDisabled</key><true/>
    <key>NSHighResolutionCapable</key><true/>
</dict>
</plist>
"#,
        version = env!("CARGO_PKG_VERSION")
    );
    let contents = bundle()?.join("Contents");
    write(&contents.join("Resources/icon.icns"), ICON)?;
    write(&contents.join("Info.plist"), info.as_bytes())
}

#[cfg(not(target_os = "macos"))]
fn add_to_menu(program: &Path) -> Result<()> {
    let data = match std::env::var_os("XDG_DATA_HOME") {
        Some(dir) if !dir.is_empty() => PathBuf::from(dir),
        _ => home()?.join(".local/share"),
    };
    let program = program.display();
    let entry = format!(
        "[Desktop Entry]\n\
         Type=Application\n\
         Name=Groningen Map Editor\n\
         Comment=Look around in a BeamNG map while agents work on it\n\
         TryExec={program}\n\
         Exec=\"{program}\"\n\
         Icon={APP_ID}\n\
         Categories=Development;\n\
         Keywords=beamng;map;groningen;agents;claude;mcp;\n\
         StartupWMClass={APP_ID}\n"
    );
    let icon = data.join(format!("icons/hicolor/scalable/apps/{APP_ID}.svg"));
    let launcher = data.join(format!("applications/{APP_ID}.desktop"));
    write(&icon, ICON.as_bytes())?;
    write(&launcher, entry.as_bytes())
}

/// Whether `install` replaced the file this process was started from.
#[cfg(target_os = "macos")]
pub fn replaced() -> bool {
    use std::os::unix::fs::MetadataExt as _;
    use std::sync::OnceLock;
    // The window asks from its start on, so the first answer is about the file that runs.
    static STARTED: OnceLock<Option<(PathBuf, u64)>> = OnceLock::new();
    let file = |p: &Path| fs::metadata(p).ok().map(|m| m.ino());
    let started = STARTED.get_or_init(|| {
        let path = std::env::current_exe().ok()?;
        let id = file(&path)?;
        Some((path, id))
    });
    let Some((path, id)) = started else {
        return false;
    };
    file(path) != Some(*id) && program().is_ok_and(|p| p.is_file())
}

/// Whether `install` replaced the file this process was started from.
#[cfg(not(target_os = "macos"))]
pub fn replaced() -> bool {
    let running = fs::read_link("/proc/self/exe").unwrap_or_default();
    running.to_string_lossy().ends_with(" (deleted)") && program().is_ok_and(|p| p.is_file())
}

pub fn installed() -> Result<PathBuf> {
    let program = program()?;
    if !program.is_file() {
        bail!("{} is not there", program.display());
    }
    Ok(program)
}

/// Becomes the installed version, which frees the port and the project on the way. Returns only when that fails.
/// All other threads stop at once, so nothing may use the graphics card any more, GPUI neither.
pub fn restart() -> anyhow::Error {
    match installed() {
        Ok(p) => anyhow!(Command::new(&p).exec()).context(format!("cannot start {}", p.display())),
        Err(e) => e,
    }
}

/// `eprintln` panics when the terminal is gone, which is just when this is needed.
pub fn tell(text: impl std::fmt::Display) {
    writeln!(std::io::stderr(), "{text}").ok();
}

/// For what the user must know while there is no window: started from the menu, nobody sees stderr.
pub fn notify(text: &str) {
    #[cfg(target_os = "macos")]
    let mut command = {
        let mut c = Command::new("osascript");
        c.args(["-e", "on run texts"]);
        c.args([
            "-e",
            "display notification (item 1 of texts) with title \"Groningen Map Editor\"",
        ]);
        c.args(["-e", "end run", "--", text]);
        c
    };
    #[cfg(not(target_os = "macos"))]
    let mut command = {
        let mut c = Command::new("notify-send");
        c.args(["--app-name=Groningen Map Editor", "--icon", APP_ID]);
        c.args(["Groningen Map Editor", text]);
        c
    };
    if let Err(e) = command.status() {
        tell(format!("cannot show a notification: {e}"));
    }
}

/// More than any picture takes. On Linux a server draws on the processor: slow, and no danger to the graphics card.
fn patience(role: Role) -> Duration {
    Duration::from_secs(match role {
        Role::Window => 20,
        Role::Server => 50,
    })
}
const HANGS: &str = "the drawing did not end in time; left without the driver's exit handlers";

/// Ends the process without the exit handlers of the graphics driver, which crash while another thread is still in the driver.
fn leave_now(why: &str) -> ! {
    tell(why);
    // Sound: runs nothing of this program any more.
    unsafe { libc::_exit(1) }
}

/// Leaves at once when it is not dropped in time.
pub struct Deadline(mpsc::Sender<()>);

impl Deadline {
    pub fn new(time: Duration, why: &'static str) -> Self {
        let (stop, stopped) = mpsc::channel();
        std::thread::spawn(move || {
            if stopped.recv_timeout(time) == Err(mpsc::RecvTimeoutError::Timeout) {
                leave_now(why);
            }
        });
        Self(stop)
    }

    pub fn keep(self) {
        std::mem::forget(self.0);
    }
}

/// The one way out: every end of the program goes through here before anything else is taken down. With a window GPUI ends after
/// this, because `Session::ended` says so. An error means that the work could not be saved and the program goes on.
pub fn end(session: &Session) -> Result<()> {
    let limit = Deadline::new(
        Duration::from_secs(60),
        "saving and ending took over a minute; left without waiting any longer",
    );
    if !session.end(patience(session.role))? {
        leave_now(HANGS);
    }
    drop(limit);
    Deadline::new(
        Duration::from_secs(10),
        "the drawing ended, but the rest of the program did not; left without waiting any longer",
    )
    .keep();
    Ok(())
}

/// For when there is no window to go on with: ends also when saving fails.
pub fn end_anyway(session: &Session) -> Result<()> {
    let done = end(session);
    if done.is_err() && !session.renderer.close(patience(session.role)) {
        leave_now(HANGS);
    }
    done
}

const SIGNALS: [libc::c_int; 3] = [libc::SIGTERM, libc::SIGINT, libc::SIGHUP];
static SIGNALLED: AtomicI32 = AtomicI32::new(-1);

extern "C" fn note(_: libc::c_int) {
    // Sound: only `write`, which a signal handler may use, and errno is put back.
    unsafe {
        #[cfg(target_os = "macos")]
        let errno = libc::__error();
        #[cfg(not(target_os = "macos"))]
        let errno = libc::__errno_location();
        let before = *errno;
        libc::write(SIGNALLED.load(Ordering::Relaxed), [1u8].as_ptr().cast(), 1);
        *errno = before;
    }
}

/// From here on a signal ends the program in order instead of in the middle of a picture. More signals change nothing.
pub fn end_on_signals(session: Arc<Session>, then: fn()) -> Result<()> {
    let (mut signals, to) = std::io::pipe()?;
    // Sound: plain calls with a valid descriptor and a zeroed, then filled in, sigaction.
    unsafe {
        libc::fcntl(to.as_raw_fd(), libc::F_SETFL, libc::O_NONBLOCK);
        SIGNALLED.store(to.into_raw_fd(), Ordering::Relaxed);
        for signal in SIGNALS {
            let mut old: libc::sigaction = std::mem::zeroed();
            libc::sigaction(signal, std::ptr::null(), &mut old);
            // Started with `nohup` or in the background of a script: that one is meant to be ignored.
            if signal != libc::SIGTERM && old.sa_sigaction == libc::SIG_IGN {
                continue;
            }
            let mut new: libc::sigaction = std::mem::zeroed();
            new.sa_sigaction = note as extern "C" fn(libc::c_int) as usize;
            new.sa_flags = libc::SA_RESTART;
            if libc::sigaction(signal, &new, std::ptr::null_mut()) != 0 {
                return Err(std::io::Error::last_os_error().into());
            }
        }
    }
    std::thread::Builder::new()
        .name("signals".into())
        .spawn(move || {
            while signals.read_exact(&mut [0]).is_ok() {
                match end(&session) {
                    Ok(()) => return then(),
                    Err(e) => tell(format!("{e:#}")),
                }
            }
        })?;
    Ok(())
}
