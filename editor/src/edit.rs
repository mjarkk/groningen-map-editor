//! Finding and changing objects, as agents ask for it.

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::sync::Arc;

use anyhow::{Context, Result, bail};
use glam::Vec3;
use rayon::prelude::*;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::build::{self, Cut};
use crate::geom::{Caster, inside};
use crate::labels;
use crate::model::{COLLISION_DETAIL, Draft, Object, Part, Shape, World, bounds, now};

/// Which objects. All conditions given must hold.
#[derive(Clone, Debug, Default, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Filter {
    /// Object numbers.
    pub ids: Option<Vec<u64>>,
    /// Middle of a circle: [x, y]. Needs `radius`.
    pub near: Option<[f32; 2]>,
    /// Metres.
    pub radius: Option<f32>,
    /// Area as [[x, y], ...].
    pub polygon: Option<Vec<[f32; 2]>>,
    /// Part of the shape name, e.g. "lamp".
    pub shape: Option<String>,
    /// Exact BeamNG class: TSStatic (models), DecalRoad (AI roads), WaterBlock, SpotLight, PointLight, SpawnSphere.
    pub class: Option<String>,
    /// Part of the object's own name.
    pub name: Option<String>,
    /// Part of the scene tree folder, e.g. "sontplein_props".
    pub group: Option<String>,
    /// A label (see the tool `labels`): inside that area, along that street or around that spot.
    pub label: Option<String>,
    /// Name of the material the shape must have.
    pub material: Option<String>,
    /// Agent that changed it last.
    pub by: Option<String>,
    /// Changed after this change number.
    pub since: Option<u64>,
    /// True: only what `cut` leaves alone, which is models placed more than once, lights, water and AI roads. Together with
    /// `polygon` this clears an area after a `cut` with `delete`, without touching merged pieces that reach outside.
    #[serde(default)]
    pub repeated: bool,
}

impl Filter {
    pub fn is_empty(&self) -> bool {
        self.ids.is_none()
            && self.near.is_none()
            && self.polygon.is_none()
            && self.shape.is_none()
            && self.class.is_none()
            && self.name.is_none()
            && self.group.is_none()
            && self.label.is_none()
            && self.material.is_none()
            && self.by.is_none()
            && self.since.is_none()
    }

    pub fn find<'a>(&self, world: &'a World) -> Result<Vec<&'a Arc<Object>>> {
        if self.near.is_some() != self.radius.is_some() {
            bail!("`near` and `radius` belong together");
        }
        let uses = match self.repeated {
            true => uses(world),
            false => HashMap::new(),
        };
        let label = match &self.label {
            Some(name) => Some(labels::find(&labels::read(world)?, name)?.clone()),
            None => None,
        };
        let has = |part: &Option<String>, whole: &str| {
            part.as_ref()
                .is_none_or(|p| whole.to_lowercase().contains(&p.to_lowercase()))
        };
        let matches = |o: &Arc<Object>| {
            let at = || {
                // Pieces of ground and buildings stand at the origin of their cell, not where they are.
                let (c, _) = world.sphere(o);
                match o.shape {
                    Some(_) => [c.x, c.y],
                    None => [o.pos[0] as f32, o.pos[1] as f32],
                }
            };
            self.class.as_ref().is_none_or(|c| c == &*o.class)
                && self.by.as_ref().is_none_or(|b| b == &*o.by)
                && self.since.is_none_or(|s| o.rev > s)
                && (!self.repeated || o.shape.as_ref().is_none_or(|s| uses[s] > 1))
                && has(&self.shape, o.shape.as_deref().unwrap_or(""))
                && has(&self.name, &o.name)
                && has(&self.group, &o.group)
                && self.near.zip(self.radius).is_none_or(|(n, r)| {
                    let p = at();
                    (p[0] - n[0]).hypot(p[1] - n[1]) <= r
                })
                && self.polygon.as_ref().is_none_or(|poly| {
                    let p = at();
                    inside(poly, p[0], p[1])
                })
                && label.as_ref().is_none_or(|l| {
                    let p = at();
                    l.holds(p[0], p[1])
                })
                && self.material.as_ref().is_none_or(|m| {
                    world
                        .shape_of(o)
                        .is_some_and(|s| s.parts.iter().any(|p| p.material == *m))
                })
        };
        match &self.ids {
            Some(ids) => {
                let mut out = vec![];
                let mut seen = HashSet::new();
                for id in ids.iter().filter(|id| seen.insert(**id)) {
                    let o = world
                        .objects
                        .get(id)
                        .with_context(|| format!("there is no object {id}"))?;
                    if matches(o) {
                        out.push(o);
                    }
                }
                Ok(out)
            }
            None => Ok(world.objects.values().filter(|o| matches(o)).collect()),
        }
    }
}

/// How many times every shape is placed.
fn uses(world: &World) -> HashMap<&Arc<str>, usize> {
    let mut uses = HashMap::new();
    let shapes = world.objects.values().filter_map(|o| o.shape.as_ref());
    shapes.for_each(|s| *uses.entry(s).or_default() += 1);
    uses
}

#[derive(Clone, Copy, Debug, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum Do {
    Add,
    Copy,
    Set,
    Delete,
}

