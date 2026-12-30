//! Names of streets, areas and spots, so that a place can be found by what people call it. They are kept in `labels.json`
//! among the files of the level (see `files`): saved, undone, backed up and exported with the map.

use std::sync::Arc;

use anyhow::{Context, Result, bail};
use glam::Vec3;
use parking_lot::{Mutex, RwLock};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::files::LevelFile;
use crate::geom::{Caster, inside};
use crate::model::{Draft, World};

pub const FILE: &str = "labels.json";
/// What the export adds to a level with areas, so that the big map of the game shows them.
pub const SCRIPT_FILE: &str = "mainLevel.lua";
pub const SCRIPT: &str = include_str!("beamng/mainLevel.lua");
/// How [`SCRIPT`] begins, in every version of it.
pub const SCRIPT_MARK: &str = "-- groningen-map-editor:";

const MOST: usize = 5000;
const MOST_POINTS: usize = 2000;
/// External users label too, and every point without a height costs a look for the ground.
const MOST_IN_A_CALL: usize = 5000;
const MOST_IN_ALL: usize = 200_000;
const STREET_WIDTH: f32 = 16.0;
const SPOT_RADIUS: f32 = 20.0;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Label {
    pub name: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub note: String,
    #[serde(flatten)]
    pub place: Place,
}

/// Points are [x, y, z]; z is only for drawing them.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Place {
    Street {
        lines: Vec<Vec<[f32; 3]>>,
        width: f32,
    },
    Area {
        around: Vec<[f32; 3]>,
    },
    Spot {
        at: [f32; 3],
        radius: f32,
    },
}

/// From a point to the segment a-b, seen from above.
fn off_segment(p: [f32; 2], a: [f32; 3], b: [f32; 3]) -> f32 {
    let (dx, dy) = (b[0] - a[0], b[1] - a[1]);
    let long = dx * dx + dy * dy;
    let along = if long > 0.0 {
        (((p[0] - a[0]) * dx + (p[1] - a[1]) * dy) / long).clamp(0.0, 1.0)
    } else {
        0.0
    };
    (p[0] - a[0] - along * dx).hypot(p[1] - a[1] - along * dy)
}

fn flat(points: &[[f32; 3]]) -> Vec<[f32; 2]> {
    points.iter().map(|p| [p[0], p[1]]).collect()
}

impl Label {
    pub fn kind(&self) -> &'static str {
        match self.place {
            Place::Street { .. } => "street",
            Place::Area { .. } => "area",
            Place::Spot { .. } => "spot",
        }
    }

    pub fn is_area(&self) -> bool {
        matches!(self.place, Place::Area { .. })
    }

    pub fn points(&self) -> Vec<[f32; 3]> {
        match &self.place {
            Place::Street { lines, .. } => lines.concat(),
            Place::Area { around } => around.clone(),
            Place::Spot { at, .. } => vec![*at],
        }
    }

    /// Metres from (x, y) to the label; 0 on it.
    pub fn distance(&self, x: f32, y: f32) -> f32 {
        let p = [x, y];
        match &self.place {
            Place::Street { lines, width } => {
                let segments = lines.iter().flat_map(|l| l.windows(2));
                let off = segments.map(|s| off_segment(p, s[0], s[1]));
                (off.fold(f32::MAX, f32::min) - width / 2.0).max(0.0)
            }
            Place::Area { around } => {
                if inside(&flat(around), x, y) {
                    return 0.0;
                }
                let next = around.iter().cycle().skip(1);
                let off = around.iter().zip(next);
                off.map(|(a, b)| off_segment(p, *a, *b))
                    .fold(f32::MAX, f32::min)
            }
            Place::Spot { at, radius } => ((x - at[0]).hypot(y - at[1]) - radius).max(0.0),
        }
    }

    pub fn holds(&self, x: f32, y: f32) -> bool {
        self.distance(x, y) == 0.0
    }

    /// Where its name goes: half way along the longest line of a street, the centre of an area.
    pub fn middle(&self) -> Vec3 {
        match &self.place {
            Place::Street { lines, .. } => {
                let length = |l: &[[f32; 3]]| {
                    l.windows(2)
                        .map(|s| Vec3::from(s[0]).distance(s[1].into()))
                        .sum::<f32>()
                };
                let Some(line) = lines.iter().max_by(|a, b| length(a).total_cmp(&length(b))) else {
                    return Vec3::ZERO;
                };
                let mut left = length(line) / 2.0;
                for s in line.windows(2) {
                    let (a, b) = (Vec3::from(s[0]), Vec3::from(s[1]));
                    let d = a.distance(b);
                    if left <= d {
                        return a.lerp(b, left / d.max(1e-6));
                    }
                    left -= d;
                }
                line.first().map_or(Vec3::ZERO, |p| Vec3::from(*p))
            }
            Place::Area { around } => {
                let sum: Vec3 = around.iter().map(|p| Vec3::from(*p)).sum();
                sum / around.len().max(1) as f32
            }
            Place::Spot { at, .. } => Vec3::from(*at),
        }
    }

    /// West south and east north corner of all of it.
    pub fn bounds(&self) -> ([f32; 2], [f32; 2]) {
        let reach = match self.place {
            Place::Street { width, .. } => width / 2.0,
            Place::Spot { radius, .. } => radius,
            Place::Area { .. } => 0.0,
        };
        let (mut low, mut high) = ([f32::MAX; 2], [f32::MIN; 2]);
        for p in self.points() {
            for i in 0..2 {
                low[i] = low[i].min(p[i] - reach);
                high[i] = high[i].max(p[i] + reach);
            }
        }
        (low, high)
    }

    /// One line for agents.
    pub fn describe(&self) -> String {
        let ((low, high), m) = (self.bounds(), self.middle());
        let mut s = format!(
            "\"{}\" ({}), middle ({:.0}, {:.0}), from ({:.0}, {:.0}) to ({:.0}, {:.0})",
            self.name,
            self.kind(),
            m.x,
            m.y,
            low[0],
            low[1],
            high[0],
            high[1]
        );
        if !self.note.is_empty() {
            s += &format!(": {}", self.note);
        }
        s
    }
}

