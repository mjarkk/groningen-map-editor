//! Scripts run in a second copy of the program, which only a test of the built program can start.

use std::{path::Path, time::Instant};

use editor::sandbox;
use glam::Vec3;
use serde_json::json;

fn draw(script: &str) -> Result<usize, String> {
    let program = Path::new(env!("CARGO_BIN_EXE_groningen-map-editor"));
    let ground = |at: Vec3| Some(at.x);
    let mesh = sandbox::draw(
        program,
        script,
        &json!({"w": 2}),
        Vec3::new(5.0, 0.0, 0.0),
        &ground,
    );
    mesh.map(|m| m.count()).map_err(|e| format!("{e:#}"))
}

#[test]
fn a_script_draws_and_asks_for_the_ground() {
    let script = "assert(ground(1, 0) == 6) mat('m') box{at={0,0,0},size={p.w,1,1}}";
    assert_eq!(draw(script), Ok(12));
    assert!(draw("error('mine')").unwrap_err().contains("mine"));
}

/// Time spent in a C function of Lua passes no hook, so only ending the process stops it.
#[test]
fn a_script_that_never_returns_to_lua_is_ended() {
    let start = Instant::now();
    let e = draw("string.find(string.rep('a', 100000), '.-.-.-.-.-b$')").unwrap_err();
    assert!(e.contains("10 seconds"), "{e}");
    assert!(start.elapsed().as_secs() < 30);
}

/// What the drawing functions build is not the script's own memory, which Lua limits.
#[test]
fn a_script_cannot_fill_the_memory_of_the_computer() {
    let e = draw("local q, a = {0,0,0}, {} for i = 1, 1e6 do a[i] = q end mat('m') sweep(a, a)");
    assert!(e.is_err(), "{e:?}");
}

#[test]
fn a_script_cannot_outlive_its_time_by_redefining_what_guards_it() {
    let script = "type = function() return '' end setmetatable({}, {__gc = function() end})";
    assert!(draw(script).unwrap_err().contains("__gc"));
    assert!(draw("mat('m') tri({0,0,0}, {1e30,0,0}, {0,1,0})").is_err());
}
