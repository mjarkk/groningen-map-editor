//! One whole update, against a stand-in for GitHub on this computer.

use std::fs::{self, File};
use std::io::{BufRead as _, BufReader, Write as _};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use sha2::{Digest as _, Sha256};
use zip::write::SimpleFileOptions;

const PROGRAM: &str = env!("CARGO_BIN_EXE_groningen-map-editor");

fn inside() -> &'static str {
    match std::env::consts::OS {
        "macos" => "Groningen Map Editor.app/Contents/MacOS/groningen-map-editor",
        "windows" => "groningen-map-editor.exe",
        _ => "groningen-map-editor",
    }
}

fn installed(home: &Path) -> PathBuf {
    home.join(match std::env::consts::OS {
        "macos" => "Applications/Groningen Map Editor.app/Contents/MacOS/groningen-map-editor",
        "windows" => "Programs/Groningen Map Editor/groningen-map-editor.exe",
        _ => ".local/bin/groningen-map-editor",
    })
}

/// Answers every request with the release, or with its package.
fn github(tag: &str, package: Vec<u8>, digest: &str) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let here = format!("http://{}", listener.local_addr().unwrap());
    let name = format!("groningen-map-editor-9.9.9-{}-{}.zip", std::env::consts::OS, std::env::consts::ARCH);
    let release = format!(
        r#"{{"tag_name": "{tag}", "draft": false, "prerelease": false, "assets": [{{"name": "{name}", "size": {},
            "digest": "sha256:{digest}", "browser_download_url": "{here}/{tag}/{name}"}}]}}"#,
        package.len()
    );
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let mut stream = stream.unwrap();
            let mut lines = BufReader::new(stream.try_clone().unwrap()).lines().map_while(Result::ok);
            let first = lines.next().unwrap_or_default();
            let asked: Vec<String> = lines.take_while(|l| !l.is_empty()).collect();
            // Nothing that tells who this is.
            let agent = asked.iter().find(|l| l.to_lowercase().starts_with("user-agent:")).unwrap();
            assert!(agent.ends_with(" groningen-map-editor"), "{agent}");
            let body = if first.starts_with("GET /latest ") { release.as_bytes() } else { &package };
            write!(stream, "HTTP/1.1 200 OK\r\ncontent-length: {}\r\nconnection: close\r\n\r\n", body.len()).unwrap();
            stream.write_all(body).ok();
        }
    });
    here
}

fn update(home: &Path, releases: &str) -> Output {
    let mut command = Command::new(PROGRAM);
    for name in ["HOME", "LOCALAPPDATA", "APPDATA", "XDG_DATA_HOME", "XDG_CONFIG_HOME"] {
        command.env(name, home);
    }
    command.arg("update").env("GME_RELEASES", releases).output().unwrap()
}

#[test]
fn a_newer_release_is_installed_and_a_wrong_one_is_not() {
    let home = std::env::temp_dir().join(format!("gme-update-whole-{}", std::process::id()));
    fs::remove_dir_all(&home).ok();
    fs::create_dir_all(home.join("Microsoft/Windows/Start Menu/Programs")).unwrap();
    let file = home.join("package.zip");
    let mut zip = zip::ZipWriter::new(File::create(&file).unwrap());
    zip.start_file(inside(), SimpleFileOptions::default().large_file(true)).unwrap();
    zip.write_all(&fs::read(PROGRAM).unwrap()).unwrap();
    zip.finish().unwrap();
    let package = fs::read(&file).unwrap();
    let digest: String = Sha256::digest(&package).iter().map(|b| format!("{b:02x}")).collect();
    let program = installed(&home);

    let old = update(&home, &github("v0.0.0-test.1", package.clone(), &digest));
    assert!(old.status.success() && !program.exists(), "{old:?}");

    let wrong = update(&home, &github("v9.9.9", package.clone(), &"0".repeat(64)));
    let why = String::from_utf8_lossy(&wrong.stderr).into_owned();
    assert!(!wrong.status.success() && !program.exists() && why.contains("did not arrive as it was published"), "{why}");

    let mut changed = package.clone();
    let middle = changed.len() / 2;
    changed[middle] ^= 1;
    let wrong = update(&home, &github("v9.9.9", changed, &digest));
    assert!(!wrong.status.success() && !program.exists(), "{wrong:?}");

    let elsewhere = update(&home, "http://example.com");
    assert!(!elsewhere.status.success() && !program.exists(), "{elsewhere:?}");

    let good = update(&home, &github("v9.9.9", package, &digest));
    assert!(good.status.success(), "{good:?}");
    assert!(String::from_utf8_lossy(&good.stdout).contains("9.9.9 is installed"), "{good:?}");
    assert!(fs::read(&program).unwrap() == fs::read(PROGRAM).unwrap());
    assert!(Command::new(&program).arg("--version").status().unwrap().success());
    // Windows may still hold the program that just ended.
    fs::remove_dir_all(home).ok();
}