/// All of them, by name.
pub fn read(world: &World) -> Result<Vec<Label>> {
    let Some(file) = world.files.get(FILE) else {
        return Ok(vec![]);
    };
    serde_json::from_slice(&file.bytes()?)
        .with_context(|| format!("{FILE} is damaged; `history` can undo the change that did it"))
}

/// For the window, which asks for every picture. None when they cannot be read.
pub fn known(world: &World) -> Option<Arc<Vec<Label>>> {
    static LAST: Mutex<Option<(String, Arc<Vec<Label>>)>> = Mutex::new(None);
    let Some(file) = world.files.get(FILE) else {
        return Some(Arc::default());
    };
    let version = file.version();
    let mut last = LAST.lock();
    if let Some((of, known)) = &*last
        && *of == version
    {
        return Some(known.clone());
    }
    let new = Arc::new(read(world).ok()?);
    *last = Some((version, new.clone()));
    Some(new)
}

/// The one of that name, or the only one with it in its name.
pub fn find<'a>(labels: &'a [Label], name: &str) -> Result<&'a Label> {
    let wanted = name.trim().to_lowercase();
    if let Some(one) = labels.iter().find(|l| l.name.to_lowercase() == wanted) {
        return Ok(one);
    }
    let part: Vec<&Label> = labels
        .iter()
        .filter(|l| l.name.to_lowercase().contains(&wanted))
        .collect();
    match part[..] {
        [one] if !wanted.is_empty() => Ok(one),
        [] => bail!("there is no label {name:?}; search with the tool `labels`"),
        _ => {
            let names: Vec<&str> = part.iter().take(20).map(|l| l.name.as_str()).collect();
            bail!("{name:?} fits several labels: {}", names.join(", "))
        }
    }
}

/// A label to make, or what changes of one.
#[derive(Clone, Debug, Default, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Set {
    /// What people call the place, e.g. "Oosterparkwijk". An existing label of this name is changed.
    pub name: String,
    /// What helps to know about it.
    pub note: Option<String>,
    /// A street: points along it, [[x, y], ...] or [[x, y, z], ...].
    pub street: Option<Vec<Vec<f32>>>,
    /// A street: the numbers of the AI roads (DecalRoad) that run along it, in place of `street`.
    pub roads: Option<Vec<u64>>,
    /// An area: its outline, [[x, y], ...].
    pub area: Option<Vec<Vec<f32>>>,
    /// A spot: [x, y].
    pub spot: Option<Vec<f32>>,
    /// Metres across a street, pavements included; default 16.
    pub width: Option<f32>,
    /// Metres around a spot; default 20.
    pub radius: Option<f32>,
}

/// Highest ground at (x, y): only large pieces count, not what stands on them.
pub fn ground(world: &World, x: f32, y: f32) -> Option<f32> {
    Caster::around(world, x, y, 0.5, |o| world.sphere(o).1 > 20.0)
        .below(x, y, 500.0, |_| true)
        .map(|h| h.pos.z)
}

