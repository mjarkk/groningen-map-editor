use std::fs::{File, OpenOptions};
use std::io::{self, Read as _};
use std::os::fd::{AsRawFd as _, IntoRawFd as _};
use std::os::unix::fs::{OpenOptionsExt as _, PermissionsExt};
use std::os::unix::process::CommandExt as _;
use std::path::Path;
use std::process::{Child, Command};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicI32, Ordering};

/// A new file that only this person can read.
pub fn create_private(path: &Path) -> io::Result<File> {
    OpenOptions::new().write(true).create_new(true).mode(0o600).open(path)
}

pub fn allow_to_run(program: &Path) -> io::Result<()> {
    std::fs::set_permissions(program, PermissionsExt::from_mode(0o755))
}

pub fn is_running(pid: u32) -> bool {
    let Ok(pid) = libc::pid_t::try_from(pid) else { return false };
    // Sound: signal 0 is never sent, it only asks whether the process is there.
    let there = unsafe { libc::kill(pid, 0) } == 0;
    there || io::Error::last_os_error().raw_os_error() != Some(libc::ESRCH)
}

/// Whether the program that started this one is gone. Ask once at the start.
pub fn alone() -> bool {
    static PARENT: OnceLock<u32> = OnceLock::new();
    let now = std::os::unix::process::parent_id();
    *PARENT.get_or_init(|| now) != now
}

/// Ends this process without the exit handlers of the graphics driver.
pub fn end_now() -> ! {
    // Sound: runs nothing of this program any more.
    unsafe { libc::_exit(1) }
}

/// Only on Windows a program has to ask for the terminal it was started from.
pub fn look_for_terminal() {}

/// Becomes another program. Returns only when that fails.
pub fn replace_by(program: &Path) -> io::Error {
    Command::new(program).exec()
}

const NAME: &str = "Groningen Map Editor";

#[cfg(target_os = "macos")]
pub fn notify(text: &str) -> io::Result<()> {
    let script = format!("display notification (item 1 of texts) with title \"{NAME}\"");
    let mut c = Command::new("osascript");
    c.args(["-e", "on run texts", "-e", &script, "-e", "end run", "--", text]);
    c.status().map(|_| ())
}

#[cfg(not(target_os = "macos"))]
pub fn notify(text: &str) -> io::Result<()> {
    let mut c = Command::new("notify-send");
    c.args([&format!("--app-name={NAME}"), "--icon", crate::desktop::APP_ID, NAME, text]);
    c.status().map(|_| ())
}

/// Holds a process within its limits for as long as it is kept.
pub struct Leash;

impl Leash {
    /// Here the limits are set before the process starts.
    pub fn on(_: &Child, _: u64) -> io::Result<Self> {
        Ok(Self)
    }
}

/// Keeps a process that will be started from taking the computer with it.
pub fn confined(command: &mut Command, memory: u64, seconds: u64) -> &mut Command {
    let limit = move || {
        let set = |what, most| {
            let limit = libc::rlimit { rlim_cur: most, rlim_max: most };
            // macOS refuses some of these; then only the time limit holds.
            unsafe { libc::setrlimit(what, &limit) };
        };
        set(libc::RLIMIT_AS, memory);
        set(libc::RLIMIT_CPU, seconds);
        set(libc::RLIMIT_CORE, 0);
        #[cfg(target_os = "linux")]
        unsafe {
            libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL);
        }
        Ok(())
    };
    // Sound: only system calls, which may be made between fork and exec.
    unsafe { command.pre_exec(limit) }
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

/// Runs `end` in a thread of its own each time somebody asks this process to end, until it gives true.
pub fn on_end(end: impl Fn() -> bool + Send + 'static) -> io::Result<()> {
    let (mut signals, to) = io::pipe()?;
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
                return Err(io::Error::last_os_error());
            }
        }
    }
    let wait = move || while signals.read_exact(&mut [0]).is_ok() && !end() {};
    std::thread::Builder::new().name("signals".into()).spawn(wait)?;
    Ok(())
}