#[derive(Clone, Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Op {
    /// add: a new object. copy: a new object like `which`. set: change the objects in `which`. delete: remove them.
    #[serde(rename = "do")]
    pub what: Do,
    /// The objects to copy, set or delete. For copy it must be exactly one.
    #[serde(default)]
    pub which: Filter,
    /// Change number you last saw for these objects. When given, the edit is refused if someone changed them since.
    pub rev: Option<u64>,
    /// How many objects you expect `which` to match; the edit is refused when it differs. Use it for bulk edits.
    pub expect: Option<usize>,
    /// Shape name, as `find` or `shape` gives it.
    pub shape: Option<String>,
    /// BeamNG class for `add`; default TSStatic, or DecalRoad when `nodes` is given.
    pub class: Option<String>,
    /// [x, y, z] in metres.
    pub pos: Option<[f64; 3]>,
    /// Shift by [x, y, z].
    pub shift: Option<[f64; 3]>,
    /// Put it on the surface below its position (looks from 3 m above).
    #[serde(default)]
    pub on_ground: bool,
    /// Degrees counter-clockwise from above. Removes any tilt.
    pub yaw: Option<f64>,
    /// Turn by this many degrees, keeping a tilt.
    pub turn: Option<f64>,
    /// [x, y, z] factors.
    pub scale: Option<[f64; 3]>,
    pub name: Option<String>,
    /// Scene tree folder; new objects get the folder of others with the same shape. A name alone becomes
    /// `main/MissionGroup/generated/<name>`: the game loads nothing outside `main/MissionGroup`.
    pub group: Option<String>,
    /// Centre line of a road: [[x, y, z, width], ...].
    pub nodes: Option<Vec<[f64; 4]>>,
    /// Other BeamNG fields to set, e.g. {"collisionType": "None"} or {"lanesLeft": 1}; null removes a field.
    pub fields: Option<Map<String, Value>>,
}

pub struct Edited {
    pub rev: u64,
    pub added: Vec<u64>,
    pub changed: usize,
    pub deleted: usize,
    pub middle: Vec3,
    pub notes: Vec<String>,
    /// Not deleted, with the number of the `keep`.
    pub spared: Vec<(usize, u64)>,
}

fn times(a: [f64; 9], z_degrees: f64) -> [f64; 9] {
    let (s, c) = z_degrees.to_radians().sin_cos();
    let mut out = a;
    for i in [0, 3, 6] {
        (out[i], out[i + 1]) = (a[i] * c - a[i + 1] * s, a[i] * s + a[i + 1] * c);
    }
    out
}

fn new_object(world: &World, op: &Op) -> Result<Object> {
    let class = op.class.clone().unwrap_or_else(|| {
        if op.nodes.is_some() {
            "DecalRoad".into()
        } else {
            "TSStatic".into()
        }
    });
    if class == "TSStatic" && op.shape.is_none() {
        bail!("a model needs a `shape`");
    }
    // Same collision and folder as the copies that are already there.
    let like = world.objects.values().find(|o| match &op.shape {
        Some(s) => o.shape.as_deref() == Some(s),
        None => *o.class == *class,
    });
    let mut fields = like.map(|o| o.fields()).unwrap_or_default();
    for own in ["persistentId", "signalInstance", "_no_position"] {
        fields.remove(own);
    }
    if class == "TSStatic" && like.is_none() {
        fields.insert("collisionType".into(), "Visible Mesh Final".into());
        fields.insert("decalType".into(), "None".into());
        fields.insert("useInstanceRenderData".into(), true.into());
    }
    if class == "DecalRoad" && like.is_none() {
        fields = serde_json::from_str(crate::assemble::ROAD)?;
    }
    let pos = match (op.pos, op.nodes.as_ref().and_then(|n| n.first())) {
        (Some(p), _) => p,
        (None, Some(n)) => [n[0], n[1], n[2]],
        _ => bail!("a new object needs `pos`"),
    };
    Ok(Object {
        id: 0,
        class: class.into(),
        group: like.map_or("main/MissionGroup/generated/agents".into(), |o| {
            o.group.clone()
        }),
        name: String::new(),
        pos,
        rot: None,
        scale: None,
        shape: None,
        nodes: vec![],
        extra: serde_json::to_string(&fields)?,
        tile: None,
        rev: 0,
        by: "".into(),
        why: "".into(),
        at: 0,
    })
}

/// What external users may make and write to. Their map is played on the owner's computer, and BeamNG runs what some
/// objects hold: it pastes the `luaFunction` of a BeamNGTrigger into Lua, for one.
const GUEST_CLASSES: [&str; 9] = [
    "TSStatic",
    "DecalRoad",
    "River",
    "MeshRoad",
    "WaterBlock",
    "WaterPlane",
    "SpotLight",
    "PointLight",
    "SpawnSphere",
];
/// Parts of the names of fields that hold code, say what is spawned or name a file.
const GUEST_NOT_FIELDS: [&str; 7] = [
    "script", "command", "function", "lua", "class", "spawn", "file",
];
/// Metres of road an external user may draw at once; the checks walk along all of it.
const GUEST_ROAD: f64 = 100_000.0;

/// Refuses what an external user may not do to this object. Moving and deleting others is allowed.
fn guest_may(op: &Op, o: &Object) -> Result<()> {
    let writes = !matches!(op.what, Do::Set)
        || op.fields.is_some()
        || op.name.is_some()
        || op.group.is_some()
        || op.nodes.is_some()
        || op.shape.is_some();
    if writes && !GUEST_CLASSES.contains(&&*o.class) {
        bail!(
            "external users cannot make or write to a {}; only {}",
            o.class,
            GUEST_CLASSES.join(", ")
        );
    }
    for key in op.fields.iter().flatten().map(|(k, _)| k) {
        // The game does not mind the case of a field name.
        let low = key.to_ascii_lowercase();
        if GUEST_NOT_FIELDS.iter().any(|w| low.contains(w)) {
            bail!("external users cannot set {key}: BeamNG may run it, or read a file by it");
        }
    }
    let plain = |c: char| c.is_alphanumeric() || " _-.".contains(c);
    if op.name.as_ref().is_some_and(|n| !n.chars().all(plain)) {
        bail!("a name holds letters, digits, spaces, `_`, `-` and `.`");
    }
    let along = |w: &[[f64; 4]]| {
        (0..3)
            .map(|i| (w[1][i] - w[0][i]).powi(2))
            .sum::<f64>()
            .sqrt()
    };
    if op
        .nodes
        .as_ref()
        .is_some_and(|n| n.windows(2).map(along).sum::<f64>() > GUEST_ROAD)
    {
        bail!("a road of more than {} km", GUEST_ROAD / 1000.0);
    }
    Ok(())
}

