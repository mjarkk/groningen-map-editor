//! Installing, restarting and ending the program.

use std::fs;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock, mpsc};
use std::time::{Duration, SystemTime};

use anyhow::{Context as _, Result, anyhow, bail};

#[cfg(not(windows))]
use crate::library::home;
use crate::render::Role;
use crate::session::Session;
use crate::system;

pub const APP_ID: &str = "app.groningenmap.Editor";

#[cfg(target_os = "macos")]
pub fn bundle() -> Result<PathBuf> {
    Ok(home().context("HOME is not set")?.join("Applications/Groningen Map Editor.app"))
}

/// Where this person has the program.
fn program() -> Result<PathBuf> {
    #[cfg(target_os = "macos")]
    return Ok(bundle()?.join("Contents/MacOS/groningen-map-editor"));
    #[cfg(windows)]
    return Ok(PathBuf::from(std::env::var_os("LOCALAPPDATA").context("LOCALAPPDATA is not set")?)
        .join(r"Programs\Groningen Map Editor\groningen-map-editor.exe"));
    #[cfg(not(any(target_os = "macos", windows)))]
    Ok(home().context("HOME is not set")?.join(".local/bin/groningen-map-editor"))
}

/// Copies the program to its place for this person and puts it in the application menu, on macOS in ~/Applications.
pub fn install() -> Result<PathBuf> {
    let program = program()?;
    let current = std::env::current_exe()?;
    if current != program {
        // A running program cannot be overwritten, but it can be replaced.
        let temp = program.with_extension("new");
        fs::create_dir_all(program.parent().context("no folder to install to")?)?;
        fs::copy(&current, &temp)
            .and_then(|_| if cfg!(windows) { put_aside(&program) } else { Ok(()) })
            .and_then(|()| fs::rename(&temp, &program))
            .with_context(|| format!("cannot write {}", program.display()))?;
    }
    add_to_menu(&program)?;
    Ok(program)
}

/// Windows does not replace a program that runs, but lets it have another name.
fn put_aside(program: &Path) -> std::io::Result<()> {
    let folder = program.parent().into_iter().flat_map(fs::read_dir).flatten().flatten();
    for old in folder.map(|e| e.path()).filter(|p| p.extension().is_some_and(|e| e == "old")) {
        // Those that still run stay until the next time.
        fs::remove_file(old).ok();
    }
    match program.exists() {
        true => fs::rename(program, program.with_extension(format!("{}.old", crate::model::now()))),
        false => Ok(()),
    }
}

#[cfg(not(windows))]
fn write(path: &Path, content: &[u8]) -> Result<()> {
    path.parent()
        .map_or(Ok(()), fs::create_dir_all)
        .and_then(|()| fs::write(path, content))
        .with_context(|| format!("cannot write {}", path.display()))
}

#[cfg(target_os = "macos")]
fn add_to_menu(_: &Path) -> Result<()> {
    const ICON: &[u8] = include_bytes!("../assets/icon.icns");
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
        version = crate::update::version()
    );
    let contents = bundle()?.join("Contents");
    write(&contents.join("Resources/icon.icns"), ICON)?;
    write(&contents.join("Info.plist"), info.as_bytes())
}

/// A shortcut in the start menu. Only Windows itself can write one, and PowerShell is there on every computer.
#[cfg(windows)]
fn add_to_menu(program: &Path) -> Result<()> {
    const SCRIPT: &str = "$s = (New-Object -ComObject WScript.Shell).CreateShortcut($env:GME_LINK); \
        $s.TargetPath = $env:GME_PROGRAM; $s.WorkingDirectory = $env:USERPROFILE; $s.Save()";
    let menu = PathBuf::from(std::env::var_os("APPDATA").context("APPDATA is not set")?);
    let link = menu.join(r"Microsoft\Windows\Start Menu\Programs\Groningen Map Editor.lnk");
    let mut shell = std::process::Command::new("powershell");
    shell.args(["-NoProfile", "-NonInteractive", "-Command", SCRIPT]);
    system::without_terminal(&mut shell);
    let done = shell.env("GME_LINK", &link).env("GME_PROGRAM", program).status()?;
    if !done.success() {
        bail!("cannot write {}", link.display());
    }
    Ok(())
}

#[cfg(not(any(target_os = "macos", windows)))]
fn add_to_menu(program: &Path) -> Result<()> {
    const ICON: &str = include_str!("../assets/icon.svg");
    let data = match std::env::var_os("XDG_DATA_HOME") {
        Some(dir) if !dir.is_empty() => PathBuf::from(dir),
        _ => home().context("HOME is not set")?.join(".local/share"),
    };
    let program = program.display();
    let entry = format!(
        "[Desktop Entry]\n\
         Type=Application\n\
         Name=Groningen Map Editor\n\
         Comment=Look around in the map of Groningen while agents work on it\n\
         TryExec={program}\n\
         Exec=\"{program}\"\n\
         Icon={APP_ID}\n\
         Categories=Development;\n\
         Keywords=map;groningen;agents;claude;mcp;\n\
         StartupWMClass={APP_ID}\n"
    );
    let icon = data.join(format!("icons/hicolor/scalable/apps/{APP_ID}.svg"));
    let launcher = data.join(format!("applications/{APP_ID}.desktop"));
    write(&icon, ICON.as_bytes())?;
    write(&launcher, entry.as_bytes())
}

/// Whether `install` replaced the file this process was started from. The window asks from its start on, so the first answer is about the
/// file that runs.
pub fn replaced() -> bool {
    /// Path, length and time of the last change.
    type Stamp = (PathBuf, u64, Option<SystemTime>);
    static STARTED: OnceLock<Option<Stamp>> = OnceLock::new();
    let stamp = |path: PathBuf| {
        let m = fs::metadata(&path).ok()?;
        Some((path, m.len(), m.modified().ok()))
    };
    let started = STARTED.get_or_init(|| stamp(std::env::current_exe().ok()?));
    let now = started.as_ref().and_then(|(path, ..)| stamp(path.clone()));
    now.is_some() && now != *started && program().is_ok_and(|p| p.is_file())
}

pub fn installed() -> Result<PathBuf> {
    let program = program()?;
    if !program.is_file() {
        bail!("{} is not there", program.display());
    }
    Ok(program)
}

/// Becomes the installed version, which frees the port and the map on the way. Returns only when that fails.
/// All other threads stop at once, so nothing may use the graphics card any more, GPUI neither.
pub fn restart() -> anyhow::Error {
    match installed() {
        Ok(p) => anyhow!(system::replace_by(&p)).context(format!("cannot start {}", p.display())),
        Err(e) => e,
    }
}

/// `eprintln` panics when the terminal is gone, which is just when this is needed.
pub fn tell(text: impl std::fmt::Display) {
    writeln!(std::io::stderr(), "{text}").ok();
}

/// For what the person must know while there is no window: started from the menu, nobody sees stderr.
pub fn notify(text: &str) {
    if let Err(e) = system::notify(text) {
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
    system::end_now()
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

/// From here on being asked to end (Ctrl+C, a signal, logging out) ends the program in order instead of in the middle of a picture.
pub fn end_when_asked(session: Arc<Session>, then: fn()) -> Result<()> {
    system::on_end(move || match end(&session) {
        Ok(()) => {
            then();
            true
        }
        Err(e) => {
            tell(format!("{e:#}"));
            false
        }
    })?;
    Ok(())
}
