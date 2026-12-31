//! Runs the script of the level in a copy of the part of the engine that it uses.
//! `LEVEL=<folder of a level> cargo test --release game -- --nocapture` does it with a real level.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use mlua::{Function, Lua, LuaSerdeExt, Table, Value};
use serde_json::json;

use crate::cdae::Model;

const DT: f64 = 1.0 / 60.0;

/// A town of 24 by 24 squares, some of them without anything near.
fn small(root: &Path) {
    let units = root.join("art/map/units");
    fs::create_dir_all(&units).unwrap();
    let line = |shape: String, more: &str| {
        format!(r#"{{"class":"TSStatic","position":[0,0,0],"shapeName":"/levels/groningen/{shape}"{more}}}"#)
    };
    let shines = r#","instanceColor":[0,0,0,1],"nightEmissive":"1","nightEmissiveColor":"255 214 160""#;
    let (mut near, mut middle, mut coarse, mut props) = (vec![], vec![], vec![], vec![]);
    // Three models that are used everywhere, and six more in every kilometre.
    let mut pins: BTreeMap<String, Vec<[i32; 4]>> = BTreeMap::new();
    for (x, y) in (-12i32..12).flat_map(|x| (-12..12).map(move |y| (x, y))) {
        let r = [x, y, x + 1, y + 1].map(|v| v * 256);
        if (x + y) % 5 != 0 {
            let file = format!("art/map/units/near_{x}_{y}.txt");
            let text: Vec<String> = (0..12).map(|i| line(format!("near/{x}_{y}_{i}.cdae"), "") + "\n").collect();
            fs::write(root.join(&file), text.concat()).unwrap();
            near.push(json!({"x": x, "y": y, "box": r, "count": 12, "slots": 90, "triangles": 600_000, "file": file}));
        }
        let more = if x % 2 == 0 { shines } else { "" };
        middle.push(json!({"x": x, "y": y, "objects": [line(format!("far/m_{x}_{y}.cdae"), more), line(format!("far/t_{x}_{y}.cdae"), "")], "triangles": 20_000}));
        if x % 4 == 0 && y % 4 == 0 {
            let own = [line(format!("far/c_{x}_{y}.cdae"), shines)];
            coarse.push(json!({"x": x / 4, "y": y / 4, "objects": own, "triangles": 40_000}));
        }
        let file = format!("art/map/units/prop_{x}_{y}.txt");
        let (kx, ky) = (x.div_euclid(4), y.div_euclid(4));
        let model = |i| if i < 3 { format!("props/{i}.cdae") } else { format!("props/{i}_{kx}_{ky}.cdae") };
        if x % 4 == 0 && y % 4 == 0 {
            (0..9).for_each(|i| pins.entry(model(i)).or_default().push([kx, ky, kx + 1, ky + 1].map(|v| v * 1024)));
        }
        let text: Vec<String> = (0..40).map(|i| line(model(i % 9), shines) + "\n").collect();
        fs::write(root.join(&file), text.concat()).unwrap();
        props.push(json!({"box": r, "count": 40, "file": file}));
    }
    let solid = json!({"class": "TSStatic", "name": "solid_1", "collisionType": "Collision Mesh",
        "shapeName": "/levels/groningen/art/map/solid/1.cdae"});
    let deep = |shape: &str| line(shape.into(), "").replace("[0,0,0]", "[0,0,-900]");
    let pins: Vec<_> = pins
        .iter()
        .map(|(shape, boxes)| json!({"objects": [deep(shape)], "slots": 2, "triangles": 9000, "boxes": boxes}))
        .collect();
    let index = json!({
        "side": 256, "group": 4, "home": "map_stream_loaded", "budget": {"slots": 6000, "triangles": 55_000_000},
        "fixed": {"slots": 600, "triangles": 5_000_000}, "solids": [solid], "probes": [[0, 0, 10]],
        "near": near, "middle": middle, "coarse": coarse, "classes": [{"reach": 640, "units": props}],
        "keep": 1200, "pins": pins,
    });
    fs::write(root.join("art/map/stream.json"), index.to_string()).unwrap();
}

struct Game {
    lua: Lua,
    engine: Table,
    data: Table,
    worst: f64,
    busy: f64,
    frames: usize,
    changed: usize,
}

impl Game {
    fn new(root: PathBuf) -> mlua::Result<Self> {
        let lua = Lua::new();
        let (own, all) = (root.clone(), lua.globals());
        let sound = mlua::serde::ser::Options::new().serialize_none_to_null(false).serialize_unit_to_null(false);
        let read = lua.create_function(move |lua, path: String| {
            let Ok(text) = fs::read(own.join(path.trim_start_matches('/').trim_start_matches("levels/groningen/"))) else {
                return Ok(Value::Nil);
            };
            let json: serde_json::Value = serde_json::from_slice(&text).map_err(mlua::Error::external)?;
            lua.to_value_with(&json, sound)
        })?;
        all.set("jsonReadFile", read)?;
        let own = root.clone();
        let read = lua.create_function(move |_, path: String| {
            Ok(fs::read_to_string(own.join(path.trim_start_matches('/').trim_start_matches("levels/groningen/"))).ok())
        })?;
        all.set("readFile", read)?;
        let decode = lua.create_function(move |lua, text: String| {
            let json: serde_json::Value = serde_json::from_str(&text).map_err(mlua::Error::external)?;
            lua.to_value_with(&json, sound)
        })?;
        all.set("jsonDecode", decode)?;
        let encode = lua.create_function(|_, v: Value| serde_json::to_string(&v).map_err(mlua::Error::external))?;
        all.set("jsonEncode", encode)?;
        lua.load(include_str!("engine.lua")).set_name("engine.lua").exec()?;
        let engine: Table = all.get("T")?;
        engine.set("print", lua.create_function(|_, s: String| Ok(println!("    {s}")))?)?;
        let slots = move |_: &Lua, shape: String| {
            let file = root.join(shape.trim_start_matches("/levels/groningen/"));
            let own = fs::read(file).ok().and_then(|b| Model::read(&b).ok());
            Ok(own.map_or(if shape.contains("near") { 8 } else { 2 }, |m| m.materials.len()))
        };
        engine.set("slotsOf", lua.create_function(slots)?)?;

        // The solids are in the level file, and the game builds collision while it loads.
        let data: Table = all.get::<Function>("jsonReadFile")?.call("art/map/stream.json")?;
        let solids: Table = data.get("solids")?;
        engine.set("solids", solids.raw_len())?;
        for o in solids.sequence_values::<Table>() {
            let text: String = all.get::<Function>("jsonEncode")?.call(o?)?;
            engine.get::<Function>("create")?.call::<()>(text)?;
        }
        engine.get::<Function>("rebuild")?.call::<()>(())?;

        // To look at the script's own lists.
        let script = include_str!("stream.lua").replace("\nreturn M", "\nM.data = function() return data end\nreturn M");
        let stream: Table = lua.load(script).set_name("stream.lua").eval()?;
        engine.set("stream", &stream)?;
        stream.get::<Function>("start")?.call::<()>("levels/groningen/")?;
        let data = stream.get::<Function>("data")?.call(())?;
        Ok(Self { lua, engine, data, worst: 0.0, busy: 0.0, frames: 0, changed: 0 })
    }

    fn frame(&mut self) -> mlua::Result<()> {
        let (ms, changed): (f64, bool) = self.engine.get::<Function>("frame")?.call(DT)?;
        self.changed += usize::from(changed);
        self.worst = self.worst.max(ms);
        self.busy += ms;
        self.frames += 1;
        Ok(())
    }

    /// Drives there, and looks at everything on the way. Returns the most copies that were left behind.
    fn drive(&mut self, to: [f64; 2], speed: f64) -> mlua::Result<usize> {
        let eye: Table = self.engine.get("eye")?;
        let from: [f64; 2] = [eye.get("x")?, eye.get("y")?];
        let way = (to[0] - from[0]).hypot(to[1] - from[1]);
        let steps = (way / (speed * DT)).ceil().max(1.0) as usize;
        (self.worst, self.busy, self.frames, self.changed) = (0.0, 0.0, 0, 0);
        self.engine.set("cold", 0)?;
        let (mut poor, mut most, mut stale, mut late) = (0, 0, 0, 0);
        for i in 1..=steps {
            let part = i as f64 / steps as f64;
            eye.set("x", from[0] + (to[0] - from[0]) * part)?;
            eye.set("y", from[1] + (to[1] - from[1]) * part)?;
            self.frame()?;
            self.look()?;
            poor += usize::from(!self.sharp()?);
            if i % 60 == 0 {
                let (all, left, missing): (usize, usize, usize) = self.engine.get::<Function>("left")?.call(&self.data)?;
                (most, stale, late) = (most.max(all), stale.max(left), late.max(missing));
            }
        }
        println!(
            "  {way:.0} m at {speed} m/s: {:.1} ms a frame for loading, at most {:.0}; {:.0} % of the frames change something; {:.1} % of the time not sharp within 60 m; at most {} slots; {} models read for a copy; at most {most} copies, {stale} left behind, {late} still to come",
            self.busy / self.frames as f64,
            self.worst,
            100.0 * self.changed as f64 / self.frames as f64,
            100.0 * poor as f64 / steps as f64,
            self.engine.get::<u32>("peak")?,
            self.cold()?,
        );
        Ok(stale)
    }

    fn look(&self) -> mlua::Result<()> {
        let (holes, double): (u32, u32) = self.engine.get::<Function>("look")?.call(&self.data)?;
        assert_eq!((holes, double), (0, 0), "squares without a view, and with two");
        assert!(self.engine.get::<u32>("peak")? < 8192);
        assert_eq!(self.engine.get::<Table>("errors")?.raw_len(), 0);
        Ok(())
    }

    /// Whether everything within 60 m is there in full detail.
    fn sharp(&self) -> mlua::Result<bool> {
        let eye: Table = self.engine.get("eye")?;
        let (x, y): (f64, f64) = (eye.get("x")?, eye.get("y")?);
        for u in self.data.get::<Table>("near")?.sequence_values::<Table>() {
            let u = u?;
            let b: Vec<f64> = u.get("box")?;
            let off = (b[0] - x).max(x - b[2]).max(0.0).hypot((b[1] - y).max(y - b[3]).max(0.0));
            if off < 60.0 && u.get::<Table>("ids")?.raw_len() < u.get::<usize>("count")? {
                return Ok(false);
            }
        }
        Ok(true)
    }

    /// Repeated models that were not there yet when a copy of them came.
    fn cold(&self) -> mlua::Result<u32> {
        self.engine.get("cold")
    }

    fn pins(&self) -> mlua::Result<(usize, usize)> {
        let all: Vec<Table> = self.data.get("pins")?;
        let loaded = all.iter().map(|u| Ok(u.get::<Table>("ids")?.raw_len())).sum::<mlua::Result<usize>>()?;
        Ok((loaded, all.len()))
    }

    fn wait(&mut self, seconds: f64) -> mlua::Result<()> {
        (0..(seconds / DT) as usize).try_for_each(|_| self.frame())
    }

    fn lights(&self) -> mlua::Result<u32> {
        self.engine.get::<Function>("lights")?.call(())
    }

    fn started(&mut self) -> mlua::Result<bool> {
        for _ in 0..60 * 60 {
            self.frame()?;
            if self.engine.get::<i32>("screen")? == 0 {
                return Ok(!self.engine.get::<bool>("paused")?);
            }
        }
        Ok(false)
    }
}

fn play(root: PathBuf, places: &[[f64; 2]], strict: bool) -> mlua::Result<()> {
    let mut g = Game::new(root)?;
    let eye: Table = g.engine.get("eye")?;
    eye.set("x", places[0][0])?;
    eye.set("y", places[0][1])?;
    assert!(g.started()?, "the loading screen stays");
    g.look()?;
    assert!(g.sharp()?);
    for speed in [15.0, 35.0, 70.0] {
        for to in places.iter().skip(1).chain(&places[..1]) {
            let stale = g.drive(*to, speed)?;
            assert!(!strict || stale < 2000, "{stale} copies left behind");
            assert!(!strict || g.cold()? == 0, "repeated models come too late");
        }
    }
    let (loaded, all) = g.pins()?;
    println!("  {loaded} of {all} repeated models loaded");
    assert!(!strict || (loaded > 0 && loaded < all));
    // Night falls, and squares that come later have to shine too.
    for night in [true, false] {
        g.engine.set("night", night)?;
        g.wait(12.0)?;
        assert_eq!(g.lights()?, 0, "lights in the wrong state, night: {night}");
        g.drive(places[1], 60.0)?;
        g.wait(5.0)?;
        assert_eq!(g.lights()?, 0, "lights that came later, night: {night}");
        g.drive(places[0], 60.0)?;
    }
    // To another place at once.
    let far = places[places.len() - 1];
    eye.set("x", far[0])?;
    eye.set("y", far[1])?;
    g.frame()?;
    g.look()?;
    assert!(g.sharp()?);
    // Something else rebuilds the collision while its models are gone.
    let before: u32 = g.engine.get("rebuilt")?;
    g.engine.get::<Function>("rebuild")?.call::<()>(())?;
    g.wait(40.0)?;
    g.look()?;
    assert!(g.sharp()? && !g.engine.get::<bool>("paused")?);
    assert_eq!(g.engine.get::<u32>("rebuilt")?, before + 2, "the other rebuild and one of ours");
    assert_eq!(g.engine.get::<Table>("hit")?.raw_len(), g.engine.get::<usize>("solids")?);
    // The end of the level.
    g.engine.get::<Table>("stream")?.get::<Function>("stop")?.call::<()>(())?;
    assert_eq!(g.engine.get::<i32>("screen")?, 0);
    g.lua.gc_collect()?;
    Ok(())
}

#[test]
fn game_small_town() {
    let root = std::env::temp_dir().join(format!("transformer_town_{}", std::process::id()));
    small(&root);
    let done = play(root.clone(), &[[0.0, 0.0], [1400.0, 300.0], [-900.0, -1500.0]], true);
    fs::remove_dir_all(root).unwrap();
    done.unwrap();
}

#[test]
fn game_real_level() {
    let Ok(level) = std::env::var("LEVEL") else { return };
    let places = std::env::var("PLACES").unwrap_or("-1900,-450 -1500,-300 -2200,-800".into());
    let places: Vec<[f64; 2]> = places
        .split(' ')
        .map(|p| {
            let (x, y) = p.split_once(',').unwrap();
            [x.parse().unwrap(), y.parse().unwrap()]
        })
        .collect();
    play(level.into(), &places, false).unwrap();
}