/// The game loads only what lies below `main/MissionGroup`; a shorter name gets the rest of the path.
fn folder(group: &str) -> Result<String> {
    const TOP: &str = "main/MissionGroup";
    let g = group.trim_matches('/');
    let wrong = |p: &str| {
        let odd = |c: char| c.is_control() || c == '\\' || c == ':';
        p.is_empty() || p == "." || p == ".." || p.len() > 100 || p.contains(odd)
    };
    if g.split('/').any(wrong) || g.split('/').count() > 10 {
        bail!("{group:?} is no folder of the scene tree; give a name, or {TOP}/generated/<name>");
    }
    let below = g.strip_prefix("main/").unwrap_or(g);
    Ok(match below.split('/').next() {
        Some("MissionGroup") => format!("main/{below}"),
        _ if below != g || g == "main" => {
            bail!("the game does not load {g}; use {TOP}/generated/<name>")
        }
        Some("generated" | "manual") => format!("{TOP}/{g}"),
        _ => format!("{TOP}/generated/{g}"),
    })
}

fn apply(world: &World, op: &Op, o: &mut Object) -> Result<()> {
    if let Some(s) = &op.shape {
        let (known, _) = world
            .shapes
            .get_key_value(s.as_str())
            .with_context(|| format!("there is no shape {s}; search with the tool `shapes`"))?;
        o.shape = Some(known.clone());
    }
    if let Some(p) = op.pos {
        o.pos = p;
    }
    if let Some(d) = op.shift {
        (0..3).for_each(|i| o.pos[i] += d[i]);
        for n in &mut o.nodes {
            (0..3).for_each(|i| n[i] += d[i]);
        }
    }
    if let Some(y) = op.yaw {
        o.set_yaw(y);
    }
    if let Some(t) = op.turn {
        o.rot = Some(times(
            o.rot.unwrap_or([1., 0., 0., 0., 1., 0., 0., 0., 1.]),
            t,
        ));
    }
    if let Some(s) = op.scale {
        if s.iter().any(|v| !(*v > 0.0 && *v <= 1000.0)) {
            bail!("a scale lies above zero and at most at 1000");
        }
        o.scale = Some(s);
    }
    if let Some(n) = &op.name {
        o.name = n.clone();
    }
    if let Some(g) = &op.group {
        o.group = folder(g)?.into();
    }
    if let Some(n) = &op.nodes {
        if n.len() < 2 || n.iter().any(|n| n[3] <= 0.0) {
            bail!("a road needs two or more nodes, each with a width above zero");
        }
        o.nodes = n.clone();
        o.pos = [n[0][0], n[0][1], n[0][2]];
    }
    if let Some(f) = &op.fields {
        let mut all = o.fields();
        for (k, v) in f {
            let own = [
                "position",
                "rotationMatrix",
                "scale",
                "shapeName",
                "class",
                "name",
                "nodes",
            ];
            if own.contains(&k.as_str()) {
                bail!("set {k} with its own parameter, not through `fields`");
            }
            match v {
                Value::Null => all.remove(k),
                v => all.insert(k.clone(), v.clone()),
            };
        }
        o.extra = serde_json::to_string(&all)?;
    }
    if o.pos
        .iter()
        .chain(o.nodes.iter().flatten())
        .any(|v| !v.is_finite() || v.abs() > 1e5)
    {
        bail!("a position lies outside the world");
    }
    Ok(())
}

/// Applies all operations as one change, or none of them.
pub fn edit(world: &mut World, by: &str, why: &str, ops: &[Op]) -> Result<Edited> {
    edit_but(world, by, why, ops, &[])
}

/// The same, but deletes nothing that must stay.
pub fn edit_but(
    world: &mut World,
    by: &str,
    why: &str,
    ops: &[Op],
    keep: &[Keep],
) -> Result<Edited> {
    change(world, by, why, ops, keep, false)
}

/// `edit` for an external user.
pub fn edit_as_guest(world: &mut World, by: &str, why: &str, ops: &[Op]) -> Result<Edited> {
    change(world, by, why, ops, &[], true)
}

