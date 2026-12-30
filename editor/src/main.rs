// Without this Windows opens a terminal beside the window.
#![cfg_attr(windows, windows_subsystem = "windows")]

use std::path::Path;
use std::process::ExitCode;
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow};
use editor::{
    checkout, desktop, divide, hand_out, level,
    library,
    mcp,
    online,
    remote::{Access, Server},
    render::Role,
    sandbox,
    session::Session,
    store::{PackWriter, Project},
    stream, system, tile, ui, update,
};

const USAGE: &str = "\
Usage: groningen-map-editor [command]

Without a command it opens its window, which starts the MCP server for agents.
  --install                                add the app to the application menu, or update it
  --version                                which release this is
  update                                   install the latest release when it is newer. The window does that by itself
  export <project> <level folder> [--all-at-once]
                                           write the BeamNG level; a map too large to load at once loads by
                                           distance, unless --all-at-once (for tools that work on the level first)
  stream <level folder>                    split a level that was written --all-at-once, to load by distance
  store <project> <folder> <outlines>      divide a whole map into tiles and store them in a new folder, for the first time
                                           that it goes to the server. The project stays as it is. <outlines> holds the
                                           buildings as GeoJSON (*pand.geojson, RD New), so that no house is cut
  unpack <folder> <project folder>         make a project of all tiles in a folder of `store`, to look at
  send <folder>                            send a folder of `store` to the server, as the first version of its tiles or the next
                                           one of those that differ. The token of an admin is read from GME_TOKEN
  hand-out-ground                          give every tile its part of the ground in `base`, in a new version of that tile, and take it out of
                                           `base`. Leaves out tiles that somebody has claimed; do it again for those. The token of an
                                           admin is read from GME_TOKEN
  serve <project>|map [port]               the MCP server without a window; does not save by itself on exit. `map` is the one that the
                                           window opens; the first time GME_TOKEN gives the token for it.
                                           Stops after half an hour without requests, or 5 minutes when
                                           the program that started it is gone

<project> is a project folder, of this program or of Agentic BeamNG Maps. For tests: AGENTIC_VIDEO_MB limits the video memory, AGENTIC_PORT sets the port of
the window, GME_SERVER the address of the server and GME_RELEASES a stand-in for GitHub on this computer.";

fn main() -> ExitCode {
    editor::memory::limit_pools();
    system::look_for_terminal();
    #[cfg(windows)]
    system::wait_for_the_one_before();
    let args: Vec<String> = std::env::args().skip(1).collect();
    match run(&args.iter().map(String::as_str).collect::<Vec<_>>()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            desktop::tell(format!("{e:#}"));
            ExitCode::FAILURE
        }
    }
}

/// A panic in the window must not end the program while the renderer is drawing.
fn guarded(work: impl FnOnce() -> Result<()>) -> Result<()> {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(work))
        .unwrap_or_else(|_| Err(anyhow!("the program crashed; the lines above say where")))
}

/// Runs until the window is closed. A second copy ends here, before GPUI or the renderer touch the graphics card.
fn window(session: &Arc<Session>) -> Result<()> {
    let _only = session.library.only_window()?;
    update::keep_up(session.library.update());
    if !session.ended() {
        ui::run(session.clone());
    }
    Ok(())
}

/// Ends by itself, so that forgotten servers do not keep memory.
fn serve(session: &Arc<Session>, project: &str, port: Option<&&str>) -> Result<()> {
    const ALONE: Duration = Duration::from_secs(5 * 60);
    const LONGEST: Duration = Duration::from_secs(30 * 60);
    match project {
        "map" => {
            let token = std::env::var("GME_TOKEN").ok();
            let access = token.map(|t| Access::new(&library::server(), &t)).transpose()?;
            session.enter(access)?;
        }
        folder => session.open(Path::new(folder))?,
    }
    let port = port.map_or(Ok(mcp::PORT), |p| p.parse())?;
    let served = mcp::serve(session.clone(), port)?;
    println!("{}", served.address);
    system::alone();
    loop {
        std::thread::sleep(Duration::from_secs(5));
        let alone = system::alone();
        let quiet = session.quiet();
        if quiet > LONGEST || (alone && quiet > ALONE) {
            println!(
                "stopped, because nobody asked anything for {} minutes",
                quiet.as_secs() / 60
            );
            return Ok(());
        }
    }
}