/// Lowest surface at (x, y): a corner of an area over a house belongs on the ground, not on the roof.
fn floor(world: &World, x: f32, y: f32) -> Option<f32> {
    let caster = Caster::around(world, x, y, 0.5, |o| world.sphere(o).1 > 20.0);
    let (mut from, mut found) = (500.0, None);
    // A building has few floors and roofs above one another.
    for _ in 0..64 {
        let Some(hit) = caster.below(x, y, from, |_| true) else {
            break;
        };
        (from, found) = (hit.pos.z - 0.05, Some(hit.pos.z));
    }
    found
}

fn point(world: &World, p: &[f32]) -> Result<[f32; 3]> {
    if !(2..=3).contains(&p.len()) || p.iter().any(|v| !v.is_finite() || v.abs() > 1e5) {
        bail!("a point is [x, y] or [x, y, z] in metres");
    }
    let z = p.get(2).copied().or_else(|| floor(world, p[0], p[1]));
    Ok([p[0], p[1], z.unwrap_or(0.0)])
}

fn text(what: &str, s: &str, most: usize) -> Result<String> {
    let s = s.trim();
    if s.chars().count() > most || s.chars().any(char::is_control) {
        bail!("a {what} is one line of at most {most} characters");
    }
    Ok(s.to_owned())
}

fn size(what: &str, v: f32, most: f32) -> Result<f32> {
    if !(1.0..=most).contains(&v) {
        bail!("`{what}` must be between 1 and {most} metres");
    }
    Ok(v)
}

/// The place that was given, if any.
fn place(world: &World, set: &Set) -> Result<Option<Place>> {
    let given = [
        set.street.is_some(),
        set.roads.is_some(),
        set.area.is_some(),
        set.spot.is_some(),
    ];
    if given.iter().filter(|g| **g).count() > 1 {
        bail!("give one of `street`, `roads`, `area` or `spot`");
    }
    let points = |list: &[Vec<f32>], least: usize| -> Result<Vec<[f32; 3]>> {
        if !(least..=MOST_POINTS).contains(&list.len()) {
            bail!("give {least} to {MOST_POINTS} points");
        }
        list.iter().map(|p| point(world, p)).collect()
    };
    let width = size("width", set.width.unwrap_or(STREET_WIDTH), 500.0)?;
    let radius = size("radius", set.radius.unwrap_or(SPOT_RADIUS), 5000.0)?;
    Ok(if let Some(line) = &set.street {
        Some(Place::Street {
            lines: vec![points(line, 2)?],
            width,
        })
    } else if let Some(ids) = &set.roads {
        let mut lines = vec![];
        for id in ids {
            let o = world.objects.get(id);
            let o = o.with_context(|| format!("there is no object {id}"))?;
            if o.nodes.len() < 2 {
                bail!("object {id} is no road");
            }
            lines.push(
                o.nodes
                    .iter()
                    .map(|n| [n[0] as f32, n[1] as f32, n[2] as f32])
                    .collect::<Vec<_>>(),
            );
        }
        let points: usize = lines.iter().map(Vec::len).sum();
        if lines.is_empty() || points > MOST_POINTS {
            bail!("give roads with at most {MOST_POINTS} nodes together");
        }
        Some(Place::Street { lines, width })
    } else if let Some(outline) = &set.area {
        Some(Place::Area {
            around: points(outline, 3)?,
        })
    } else if let Some(at) = &set.spot {
        Some(Place::Spot {
            at: point(world, at)?,
            radius,
        })
    } else {
        None
    })
}

pub struct Changed {
    pub rev: u64,
    pub set: Vec<Label>,
    pub removed: Vec<String>,
}

