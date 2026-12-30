//! Runs a `shape` script in a second copy of this program. A script may come from a stranger, and Lua's own limits do
//! not reach far enough: a C function such as `string.find` can run for hours without returning to Lua, and what the
//! drawing functions build is not counted as the script's memory. A process can be ended and has a memory of its own.

use std::{
    io::{BufRead, BufReader, Read, Write},
    os::unix::process::CommandExt,
    path::{Path, PathBuf},
    process::{ChildStdin, ChildStdout, Command, Stdio},
    rc::Rc,
    sync::mpsc::{self, RecvTimeoutError},
    time::Duration,
};

use anyhow::{Context, Result, bail};
use glam::Vec3;
use serde::{Deserialize, Serialize};

use crate::build::{self, LONGEST_SCRIPT, MOST_DRAWN, Mesh, TOO_LONG, Triangle};

/// Argument with which the program starts as the one that runs a script.
pub const WORKER: &str = "run-script";
/// Address space of that process.
const MOST_MEMORY: u64 = 4 << 30;
const DIED: &str = "the script needed more memory than it may have, or crashed what ran it";

#[derive(Serialize, Deserialize)]
struct Job {
    script: String,
    params: serde_json::Value,
    origin: [f32; 3],
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Said {
    /// Asks for the height of the ground below a point.
    Ground([f32; 3]),
    Error(String),
    /// Detail number, material and number of triangles of each part; the triangles follow as bytes.
    Done(Vec<(i32, String, usize)>),
}

/// The running program, also when a newer one has been installed over its file.
pub fn myself() -> Result<PathBuf> {
    match cfg!(target_os = "linux") {
        true => Ok("/proc/self/exe".into()),
        false => Ok(std::env::current_exe()?),
    }
}

/// Keeps the process from taking the computer with it.
fn limit() -> std::io::Result<()> {
    let set = |what, most| {
        let limit = libc::rlimit {
            rlim_cur: most,
            rlim_max: most,
        };
        // macOS refuses some of these; then only the time limit holds.
        unsafe { libc::setrlimit(what, &limit) };
    };
    set(libc::RLIMIT_AS, MOST_MEMORY);
    set(libc::RLIMIT_CPU, 2 * LONGEST_SCRIPT.as_secs());
    set(libc::RLIMIT_CORE, 0);
    #[cfg(target_os = "linux")]
    unsafe {
        libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL);
    }
    Ok(())
}

/// Draws the script in a process of its own, which `program` is started as. `ground` is asked here.
pub fn draw(
    program: &Path,
    script: &str,
    params: &serde_json::Value,
    origin: Vec3,
    ground: &dyn Fn(Vec3) -> Option<f32>,
) -> Result<Mesh> {
    let mut command = Command::new(program);
    command
        .arg(WORKER)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    // Only system calls, which may be made between fork and exec.
    unsafe { command.pre_exec(limit) };
    let mut child = command.spawn().context("cannot start the script")?;
    let stdin = child.stdin.take().context("no pipe to the script")?;
    let stdout = child.stdout.take().context("no pipe from the script")?;
    let job = Job {
        script: script.to_owned(),
        params: params.clone(),
        origin: origin.into(),
    };
    let (done, waits) = mpsc::channel::<()>();
    let pid = child.id() as libc::pid_t;
    let watch = std::thread::spawn(move || {
        let late = waits.recv_timeout(LONGEST_SCRIPT + Duration::from_secs(2))
            == Err(RecvTimeoutError::Timeout);
        if late {
            // Not yet waited for, so the number is still this child's.
            unsafe { libc::kill(pid, libc::SIGKILL) };
        }
        late
    });
    let drawn = listen(&job, stdin, BufReader::new(stdout), ground);
    if drawn.is_err() {
        child.kill().ok();
    }
    drop(done);
    let late = watch.join().unwrap_or(false);
    child.wait()?;
    match drawn {
        _ if late => bail!(TOO_LONG),
        Ok(Ok(mesh)) => Ok(mesh),
        Ok(Err(said)) => bail!(said),
        Err(_) => bail!(DIED),
    }
}

/// The outer error: the process ended or said nonsense. The inner one: what the script did wrong.
fn listen(
    job: &Job,
    mut to: ChildStdin,
    mut from: BufReader<ChildStdout>,
    ground: &dyn Fn(Vec3) -> Option<f32>,
) -> Result<Result<Mesh, String>> {
    writeln!(to, "{}", serde_json::to_string(job)?)?;
    loop {
        let mut line = String::new();
        from.read_line(&mut line)?;
        match serde_json::from_str(&line)? {
            Said::Ground(at) => writeln!(to, "{}", serde_json::to_string(&ground(at.into()))?)?,
            Said::Error(e) => return Ok(Err(e)),
            Said::Done(parts) => {
                let count = parts.iter().try_fold(0usize, |sum, p| sum.checked_add(p.2));
                if count.is_none_or(|n| n > MOST_DRAWN) {
                    bail!("too many triangles");
                }
                let mut mesh = Mesh::default();
                for (detail, material, n) in parts {
                    let mut triangles: Vec<Triangle> = vec![bytemuck::Zeroable::zeroed(); n];
                    from.read_exact(bytemuck::cast_slice_mut(&mut triangles))?;
                    mesh.triangles.insert((detail, material), triangles);
                }
                return Ok(Ok(mesh));
            }
        }
    }
}

/// The other side: the job comes on stdin and the drawing goes to stdout.
pub fn worker() -> Result<()> {
    // Short of memory, the system should end this process and nothing else.
    if cfg!(target_os = "linux") {
        std::fs::write("/proc/self/oom_score_adj", "1000").ok();
    }
    let mut line = String::new();
    std::io::stdin().read_line(&mut line)?;
    let job: Job = serde_json::from_str(&line)?;
    let ground = Rc::new(|at: Vec3| -> Result<Option<f32>> {
        say(&Said::Ground(at.into()))?;
        let mut answer = String::new();
        std::io::stdin().read_line(&mut answer)?;
        Ok(serde_json::from_str(&answer)?)
    });
    match build::draw(&job.script, &job.params, job.origin.into(), ground) {
        Ok(mesh) => {
            let parts = mesh.triangles.iter();
            let parts = parts.map(|((d, m), t)| (*d, m.clone(), t.len())).collect();
            say(&Said::Done(parts))?;
            let mut out = std::io::stdout().lock();
            for triangles in mesh.triangles.values() {
                out.write_all(bytemuck::cast_slice(triangles))?;
            }
            out.flush()?;
        }
        Err(e) => say(&Said::Error(e.to_string()))?,
    }
    Ok(())
}

fn say(what: &Said) -> Result<()> {
    let mut out = std::io::stdout().lock();
    writeln!(out, "{}", serde_json::to_string(what)?)?;
    Ok(out.flush()?)
}