fn change(
    world: &mut World,
    by: &str,
    why: &str,
    ops: &[Op],
    keep: &[Keep],
    guest: bool,
) -> Result<Edited> {
    let merged: HashSet<Arc<str>> = match keep.is_empty() {
        true => HashSet::new(),
        false => {
            let once = uses(world).into_iter().filter(|(_, n)| *n == 1);
            once.map(|(s, _)| s.clone()).collect()
        }
    };
    let mut spared = vec![];
    let mut drafts: BTreeMap<u64, Option<Object>> = BTreeMap::new();
    let (mut added, mut notes) = (vec![], vec![]);
    let (mut changed, mut deleted) = (HashSet::new(), HashSet::new());
    let mut spoken = HashSet::new();
    for (number, op) in ops.iter().enumerate() {
        let mut work = || -> Result<()> {
            let mut targets: Vec<Object> = vec![];
            if let Do::Add = op.what {
                let mut o = new_object(world, op)?;
                o.id = world.new_id();
                added.push(o.id);
                targets.push(o);
            } else {
                if op.which.is_empty() {
                    bail!("say which objects with `which`");
                }
                let found = op.which.find(world)?;
                if let Some(n) = op.expect.filter(|n| *n != found.len()) {
                    bail!(
                        "`which` matches {} objects, not the {n} you expected",
                        found.len()
                    );
                }
                if found.is_empty() {
                    bail!("`which` matches nothing");
                }
                for o in &found {
                    if let Some(rev) = op.rev.filter(|r| o.rev > *r) {
                        bail!(
                            "object {} was changed by {} in change {} ({}), after the {rev} you saw; look again with `find`",
                            o.id,
                            o.by,
                            o.rev,
                            o.why
                        );
                    }
                    let age = now().saturating_sub(o.at);
                    if *o.by != *by && *o.by != *"import" && age < 1800 && spoken.insert(o.rev) {
                        notes.push(format!(
                            "note: {} changed object {} {} min ago: {}",
                            o.by,
                            o.id,
                            age / 60,
                            o.why
                        ));
                    }
                }
                let copies: Vec<Object> = found
                    .iter()
                    .map(|o| {
                        drafts
                            .get(&o.id)
                            .cloned()
                            .flatten()
                            .unwrap_or_else(|| (***o).clone())
                    })
                    .collect();
                match op.what {
                    Do::Delete => {
                        for o in copies {
                            let merged = o.shape.as_ref().is_some_and(|s| merged.contains(s));
                            let keepers = keep.iter().enumerate();
                            let keepers = keepers.filter(|(_, k)| k.holds(world, &o, merged));
                            let before = spared.len();
                            spared.extend(keepers.map(|(i, _)| (i, o.id)));
                            if spared.len() > before {
                                continue;
                            }
                            deleted.insert(o.id);
                            drafts.insert(o.id, None);
                        }
                    }
                    Do::Copy => {
                        let [o] = &copies[..] else {
                            bail!("copy takes one object, `which` matches {}", copies.len())
                        };
                        let mut o = o.clone();
                        let mut f = o.fields();
                        f.remove("persistentId");
                        o.extra = serde_json::to_string(&f)?;
                        o.id = world.new_id();
                        added.push(o.id);
                        targets.push(o);
                    }
                    _ => {
                        changed.extend(copies.iter().map(|o| o.id));
                        targets = copies;
                    }
                }
            }
            for mut o in targets {
                if guest {
                    guest_may(op, &o)?;
                }
                apply(world, op, &mut o)?;
                // Fields set one call after another must not make an object of any size.
                if guest && op.fields.is_some() && o.extra.len() > 16 << 10 {
                    bail!("object {} would have more than 16 KB of fields", o.id);
                }
                if op.on_ground {
                    let (x, y, z) = (o.pos[0] as f32, o.pos[1] as f32, o.pos[2] as f32);
                    let own = o.id;
                    let hit = Caster::around(world, x, y, 1.0, |b| b.id != own && b.collides())
                        .below(x, y, z + 3.0, |_| true)
                        .with_context(|| format!("there is no ground below ({x}, {y}, {z})"))?;
                    o.pos[2] = (hit.pos.z as f64 * 1000.0).round() / 1000.0;
                }
                drafts.insert(o.id, Some(o));
            }
            Ok(())
        };
        work().with_context(|| {
            format!(
                "operation {} of {}: nothing was changed",
                number + 1,
                ops.len()
            )
        })?;
    }
    let points: Vec<Vec3> = drafts
        .iter()
        .filter_map(|(id, o)| match o {
            Some(o) => Some(world.sphere(o).0),
            None => world.objects.get(id).map(|o| world.sphere(o).0),
        })
        .collect();
    let middle = points.iter().sum::<Vec3>() / points.len().max(1) as f32;
    let change = world.change(
        by,
        why,
        Draft {
            objects: drafts.into_iter().collect(),
            ..Default::default()
        },
    )?;
    Ok(Edited {
        rev: change.rev,
        added,
        changed: changed.len(),
        deleted: deleted.len(),
        middle,
        notes,
        spared,
    })
}

/// One line per object.
pub fn describe(world: &World, o: &Object) -> String {
    let (c, r) = world.sphere(o);
    let mut s = format!("{} {}", o.id, o.shape.as_deref().unwrap_or(&o.class));
    if !o.name.is_empty() {
        s += &format!(" \"{}\"", o.name);
    }
    s += &format!(" pos [{}, {}, {}]", o.pos[0], o.pos[1], o.pos[2]);
    if (c - o.position()).truncate().length() > 5.0 {
        s += &format!(" (middle {:.0}, {:.0})", c.x, c.y);
    }
    if o.rot.is_some() {
        s += &format!(" yaw {:.1}", o.yaw());
    }
    if let Some(k) = o.scale {
        s += &format!(" scale [{}, {}, {}]", k[0], k[1], k[2]);
    }
    s += &format!(" size {:.1} m", r * 2.0);
    if o.rev > 0 {
        s += &format!(" change {} by {}: {}", o.rev, o.by, o.why);
    }
    s
}

/// Whether `name` is `pattern`, in which every * stands for any text.
pub fn fits(pattern: &str, name: &str) -> bool {
    // Goes back only to the last *, so no pattern takes long.
    let (p, n) = (pattern.as_bytes(), name.as_bytes());
    let (mut i, mut j, mut star) = (0, 0, None);
    while j < n.len() {
        if p.get(i) == Some(&b'*') {
            star = Some((i, j));
            i += 1;
        } else if p.get(i) == Some(&n[j]) {
            (i, j) = (i + 1, j + 1);
        } else if let Some((s, from)) = star {
            (i, j, star) = (s + 1, from + 1, Some((s, from + 1)));
        } else {
            return false;
        }
    }
    p[i..].iter().all(|c| *c == b'*')
}

/// What stays, whatever is cut or deleted there. All conditions given must hold.
#[derive(Clone, Debug, Default, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Keep {
    /// What it is, for the report.
    #[serde(default)]
    pub why: String,
    /// Only these objects.
    pub ids: Option<Vec<u64>>,
    /// Only inside [[x, y], ...]; a triangle belongs to it when its middle is inside.
    pub polygon: Option<Vec<[f32; 2]>>,
    /// Lowest and highest z.
    pub z: Option<[f32; 2]>,
    /// Only these materials; * stands for any text.
    pub materials: Option<Vec<String>>,
}

