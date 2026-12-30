use std::fs::{File, OpenOptions};
use std::io;
use std::mem::size_of;
use std::os::windows::io::AsRawHandle as _;
use std::os::windows::process::CommandExt as _;
use std::path::Path;
use std::process::{Child, Command};
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, INVALID_HANDLE_VALUE, STILL_ACTIVE, TRUE};
use windows_sys::Win32::System::Console::{
    ATTACH_PARENT_PROCESS, AttachConsole, GetStdHandle, STD_OUTPUT_HANDLE, SetConsoleCtrlHandler,
};
use windows_sys::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS,
};
use windows_sys::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
    JOB_OBJECT_LIMIT_PROCESS_MEMORY, JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation,
    SetInformationJobObject,
};
use windows_sys::Win32::System::Threading::{
    GetCurrentProcess, GetExitCodeProcess, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, TerminateProcess,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{MB_ICONINFORMATION, MB_OK, MB_SETFOREGROUND, MessageBoxW};

/// Tells the next copy of the program that the one before is still ending.
pub const AFTER: &str = "GME_AFTER";

/// A new file in a folder of this person, which others cannot read by the rights of that folder.
pub fn create_private(path: &Path) -> io::Result<File> {
    OpenOptions::new().write(true).create_new(true).open(path)
}

/// Keeps a program that is started from showing a terminal, even for a moment.
pub fn without_terminal(command: &mut Command) -> &mut Command {
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    command.creation_flags(CREATE_NO_WINDOW)
}

/// Every file whose name says so may be run.
pub fn allow_to_run(_: &Path) -> io::Result<()> {
    Ok(())
}

pub fn is_running(pid: u32) -> bool {
    // Sound: the handle is checked, used and closed here.
    unsafe {
        let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if process.is_null() {
            return false;
        }
        let mut code = 0;
        let asked = GetExitCodeProcess(process, &mut code) != 0;
        CloseHandle(process);
        asked && code == STILL_ACTIVE as u32
    }
}

/// Every process: its number, that of its parent and its file name.
fn processes() -> Vec<(u32, u32, String)> {
    let mut all = vec![];
    // Sound: the structure says its own size, and the handle is closed at the end.
    unsafe {
        let list = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
        if list == INVALID_HANDLE_VALUE {
            return all;
        }
        let mut entry: PROCESSENTRY32W = std::mem::zeroed();
        entry.dwSize = size_of::<PROCESSENTRY32W>() as u32;
        let mut more = Process32FirstW(list, &mut entry);
        while more != 0 {
            let name = &entry.szExeFile;
            let end = name.iter().position(|c| *c == 0).unwrap_or(name.len());
            let name = String::from_utf16_lossy(&name[..end]);
            all.push((entry.th32ProcessID, entry.th32ParentProcessID, name));
            more = Process32NextW(list, &mut entry);
        }
        CloseHandle(list);
    }
    all
}

/// File names of the running programs.
pub fn programs() -> Vec<String> {
    processes().into_iter().map(|p| p.2).collect()
}

/// Whether the program that started this one is gone. Ask once at the start.
pub fn alone() -> bool {
    static PARENT: OnceLock<Option<u32>> = OnceLock::new();
    let parent = PARENT.get_or_init(|| {
        let me = std::process::id();
        processes().into_iter().find(|p| p.0 == me).map(|p| p.1)
    });
    parent.is_some_and(|p| !is_running(p))
}

/// Ends this process without the exit handlers of the graphics driver.
pub fn end_now() -> ! {
    // Sound: runs nothing of this program any more.
    unsafe { TerminateProcess(GetCurrentProcess(), 1) };
    std::process::abort()
}

/// This is a program with windows, so what it prints goes nowhere, unless it asks for the terminal it was started from.
/// Not when another program reads what it prints.
pub fn look_for_terminal() {
    // Sound: takes and gives nothing but a number, and it is fine when there is no terminal.
    unsafe {
        let out = GetStdHandle(STD_OUTPUT_HANDLE);
        if out.is_null() || out == INVALID_HANDLE_VALUE {
            AttachConsole(ATTACH_PARENT_PROCESS);
        }
    }
}

/// Starts another program and ends this one. Returns only when that fails.
pub fn replace_by(program: &Path) -> io::Error {
    // A process cannot become another program here, so the new one waits until this one has let the map and the port go.
    match Command::new(program).env(AFTER, std::process::id().to_string()).spawn() {
        Ok(_) => std::process::exit(0),
        Err(e) => e,
    }
}

/// When this process was started by `replace_by`: until the one before is gone.
pub fn wait_for_the_one_before() {
    let before = std::env::var(AFTER).ok().and_then(|p| p.parse().ok());
    let Some(before) = before else { return };
    for _ in 0..200 {
        if !is_running(before) {
            return;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().filter(|c| *c != 0).chain([0]).collect()
}

/// Waits until the person has read it.
pub fn notify(text: &str) -> io::Result<()> {
    let (text, title) = (wide(text), wide("Groningen Map Editor"));
    let kind = MB_OK | MB_ICONINFORMATION | MB_SETFOREGROUND;
    // Sound: both texts end with a zero and live until it returns.
    match unsafe { MessageBoxW(std::ptr::null_mut(), text.as_ptr(), title.as_ptr(), kind) } {
        0 => Err(io::Error::last_os_error()),
        _ => Ok(()),
    }
}

/// Holds a process within its limits for as long as it is kept, and ends it after that.
pub struct Leash(HANDLE);

impl Leash {
    pub fn on(child: &Child, memory: u64) -> io::Result<Self> {
        // Sound: the job is checked and closed by `drop`, and the structure is the one that this kind of information takes.
        unsafe {
            let job = CreateJobObjectW(std::ptr::null(), std::ptr::null());
            if job.is_null() {
                return Err(io::Error::last_os_error());
            }
            let leash = Self(job);
            let mut limits: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = std::mem::zeroed();
            limits.BasicLimitInformation.LimitFlags =
                JOB_OBJECT_LIMIT_PROCESS_MEMORY | JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            limits.ProcessMemoryLimit = memory as usize;
            let size = size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32;
            let set =
                SetInformationJobObject(job, JobObjectExtendedLimitInformation, (&raw const limits).cast(), size);
            if set == 0 || AssignProcessToJobObject(job, child.as_raw_handle()) == 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(leash)
        }
    }
}

impl Drop for Leash {
    fn drop(&mut self) {
        // Sound: made by `on` and closed only here.
        unsafe { CloseHandle(self.0) };
    }
}

/// Keeps a process that will be started from showing a console window. Its limits come with the [`Leash`].
pub fn confined(command: &mut Command, _: u64, _: u64) -> &mut Command {
    without_terminal(command)
}

type End = Box<dyn Fn() -> bool + Send>;
static END: Mutex<Option<End>> = Mutex::new(None);

/// Windows calls this in a thread of its own, and ends the process when it returns after the console was closed.
unsafe extern "system" fn note(_: u32) -> i32 {
    if let Ok(end) = END.lock()
        && let Some(end) = &*end
    {
        end();
    }
    TRUE
}

/// Runs `end` in a thread of its own each time somebody asks this process to end.
pub fn on_end(end: impl Fn() -> bool + Send + 'static) -> io::Result<()> {
    if let Ok(mut slot) = END.lock() {
        *slot = Some(Box::new(end));
    }
    // Sound: the function lives as long as the program.
    match unsafe { SetConsoleCtrlHandler(Some(note), TRUE) } {
        0 => Err(io::Error::last_os_error()),
        _ => Ok(()),
    }
}