fn store(project: &Path, folder: &Path, outlines: &Path, start: Instant) -> Result<()> {
    let say = |s: String| println!("{:5.1} s  {s}", start.elapsed().as_secs_f32());
    if folder.exists() && std::fs::read_dir(folder)?.next().is_some() {
        return Err(anyhow!("{} is not empty", folder.display()));
    }
    std::fs::create_dir_all(folder)?;
    let (_, before) = Project::open(project)?;
    let buildings = divide::Buildings::read(outlines)?;
    say(format!(
        "{} buildings stand across a border",
        buildings.len()
    ));
    let (world, done) = divide::divide(&before, folder, &buildings)?;
    say(format!("{done:?}"));
    let stored = tile::store(&world, &project.join("level"), folder, &say)?;
    let checked = folder.join("check");
    std::fs::create_dir_all(checked.join("level"))?;
    let again = tile::open_all(folder, &world.level, &checked);
    std::fs::remove_dir_all(&checked)?;
    let again = again?;
    say("read back".into());
    let mut wrong = divide::differences(&before, &again);
    wrong.extend(divide::lost(&world, &again)?);
    if again.objects.len() != world.objects.len() {
        let (a, b) = (world.objects.len(), again.objects.len());
        wrong.push(format!("{a} objects were stored and {b} came back"));
    }
    wrong.iter().for_each(|w| say(format!("DIFFERS {w}")));
    say(format!(
        "{} tiles in {} files, {:.0} MB",
        stored.tiles.len(),
        stored.files,
        stored.bytes as f64 / 1e6
    ));
    match wrong.len() {
        0 => Ok(()),
        n => Err(anyhow!("{n} things are not as they were")),
    }
}

fn run(args: &[&str]) -> Result<()> {
    let start = Instant::now();
    match args {
        [] => {
            let session = Session::start(Role::Window)?;
            desktop::end_when_asked(session.clone(), || ())?;
            let done = guarded(|| window(&session));
            desktop::end_anyway(&session)?;
            done.inspect_err(|e| desktop::notify(&format!("{e:#}")))?;
            if session.starts_again() {
                let e = desktop::restart();
                desktop::notify(&format!("{e:#}"));
                return Err(e);
            }
        }
        [sandbox::WORKER] => sandbox::worker()?,
        ["--install"] => println!("Installed {}", desktop::install()?.display()),
        ["--version"] => {
            // Or it would be left out of the program.
            std::hint::black_box(&update::MARK);
            println!("{}", update::VERSION.unwrap_or("built from source"));
        }
        ["update"] => {
            let folder = library::Library::standard().update();
            match update::look(&update::Source::standard()?, &folder, &|_| ())? {
                Some(v) => println!("{v} is installed, and is what starts the next time"),
                None => println!("{}", update::describe(&update::State::Newest)),
            }
        }
        ["export", project, out, rest @ ..] if matches!(rest, [] | ["--all-at-once"]) => {
            let (project, world) = Project::open(Path::new(project))?;
            let budget = rest.is_empty().then(stream::Budget::default);
            let out = Path::new(out);
            let done = level::export_with(&world, &project.dir, out, &world.level, budget)?;
            println!("{done:?} in {:.1} s", start.elapsed().as_secs_f32());
        }
        ["stream", folder] => {
            let say = |s: String| println!("{s}");
            let moved = stream::split(Path::new(folder), stream::Budget::default(), &say)?;
            match moved {
                0 => println!("The game can load all of it at once: nothing was changed"),
                n => println!("{n} objects now load by distance"),
            }
            println!("in {:.1} s", start.elapsed().as_secs_f32());
        }
        ["store", project, folder, outlines] => {
            store(Path::new(project), Path::new(folder), Path::new(outlines), start)?;
        }
        ["unpack", folder, project] => {
            let dir = Path::new(project);
            if dir.exists() && std::fs::read_dir(dir)?.next().is_some() {
                return Err(anyhow!("{project} is not empty"));
            }
            std::fs::create_dir_all(dir.join("level"))?;
            let world = tile::open_all(Path::new(folder), "groningen", dir)?;
            let pack = PackWriter::create(dir)?;
            Project::create(dir, "Groningen", &world.level, pack, &world)?;
            let took = start.elapsed().as_secs_f32();
            println!("{} objects in {took:.1} s", world.objects.len());
        }
        ["send", folder] => {
            let token = std::env::var("GME_TOKEN").context("GME_TOKEN is not set")?;
            let last = parking_lot::Mutex::new(String::new());
            let say = |s: String| {
                let mut last = last.lock();
                if *last != s {
                    println!("{:5.1} s  {s}", start.elapsed().as_secs_f32());
                    *last = s;
                }
            };
            let access = Access::new(&library::server(), &token)?;
            let done = checkout::send_all(Path::new(folder), access, "First version", &say)?;
            say(format!("{} tiles have a new version", done.len()));
        }
        ["hand-out-ground"] => {
            let token = std::env::var("GME_TOKEN").context("GME_TOKEN is not set")?;
            let library = library::Library::standard();
            let dir = std::env::temp_dir();
            let say = |s: String| println!("{:5.1} s  {s}", start.elapsed().as_secs_f32());
            let server = Server::new(Access::new(&library::server(), &token)?);
            let done = hand_out::hand_out(&server, &library.blobs(), &dir, &say)?;
            say(format!("{} tiles have a new version with their own ground", done.tiles.len()));
            if !done.left.is_empty() {
                say(format!("The ground of these is still in base, because somebody has them claimed: {}", online::names(&done.left)));
            }
        }
        ["serve", project, rest @ ..] => {
            let session = Session::start(Role::Server)?;
            desktop::end_when_asked(session.clone(), || std::process::exit(0))?;
            let done = guarded(|| serve(&session, project, rest.first()));
            desktop::end_anyway(&session)?;
            done?;
        }
        _ => println!("{USAGE}"),
    }
    Ok(())
}