impl Keep {
    /// A mistake here would only be seen when something is gone.
    pub fn check(&self, world: &World) -> Result<()> {
        if self.ids.is_none() && self.polygon.is_none() && self.materials.is_none() {
            bail!("`keep` needs `ids`, `polygon` or `materials`");
        }
        if self.polygon.as_ref().is_some_and(|p| p.len() < 3) {
            bail!("the outline of `keep` needs three points");
        }
        for id in self.ids.iter().flatten() {
            if !world.objects.contains_key(id) {
                bail!("`keep`: there is no object {id}");
            }
        }
        for m in self.materials.iter().flatten() {
            if !world.materials.keys().any(|k| fits(m, k)) {
                bail!("`keep`: there is no material {m}");
            }
        }
        Ok(())
    }

    pub fn label(&self) -> String {
        if !self.why.is_empty() {
            return self.why.clone();
        }
        let ids = self.ids.as_ref().map(|i| format!("objects {i:?}"));
        let materials = self.materials.as_ref().map(|m| m.join(", "));
        let place = self.polygon.as_ref().map(|p| {
            let (a, b) = bounds(p.iter().map(|p| Vec3::new(p[0], p[1], 0.0)));
            format!("({:.0}, {:.0}) to ({:.0}, {:.0})", a.x, a.y, b.x, b.y)
        });
        let all: Vec<String> = [ids, materials, place].into_iter().flatten().collect();
        all.join(", ")
    }

    fn covers(&self, id: u64, at: Vec3) -> bool {
        self.ids.as_ref().is_none_or(|i| i.contains(&id))
            && self
                .z
                .is_none_or(|[low, high]| (low..=high).contains(&at.z))
            && self.polygon.as_ref().is_none_or(|p| inside(p, at.x, at.y))
    }

    fn fits(&self, shape: &Shape, part: &Part) -> bool {
        let fits_one = |p: &Part| {
            let list = self.materials.as_ref();
            list.is_none_or(|l| l.iter().any(|m| fits(m, &p.material)))
        };
        match part.detail {
            // Hidden, with a material that nobody sees: it stays with what it belongs to.
            COLLISION_DETAIL => shape.parts.iter().any(fits_one),
            _ => fits_one(part),
        }
    }

    /// Whether the object may not be deleted. A merged piece stays whole when some of it must stay.
    fn holds(&self, world: &World, o: &Object, merged: bool) -> bool {
        let Some(shape) = world.shape_of(o) else {
            return self.materials.is_none() && self.covers(o.id, o.position());
        };
        let mut parts = shape.finest_parts().filter(|p| self.fits(shape, p));
        if !merged {
            return parts.next().is_some() && self.covers(o.id, world.sphere(o).0);
        }
        let xf = o.transform();
        parts.any(|p| {
            (0..p.index_count / 3).any(|t| {
                let c = shape.triangle(p, t);
                self.covers(o.id, xf.transform_point3((c[0] + c[1] + c[2]) / 3.0))
            })
        })
    }
}

/// The numbers of those that save a triangle with its middle at this point.
fn keepers(
    keep: &[Keep],
    id: u64,
    shape: &Shape,
    part: &Part,
    middle: Vec3,
) -> impl Iterator<Item = usize> {
    let all = keep.iter().enumerate();
    all.filter(move |(_, k)| k.covers(id, middle) && k.fits(shape, part))
        .map(|k| k.0)
}

#[derive(Clone, Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CutArea {
    /// Outline [[x, y], ...] in the world; a triangle belongs to it when its middle is inside.
    pub polygon: Vec<[f32; 2]>,
    /// Lowest and highest z; default everything.
    pub z: Option<[f32; 2]>,
    /// Only these materials.
    pub materials: Option<Vec<String>>,
    /// Only what is attached to the surface nearest to this point [x, y, z], e.g. one house of a row.
    pub connected_to: Option<[f32; 3]>,
    /// Only from these objects; default every model that is placed once.
    pub from: Option<Vec<u64>>,
    /// Divide triangles on the outline, so that the edge lies exactly there. For ground; name its `materials`, because a house
    /// would be cut through as well.
    #[serde(default)]
    pub exact: bool,
    /// What stays all the same. With `exact` triangles are divided on these outlines too.
    #[serde(default)]
    pub keep: Vec<Keep>,
}

/// Triangles that a cut takes, of one object and material.
#[derive(Clone, Debug, Serialize)]
pub struct Taken {
    pub material: String,
    pub triangles: usize,
    pub m2: f32,
    pub min: [f32; 3],
    pub max: [f32; 3],
}

/// Triangles that stay by `keep`.
#[derive(Clone, Copy, Debug)]
pub struct Spared {
    /// Number in the list.
    pub keep: usize,
    pub object: u64,
    pub triangles: usize,
}

pub struct CutDone {
    pub rev: u64,
    pub pieces: Vec<(u64, String, u32)>,
    /// Objects of which nothing was left.
    pub gone: usize,
    pub ragged: usize,
    /// Materials inside the outline that were not asked for.
    pub left: Vec<String>,
    /// Shapes made by a script that it no longer describes: running it again would undo the cut.
    pub unscripted: Vec<String>,
    pub spared: Vec<Spared>,
}

