use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::Path;
use std::process::ExitCode;
use std::time::Duration;

use server::app::{self, App};
use server::config::{self, Config, DATABASE};
use server::storage::{Folder, Storage};
use server::{api, convert, db, tidy};
use tokio::signal::unix::{Signal, SignalKind, signal};

const HELP: &str = "groningen-map-server                 serves the map
groningen-map-server health          says whether the server on this computer works
groningen-map-server backup <file>   copies the database to a new file, also while the server runs;
                                     with - instead of a name it goes to the standard output
groningen-map-server check           reads all tiles and says what converting them to the current format
                                     would do; changes nothing, also while a server of before runs

All settings are in the environment, see server/README.md.";

/// How long a download may go on after the server was asked to end. Docker waits 10 seconds in all.
const LAST_WORDS: Duration = Duration::from_secs(5);

#[tokio::main]
async fn main() -> ExitCode {
    let words: Vec<String> = std::env::args().skip(1).collect();
    let words: Vec<&str> = words.iter().map(String::as_str).collect();
    let done = match words[..] {
        [] => serve().await,
        ["health"] => health().await,
        ["backup", file] => backup(file),
        ["check"] => check().await,
        ["help" | "--help" | "-h"] => {
            println!("{HELP}");
            Ok(())
        }
        _ => Err(format!("this is not how it works.\n\n{HELP}")),
    };
    match done {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("groningen-map-server: {e}");
            ExitCode::FAILURE
        }
    }
}

fn setting(name: &str) -> Option<String> {
    std::env::var(name).ok()
}

async fn serve() -> Result<(), String> {
    // Before anything else: as the first process of a container it would not end at all without them.
    let on = |kind| signal(kind).map_err(|e| e.to_string());
    let (term, int) = (on(SignalKind::terminate())?, on(SignalKind::interrupt())?);

    let config = Config::read(setting)?;
    let (listen, url) = (config.listen, config.public_url.clone());
    let app = App::open(config, app::clock())?;
    let listener = tokio::net::TcpListener::bind(listen)
        .await
        .map_err(|e| format!("{listen}: {e}"))?;
    println!("listening on {listen}, reached at {url}");
    println!("files are in {}", app.storage.name());
    tokio::spawn(tidy::run(app.clone()));
    tokio::spawn(convert::run(app.clone()));

    let (end, ended) = tokio::sync::watch::channel(false);
    let until = |mut ended: tokio::sync::watch::Receiver<bool>| async move {
        let _ = ended.wait_for(|end| *end).await;
    };
    tokio::spawn(async move {
        either(term, int).await;
        println!("ending");
        let _ = end.send(true);
    });
    let router = api::router(app);
    let serving = axum::serve(listener, router).with_graceful_shutdown(until(ended.clone()));
    tokio::select! {
        done = serving => done.map_err(|e| e.to_string()),
        () = async { until(ended).await; tokio::time::sleep(LAST_WORDS).await } => Ok(()),
    }
}

async fn either(mut one: Signal, mut other: Signal) {
    tokio::select! {
        _ = one.recv() => {}
        _ = other.recv() => {}
    }
}

async fn health() -> Result<(), String> {
    let mut at: SocketAddr = config::listen(setting)?;
    if at.ip().is_unspecified() {
        at.set_ip(IpAddr::V4(Ipv4Addr::LOCALHOST));
    }
    let client = reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(4))
        .build()
        .map_err(|e| e.to_string())?;
    let answer = client
        .get(format!("http://{at}/health"))
        .send()
        .await
        .map_err(|e| format!("no answer: {e}"))?;
    match answer.status().as_u16() {
        200 => Ok(()),
        other => Err(format!("answered with {other}")),
    }
}

fn backup(file: &str) -> Result<(), String> {
    let database = config::database(setting)?;
    if file == "-" {
        // For a container, where nothing could take the file away afterwards.
        return db::backup_into(&database, &mut std::io::stdout().lock());
    }
    db::backup(&database, Path::new(file))?;
    println!("copied the database to {file}");
    Ok(())
}

async fn check() -> Result<(), String> {
    let config = Config::read(setting)?;
    let storage = match config.r2 {
        Some(s3) => Storage::R2(s3),
        None => Storage::Folder(Folder::to_look(config.data.join("blobs"))),
    };
    convert::check(&config.data.join(DATABASE), &storage, app::clock()()).await
}
