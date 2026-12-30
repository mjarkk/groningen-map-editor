use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow};
use editor::{
    checkout, desktop, divide, level,
    library::{self, Library},
    mcp,
    remote::Access,
    render::Role,
    sandbox,
    session::Session,
    store::{PackWriter, Project},
    stream, tile, ui,
};

const USAGE: &str = "\
Usage: groningen-map-editor [command]

Without a command, asks which project to open; its window starts the MCP servers for agents. Projects are made there.
  --install                                add the app to the application menu, or update it
  export <project> <level folder> [--all-at-once]
                                           write the BeamNG level; a map too large to load at once loads by
                                           distance, unless --all-at-once (for tools that work on the level first)
  stream <level folder>                    split a level that was written --all-at-once, to load by distance
  store <project> <folder> <outlines>      divide a whole map into tiles and store them in a new folder, for the first time
                                           that it goes to the server. The project stays as it is. <outlines> holds the
                                           buildings as GeoJSON (*pand.geojson, RD New), so that no house is cut
  unpack <folder> <project folder>         make a project of all tiles in a folder of `store`, to look at
  send <folder> <server>                   send a folder of `store` to the server, as the first version of its tiles or the next
                                           one of those that differ. The token of an admin is read from GME_TOKEN
  serve <project> [port]                   MCP servers without a window; does not save by itself on exit.
                                           Stops after half an hour without requests, or 5 minutes when
                                           the program that started it is gone

<project> is the name of a project, or a project folder. AGENTIC_VIDEO_MB in the environment limits the video memory, AGENTIC_PORT sets the port of the window; both for tests.";

fn main() -> ExitCode {
    editor::memory::limit_pools();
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
    // Projects of an earlier version move to where this one keeps them.
    for said in session.library.migrate(&library::old_registry()) {
        desktop::tell(&said);
        session.say(said);
    }
    let _only = session.library.only_window()?;
    let reopen = session.library.take_reopen();
    if !session.ended() {
        ui::run(session.clone(), reopen);
    }
    Ok(())
}

/// A project folder, or else the project of that name.
fn project_dir(library: &Library, given: &str) -> Result<PathBuf> {
    match Project::is_project(Path::new(given)) {
        true => Ok(given.into()),
        false => library.dir(given),
    }
}

/// Ends by itself, so that forgotten servers do not keep memory.
fn serve(session: &Arc<Session>, project: &str, port: Option<&&str>) -> Result<()> {
    const ALONE: Duration = Duration::from_secs(5 * 60);
    const LONGEST: Duration = Duration::from_secs(30 * 60);
    session.open(&project_dir(&session.library, project)?)?;
    let port = port.map_or(Ok(mcp::PORT), |p| p.parse())?;
    let servers = mcp::serve(session.clone(), port)?;
    let at = &servers.addresses;
    println!("{}", at.admin);
    if let Ok(remote) = &at.remote {
        println!("{remote}");
    }
    let parent = std::os::unix::process::parent_id();
    loop {
        std::thread::sleep(Duration::from_secs(5));
        let alone = std::os::unix::process::parent_id() != parent;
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
            desktop::end_on_signals(session.clone(), || ())?;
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
        ["export", project, out, rest @ ..] if matches!(rest, [] | ["--all-at-once"]) => {
            let dir = project_dir(&Library::standard(), project)?;
            let (project, world) = Project::open(&dir)?;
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
            let dir = project_dir(&Library::standard(), project)?;
            store(&dir, Path::new(folder), Path::new(outlines), start)?;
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
        ["send", folder, server] => {
            let token = std::env::var("GME_TOKEN").context("GME_TOKEN is not set")?;
            let say = |s: String| println!("{:5.1} s  {s}", start.elapsed().as_secs_f32());
            let access = Access::new(server, &token)?;
            let done = checkout::send_all(Path::new(folder), access, "First version", &say)?;
            say(format!("{} tiles have a new version", done.len()));
        }
        ["serve", project, rest @ ..] => {
            let session = Session::start(Role::Server)?;
            desktop::end_on_signals(session.clone(), || std::process::exit(0))?;
            let done = guarded(|| serve(&session, project, rest.first()));
            desktop::end_anyway(&session)?;
            done?;
        }
        _ => println!("{USAGE}"),
    }
    Ok(())
}