/// Takes triangles out of merged pieces. They become objects of their own, or disappear when `delete` is set.
///
/// This takes long for a whole district, so it works on a frozen copy of the world; [`CutPlan::commit`] puts it in.
pub fn plan_cut(
    world: &World,
    area: &CutArea,
    name: &str,
    delete: bool,
    material: Option<&str>,
) -> Result<CutPlan> {
    if let Some(m) = material
        && !world.materials.contains_key(m)
    {
        bail!("there is no material {m}; search with the tool `materials`");
    }
    if area.polygon.len() < 3 {
        bail!("the outline needs three points");
    }
    let [low, high] = area.z.unwrap_or([f32::MIN, f32::MAX]);
    let (min, max) = bounds(area.polygon.iter().map(|p| Vec3::new(p[0], p[1], 0.0)));
    let (middle, reach) = ((min + max) / 2.0, (max - min).length() / 2.0);
    let uses = uses(world);
    let mut sources: Vec<Arc<Object>> = vec![];
    for o in world.objects.values() {
        let Some(shape) = &o.shape else { continue };
        let (c, r) = world.sphere(o);
        if (c - middle).truncate().length() > r + reach {
            continue;
        }
        match &area.from {
            Some(ids) if !ids.contains(&o.id) => continue,
            Some(_) if uses[shape] > 1 => {
                bail!(
                    "shape {shape} of object {} is placed {} times; cutting would change them all",
                    o.id,
                    uses[shape]
                )
            }
            None if uses[shape] > 1 => continue,
            _ => sources.push(o.clone()),
        }
    }
    // With a starting point only the piece that has the nearest surface takes part.
    let seed = area.connected_to.map(Vec3::from);
    if let Some(p) = seed {
        let ids: HashSet<u64> = sources.iter().map(|o| o.id).collect();
        let caster = Caster::around(world, p.x, p.y, 1.0, |o| ids.contains(&o.id));
        let nearest = [Vec3::X, -Vec3::X, Vec3::Y, -Vec3::Y, Vec3::Z, -Vec3::Z]
            .into_iter()
            .filter_map(|d| {
                caster.cast(p - d * 0.05, d, 5.0, |o| {
                    area.materials.is_none()
                        || world.shape_of(o).is_some_and(|s| {
                            s.parts.iter().any(|q| {
                                area.materials
                                    .as_ref()
                                    .is_some_and(|m| m.contains(&q.material))
                            })
                        })
                })
            })
            .min_by(|a, b| a.distance.total_cmp(&b.distance))
            .context("there is no surface within 5 m of `connected_to`")?;
        sources.retain(|o| o.id == nearest.object);
    }
    // Judged for every source, so that the materials are known also where nothing was taken.
    let judged: Vec<(Option<Cut>, BTreeSet<String>, Vec<usize>)> = sources
        .par_iter()
        .map(|o| {
            let Some(shape) = world.shape_of(o) else {
                return (None, BTreeSet::new(), vec![]);
            };
            let xf = o.transform();
            let local = seed.map(|p| xf.inverse().transform_point3(p));
            let left = RefCell::new(BTreeSet::new());
            let spared = RefCell::new(vec![0; area.keep.len()]);
            let named = |p: &Part| {
                let list = area.materials.as_ref();
                list.is_none_or(|l| l.contains(&p.material))
            };
            let mut divided: Option<Shape> = None;
            for k in area.keep.iter().filter(|_| area.exact) {
                let Some(line) = &k.polygon else { continue };
                let now = divided.as_ref().unwrap_or(shape);
                let next = build::divide(now, xf, line, |p, c| {
                    let (a, b) = (c[0].min(c[1]).min(c[2]), c[0].max(c[1]).max(c[2]));
                    let near = a.x <= max.x && a.y <= max.y && b.x >= min.x && b.y >= min.y;
                    near && named(p) && k.fits(now, p)
                });
                divided = next.or(divided);
            }
            if area.exact {
                let now = divided.as_ref().unwrap_or(shape);
                let next = build::divide(now, xf, &area.polygon, |p, c| {
                    let middle = (c[0] + c[1] + c[2]) / 3.0;
                    named(p) && keepers(&area.keep, o.id, now, p, middle).next().is_none()
                });
                divided = next.or(divided);
            }
            let shape = divided.as_ref().unwrap_or(shape);
            let finest = shape.finest();
            let done = build::cut(shape, shape.name.clone(), local, material, |part, t| {
                let m = xf.transform_point3((t[0] + t[1] + t[2]) / 3.0);
                if m.z < low || m.z > high || !inside(&area.polygon, m.x, m.y) {
                    return false;
                }
                if !named(part) {
                    if !left.borrow().contains(&part.material) {
                        left.borrow_mut().insert(part.material.clone());
                    }
                    return false;
                }
                let mut free = true;
                for i in keepers(&area.keep, o.id, shape, part, m) {
                    free = false;
                    spared.borrow_mut()[i] += (part.detail == finest) as usize;
                }
                free
            });
            (done, left.into_inner(), spared.into_inner())
        })
        .collect();
    let mut plan = CutPlan {
        cuts: vec![],
        delete,
        left: BTreeSet::new(),
        spared: vec![],
    };
    for (o, (done, left, spared)) in sources.into_iter().zip(judged) {
        plan.left.extend(left);
        let spared = spared.into_iter().enumerate().filter(|(_, n)| *n > 0);
        plan.spared.extend(spared.map(|(keep, triangles)| Spared {
            keep,
            object: o.id,
            triangles,
        }));
        let Some(mut cut) = done else { continue };
        let shape = world.shape_of(&o).context("shape is gone")?.clone();
        let name = free_shape_name(world, &format!("cut_{name}_{}", plan.cuts.len() + 1));
        cut.piece.name = name.into();
        plan.cuts.push((o, shape, cut));
    }
    Ok(plan)
}

pub struct CutPlan {
    /// Object, its shape as it was, and the two halves.
    cuts: Vec<(Arc<Object>, Arc<Shape>, Cut)>,
    delete: bool,
    left: BTreeSet<String>,
    pub spared: Vec<Spared>,
}