/// Makes, changes and removes labels, as one change of the map.
pub fn change(world: &RwLock<World>, by: &str, set: &[Set], remove: &[String]) -> Result<Changed> {
    let given = |s: &Set| {
        let listed = s.street.iter().chain(&s.area).map(Vec::len).sum::<usize>();
        listed + s.roads.as_ref().map_or(0, Vec::len) + usize::from(s.spot.is_some())
    };
    if set.len() > MOST || set.iter().map(given).sum::<usize>() > MOST_IN_A_CALL {
        bail!("at most {MOST_IN_A_CALL} points in one call");
    }
    // Finding the ground takes a while: others may go on reading.
    let places = {
        let w = world.read();
        set.iter()
            .map(|s| {
                place(&w, s).with_context(|| format!("label {:?}: nothing was changed", s.name))
            })
            .collect::<Result<Vec<_>>>()?
    };
    let mut w = world.write();
    let mut all = read(&w)?;
    let mut removed = vec![];
    for name in remove {
        let name = find(&all, name)?.name.clone();
        all.retain(|l| l.name != name);
        removed.push(name);
    }
    let mut made = vec![];
    for (set, place) in set.iter().zip(places) {
        let name = text("name", &set.name, 80)?;
        if name.is_empty() {
            bail!("a label needs a name");
        }
        let old = all
            .iter()
            .position(|l| l.name.to_lowercase() == name.to_lowercase());
        let old = old.map(|i| all.remove(i));
        let note = match &set.note {
            Some(n) => text("note", n, 500)?,
            None => old.as_ref().map_or(String::new(), |o| o.note.clone()),
        };
        let place = match (place, old) {
            (Some(p), _) => p,
            // Only a new size for what is there.
            (None, Some(mut o)) => {
                match &mut o.place {
                    Place::Street { width, .. } => *width = set.width.unwrap_or(*width),
                    Place::Spot { radius, .. } => *radius = set.radius.unwrap_or(*radius),
                    Place::Area { .. } => {}
                }
                o.place
            }
            (None, None) => bail!("a new label needs `street`, `roads`, `area` or `spot`"),
        };
        let label = Label { name, note, place };
        made.push(label.clone());
        all.push(label);
    }
    if all.len() > MOST {
        bail!("a project can have at most {MOST} labels");
    }
    if all.iter().map(|l| l.points().len()).sum::<usize>() > MOST_IN_ALL {
        bail!("the labels of a project can have {MOST_IN_ALL} points together");
    }
    all.sort_by_key(|l| l.name.to_lowercase());
    let file = match all.is_empty() {
        true => None,
        false => Some(LevelFile::new(&serde_json::to_vec(&all)?)),
    };
    if made.is_empty() && removed.is_empty() {
        bail!("nothing to change");
    }
    let names: Vec<&str> = made.iter().map(|l| l.name.as_str()).collect();
    let mut why = vec![];
    if !names.is_empty() {
        why.push(format!("label {}", names.join(", ")));
    }
    if !removed.is_empty() {
        why.push(format!("remove label {}", removed.join(", ")));
    }
    let why: String = why.join("; ").chars().take(200).collect();
    let draft = Draft {
        files: vec![(Arc::from(FILE), file)],
        ..Default::default()
    };
    Ok(Changed {
        rev: w.change(by, &why, draft)?.rev,
        set: made,
        removed,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn set(name: &str) -> Set {
        Set {
            name: name.into(),
            ..Default::default()
        }
    }

    fn three() -> RwLock<World> {
        let w = RwLock::new(World::default());
        let street = Set {
            street: Some(vec![vec![0., 0.], vec![100., 0.], vec![100., 100.]]),
            width: Some(10.0),
            ..set("Sontweg")
        };
        let area = Set {
            area: Some(vec![
                vec![0., 10.],
                vec![50., 10.],
                vec![50., 60.],
                vec![0., 60.],
            ]),
            note: Some("shops".into()),
            ..set("Sontplein")
        };
        let spot = Set {
            spot: Some(vec![300., 300.]),
            ..set("Tower")
        };
        change(&w, "a", &[street, area, spot], &[]).unwrap();
        w
    }

    #[test]
    fn each_kind_holds_its_own_ground() {
        let w = three();
        let all = read(&w.read()).unwrap();
        let get = |n| find(&all, n).unwrap();
        assert!(get("sontweg").holds(50., 4.9) && !get("sontweg").holds(50., 5.1));
        assert!(get("sontweg").holds(96., 50.));
        assert!(get("Sontplein").holds(25., 30.) && !get("Sontplein").holds(60., 30.));
        assert_eq!(get("Sontplein").distance(60., 30.), 10.0);
        assert!(get("tow").holds(315., 300.) && !get("tow").holds(321., 300.));
        assert_eq!(get("Sontweg").middle(), Vec3::new(100., 0., 0.));
        assert!(find(&all, "sont").is_err(), "fits two");
        assert!(find(&all, "").is_err() && find(&all, "harbour").is_err());
    }

    #[test]
    fn a_call_cannot_ask_for_endless_ground() {
        let many = Set {
            area: Some(vec![vec![0., 0.]; 1500]),
            ..set("x")
        };
        let w = RwLock::new(World::default());
        let err = change(&w, "a", &vec![many; 4], &[]).err().unwrap();
        assert!(err.to_string().contains("in one call"));
        assert_eq!(w.read().rev, 0);
    }

    /// The script of the big map, with stand-ins for what the game gives it.
    #[test]
    fn the_map_of_the_game_shows_areas_only_there() {
        let lua = mlua::Lua::new();
        let w = three();
        let areas = read(&w.read()).unwrap();
        lua.globals()
            .set("LABELS", mlua::LuaSerdeExt::to_value(&lua, &areas).unwrap())
            .unwrap();
        lua.load(
            r#"
            local mt = {}
            function vec3(x, y, z) return setmetatable({x = x, y = y, z = z}, mt) end
            mt.__add = function(a, b) return vec3(a.x + b.x, a.y + b.y, a.z + b.z) end
            mt.__sub = function(a, b) return vec3(a.x - b.x, a.y - b.y, a.z - b.z) end
            mt.__mul = function(a, s) return vec3(a.x * s, a.y * s, a.z * s) end
            mt.__index = {length = function(a) return math.sqrt(a.x^2 + a.y^2 + a.z^2) end}
            function ColorF(...) return {...} end
            ColorI = ColorF
            function String(s) return s end
            texts, lines, open, mission = {}, 0, false, "/levels/town/info.json"
            debugDrawer = {
              drawCylinder = function() lines = lines + 1 end,
              drawTextAdvanced = function(_, _, text) table.insert(texts, text) end,
            }
            freeroam_bigMapMode = {bigMapActive = function() return open end}
            function getMissionFilename() return mission end
            function jsonReadFile(path) assert(path == "levels/town/labels.json", path) return LABELS end
            "#,
        )
        .exec()
        .unwrap();
        let script: mlua::Table = lua.load(SCRIPT).eval().unwrap();
        lua.globals().set("script", script).unwrap();
        lua.load(
            r#"
            local cam = {res = {pos = vec3(0, 0, 900), fov = 60}}
            local function frame() texts, lines = {}, 0 script.onCameraPreRender(cam) end
            script.onClientPreStartMission("/levels/town/info.json")
            frame()
            assert(#texts == 0 and lines == 0, "drawn while driving")
            open = true
            frame()
            assert(#texts == 1 and texts[1] == "Sontplein" and lines == 4, "not the one area")
            mission = "/levels/other/info.json"
            frame()
            assert(#texts == 0, "drawn on another level")
            "#,
        )
        .exec()
        .unwrap();
        assert!(SCRIPT.starts_with(SCRIPT_MARK));
    }

    #[test]
    fn the_level_gets_the_script_only_with_areas_and_without_one_of_its_own() {
        let top = std::env::temp_dir().join(format!("agentic-labels-{}", std::process::id()));
        std::fs::remove_dir_all(&top).ok();
        let (dir, out) = (top.join("project"), top.join("out"));
        std::fs::create_dir_all(dir.join("level")).unwrap();
        let w = three();
        let script = out.join(SCRIPT_FILE);
        let export = || crate::level::export(&w.read(), &dir, &out, "l").unwrap();
        let written = || std::fs::read_to_string(&script).ok();

        export();
        assert_eq!(written().as_deref(), Some(SCRIPT));
        assert!(out.join(FILE).is_file());
        // An earlier export that was imported again brought an older one along.
        std::fs::write(dir.join("level").join(SCRIPT_FILE), SCRIPT_MARK).unwrap();
        export();
        assert_eq!(written().as_deref(), Some(SCRIPT));
        change(&w, "a", &[], &["Sontplein".into()]).unwrap();
        export();
        assert_eq!(written(), None);

        std::fs::write(dir.join("level").join(SCRIPT_FILE), "-- theirs").unwrap();
        let last = w.read().rev;
        w.write().undo(last, "a").unwrap();
        export();
        assert_eq!(written().as_deref(), Some("-- theirs"));
        std::fs::remove_dir_all(&top).ok();
    }

    #[test]
    fn a_label_keeps_what_is_not_given_and_can_be_undone() {
        let w = three();
        let note = Set {
            note: Some("cafés".into()),
            ..set("sontplein")
        };
        let done = change(&w, "b", &[note], &[]).unwrap();
        assert_eq!(done.set[0].kind(), "area");
        assert_eq!(done.set[0].note, "cafés");
        change(&w, "b", &[], &["tower".into()]).unwrap();
        assert_eq!(read(&w.read()).unwrap().len(), 2);
        let last = w.read().rev;
        w.write().undo(last, "b").unwrap();
        assert_eq!(read(&w.read()).unwrap().len(), 3);
        assert!(change(&w, "b", &[set("new")], &[]).is_err(), "no place");
        assert!(change(&w, "b", &[], &["nothing".into()]).is_err());
        let two = Set {
            spot: Some(vec![0., 0.]),
            area: Some(vec![]),
            ..set("x")
        };
        assert!(change(&w, "b", &[two], &[]).is_err());
    }
}