impl CutPlan {
    pub fn is_empty(&self) -> bool {
        self.cuts.is_empty()
    }

    /// What it takes from every object.
    pub fn takes(&self) -> impl Iterator<Item = (&Arc<Object>, Vec<Taken>)> {
        self.cuts.iter().map(|(o, _, cut)| {
            let (xf, piece) = (o.transform(), &cut.piece);
            let taken = piece.finest_parts().map(|p| {
                let corners = |t| piece.triangle(p, t).map(|v| xf.transform_point3(v));
                let all = || (0..p.index_count / 3).map(corners);
                let (min, max) = bounds(all().flatten());
                Taken {
                    material: p.material.clone(),
                    triangles: p.index_count as usize / 3,
                    m2: all()
                        .map(|c| (c[1] - c[0]).cross(c[2] - c[0]).length() / 2.0)
                        .sum(),
                    min: min.into(),
                    max: max.into(),
                }
            });
            (o, taken.collect())
        })
    }

    /// None, changing nothing, when somebody changed one of the objects or shapes since; then make a new plan.
    pub fn commit(self, world: &mut World, by: &str, why: &str) -> Result<Option<CutDone>> {
        let still = self.cuts.iter().all(|(o, shape, cut)| {
            world.objects.get(&o.id) == Some(o)
                && world.shape_of(o).is_some_and(|s| s.hash == shape.hash)
                && (self.delete || !world.shapes.contains_key(&cut.piece.name))
        });
        if !still {
            return Ok(None);
        }
        let mut draft = Draft::default();
        let (mut pieces, mut ragged, mut unscripted, mut gone) = (vec![], 0, vec![], 0);
        for (o, shape, cut) in self.cuts {
            ragged += cut.ragged;
            match cut.rest.parts.is_empty() {
                true => {
                    gone += 1;
                    draft.objects.push((o.id, None));
                }
                false => {
                    if shape.script.is_some() {
                        unscripted.push(shape.name.to_string());
                    }
                    draft.shapes.push((shape.name.clone(), Some(cut.rest)));
                    // Marks the object as changed, so that others see who was here.
                    draft.objects.push((o.id, Some((*o).clone())));
                }
            }
            let id = world.new_id();
            let key = cut.piece.name.clone();
            pieces.push((id, key.to_string(), cut.piece.triangles()));
            if !self.delete {
                let mut own = (*o).clone();
                let mut f = own.fields();
                f.remove("persistentId");
                own.extra = serde_json::to_string(&f).unwrap_or(own.extra);
                own.name = String::new();
                own.shape = Some(key.clone());
                draft.objects.push((id, Some(own)));
                draft.shapes.push((key, Some(cut.piece)));
            }
        }
        Ok(Some(CutDone {
            rev: world.change(by, why, draft)?.rev,
            pieces,
            gone,
            ragged,
            left: self.left.into_iter().collect(),
            unscripted,
            spared: self.spared,
        }))
    }
}

pub fn free_shape_name(world: &World, name: &str) -> String {
    let clean: String = name
        .chars()
        .take(80)
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
                c
            } else {
                '_'
            }
        })
        .collect();
    let path = format!("art/agents/{clean}.dae");
    if !world.shapes.contains_key(path.as_str()) {
        return path;
    }
    (2..)
        .map(|n| format!("art/agents/{clean}_{n}.dae"))
        .find(|p| !world.shapes.contains_key(p.as_str()))
        .unwrap()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::build::run_script;
    use serde_json::json;

    fn world() -> World {
        let mut w = World {
            level: "l".into(),
            ..Default::default()
        };
        let shape = |n: &str, s: &str| {
            let made = run_script(n.into(), s, &json!({}), Vec3::ZERO, None, &|_| true).unwrap();
            (Arc::from(n), Some(made))
        };
        let shapes = vec![
            shape("ground", "mat('g') box{at={0,0,-1},size={100,100,1}}"),
            shape("post", "mat('p') box{at={0,0,0},size={0.2,0.2,2}}"),
        ];
        w.commit(
            "import",
            "",
            Draft {
                shapes,
                ..Default::default()
            },
        );
        edit(
            &mut w,
            "a",
            "",
            &[op(
                json!({"do": "add", "shape": "ground", "pos": [0, 0, 5]}),
            )],
        )
        .unwrap();
        w
    }

    fn op(v: Value) -> Op {
        serde_json::from_value(v).unwrap()
    }

    #[test]
    fn a_new_object_can_drop_to_the_ground() {
        let mut w = world();
        let e = edit(
            &mut w,
            "a",
            "",
            &[op(
                json!({"do": "add", "shape": "post", "pos": [3, 3, 6], "on_ground": true}),
            )],
        );
        assert_eq!(w.objects[&e.unwrap().added[0]].pos, [3.0, 3.0, 5.0]);
    }

    #[test]
    fn external_users_plant_nothing_the_game_runs() {
        let mut w = world();
        let add = |class: &str, more: Value| {
            let mut v = json!({"do": "add", "class": class, "pos": [3, 3, 5]});
            v.as_object_mut()
                .unwrap()
                .extend(more.as_object().unwrap().clone());
            op(v)
        };
        for bad in [
            add("BeamNGTrigger", json!({})),
            add("Prefab", json!({})),
            add(
                "SpawnSphere",
                json!({"fields": {"spawnScript": "echo(1);"}}),
            ),
            add(
                "TSStatic",
                json!({"shape": "post", "fields": {"LuaFunction": "x"}}),
            ),
            add(
                "TSStatic",
                json!({"shape": "post", "fields": {"className": "x"}}),
            ),
            add(
                "TSStatic",
                json!({"shape": "post", "name": "a\"}) os.exit()"}),
            ),
        ] {
            assert!(
                edit_as_guest(&mut w, "eve/a", "", &[bad.clone()]).is_err(),
                "{bad:?}"
            );
        }
        // The owner's own agents may make a trigger; a guest may then delete it, but not fill it.
        let id = edit(&mut w, "a", "", &[add("BeamNGTrigger", json!({}))])
            .unwrap()
            .added[0];
        let on = |what: &str, more: Value| {
            let mut v = json!({"do": what, "which": {"ids": [id, id]}});
            v.as_object_mut()
                .unwrap()
                .extend(more.as_object().unwrap().clone());
            [op(v)]
        };
        for bad in [
            on("set", json!({"fields": {"luaFunction": "x"}})),
            on("set", json!({"name": "x"})),
            on("copy", json!({})),
        ] {
            assert!(edit_as_guest(&mut w, "eve/a", "", &bad).is_err(), "{bad:?}");
        }
        edit_as_guest(&mut w, "eve/a", "", &on("set", json!({"shift": [1, 0, 0]}))).unwrap();
        edit_as_guest(&mut w, "eve/a", "", &on("delete", json!({}))).unwrap();
        let fine = add("TSStatic", json!({"shape": "post", "name": "post 1"}));
        edit_as_guest(&mut w, "eve/a", "", &[fine]).unwrap();
    }

    #[test]
    fn no_pattern_takes_long() {
        assert!(fits("a*b*c", "axxbxxbc") && fits("*", "") && fits("ab", "ab"));
        assert!(!fits("a*b", "abc") && !fits("a", "ab"));
        assert!(!fits(&"*a".repeat(100_000), &"a".repeat(200)));
        assert!(fits(&"*".repeat(1_000_000), "a"));
    }

    #[test]
    fn a_group_always_lies_where_the_game_loads_it() {
        let mut w = world();
        let mut put = |group: &str| {
            let add = json!({"do": "add", "shape": "post", "pos": [3, 3, 5], "group": group});
            let e = edit(&mut w, "a", "", &[op(add)])?;
            anyhow::Ok(w.objects[&e.added[0]].group.to_string())
        };
        let full = "main/MissionGroup/generated/sills";
        for g in [
            "sills",
            "/sills/",
            "generated/sills",
            "MissionGroup/generated/sills",
            full,
        ] {
            assert_eq!(put(g).unwrap(), full, "{g}");
        }
        assert_eq!(put("a/b").unwrap(), "main/MissionGroup/generated/a/b");
        assert_eq!(put("main/MissionGroup").unwrap(), "main/MissionGroup");
        for g in ["", "/", "main", "main/sills", "a//b", "../sills"] {
            assert!(put(g).is_err(), "{g}");
        }
    }

    #[test]
    fn clearing_an_area_spares_merged_pieces() {
        let mut w = world();
        let add = |x: i32| op(json!({"do": "add", "shape": "post", "pos": [x, 0, 5]}));
        edit(&mut w, "a", "", &[add(1), add(80)]).unwrap();
        let area = json!([[-9, -9], [9, -9], [9, 9], [-9, 9]]);
        let clear = op(json!({"do": "delete", "which": {"polygon": area, "repeated": true}}));
        assert_eq!(edit(&mut w, "a", "", &[clear]).unwrap().deleted, 1);
        assert!(
            w.objects
                .values()
                .any(|o| o.shape.as_deref() == Some("ground"))
        );
    }

    #[test]
    fn a_failing_operation_changes_nothing() {
        let mut w = world();
        let before = (w.rev, w.objects.len());
        let ops = [
            op(json!({"do": "add", "shape": "post", "pos": [1, 1, 5]})),
            op(json!({"do": "delete", "which": {"ids": [999]}})),
        ];
        assert!(edit(&mut w, "a", "", &ops).is_err());
        assert_eq!((w.rev, w.objects.len()), before);
    }

    #[test]
    fn an_outdated_view_is_refused_and_a_fresh_one_gets_a_note() {
        let mut w = world();
        let add = op(json!({"do": "add", "shape": "post", "pos": [1, 1, 5]}));
        let e = edit(&mut w, "a", "place", &[add]).unwrap();
        let id = e.added[0];
        edit(
            &mut w,
            "b",
            "nudge",
            &[op(
                json!({"do": "set", "which": {"ids": [id]}, "shift": [1, 0, 0]}),
            )],
        )
        .unwrap();
        let stale =
            op(json!({"do": "set", "which": {"ids": [id]}, "rev": e.rev, "shift": [1, 0, 0]}));
        assert!(edit(&mut w, "a", "", &[stale]).is_err());
        let blind = op(json!({"do": "set", "which": {"ids": [id]}, "turn": 90}));
        let e = edit(&mut w, "a", "", &[blind]).unwrap();
        assert!(e.notes[0].contains("nudge"), "{:?}", e.notes);
        assert_eq!(w.objects[&id].yaw().round(), 90.0);
    }

    #[test]
    fn a_piece_can_be_cut_out_of_the_ground() {
        let mut w = world();
        let before = w.objects.len();
        let area = CutArea {
            polygon: vec![[-60., -60.], [60., -60.], [60., 60.], [-60., 60.]],
            z: Some([4.9, 5.1]),
            materials: None,
            connected_to: None,
            from: None,
            exact: false,
            keep: vec![],
        };
        let plan = plan_cut(&w, &area, "top", false, None).unwrap();
        let done = plan.commit(&mut w, "a", "").unwrap().unwrap();
        assert_eq!(done.pieces[0].2, 2);
        assert_eq!(w.objects.len(), before + 1);
        assert_eq!(done.unscripted, ["ground"]);
        assert!(w.shapes["ground"].script.is_none());
        w.undo(done.rev, "a").unwrap();
        assert_eq!(w.shapes["ground"].triangles(), 12);
        assert!(w.shapes["ground"].script.is_some());
    }
}
