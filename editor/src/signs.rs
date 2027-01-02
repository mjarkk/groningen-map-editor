//! Signs. An object of the kind `sign` names its design and has its own values. The designs are on the server; here is the copy of this computer,
//! and the models that the program makes from them.
//!
//! These models are in no tile, as automatic ground: [`World::signs`] has them beside the map and not in it. So a changed design is no change of
//! the map, and the same map gives the same files whatever designs are known here. What shows an object asks [`World::model_of`].

mod model;
mod picture;

use std::collections::{BTreeMap, HashMap};
use std::path::Path;
use std::sync::Arc;

use anyhow::{Context, Result, anyhow, bail};
use rayon::prelude::*;
use serde::Deserialize;
use serde_json::{Map, Value, json};
use shared::api::{Code, LONGEST_NAME, PutSign, SignState, SignVersion};
use shared::signs::draw::draw;
use shared::signs::{Design, Given, Input, Takes, Values, check_name};
use shared::tile::AUTOMATIC_SIGNS as FOLDER;

use crate::model::{Fnv, Kind, Object, Shape, World, now};
use crate::online::Online;
use crate::remote::Refused;
use crate::session::Session;
use crate::store::write_atomic;

pub use model::material;
pub use picture::picture;

/// Metres from the ground to the lower edge of a sheet. Higher is a mistake.
const HIGHEST: f64 = 30.0;

/// A design as it is known here.
#[derive(Debug)]
pub struct Known {
    pub version: u32,
    pub by: String,
    /// By the clock of this computer.
    pub at: u64,
    pub retired: bool,
    /// As the server gave it.
    pub json: Value,
    /// Or why this program cannot use it: another design may be newer than the program.
    pub design: Result<Design, String>,
}

impl Known {
    /// Somebody else made it. None when it has no name that a sign can ask for.
    fn taken(s: SignState, server_now: u64) -> Option<(String, Self)> {
        check_name(&s.name).ok()?;
        let plain = |c: char| if c.is_control() { ' ' } else { c };
        let known = Self {
            version: s.version,
            by: s.by.chars().map(plain).take(LONGEST_NAME).collect(),
            at: now().saturating_sub(server_now.saturating_sub(s.at)),
            retired: s.retired,
            design: Design::read(&s.design),
            json: s.design,
        };
        Some((s.name, known))
    }

    /// Two answers may give another time for the same.
    fn same(&self, other: &Self) -> bool {
        (self.version, self.retired, &self.by, &self.json) == (other.version, other.retired, &other.by, &other.json)
    }
}

pub type Designs = BTreeMap<String, Arc<Known>>;

fn taken(all: Vec<SignState>, server_now: u64) -> Designs {
    all.into_iter().filter_map(|s| Known::taken(s, server_now)).map(|(name, known)| (name, Arc::new(known))).collect()
}

/// What was last heard from the server. Nothing when it cannot be read: then signs show what they are once the server is there.
pub fn kept(file: &Path) -> Designs {
    let read = || -> Option<Vec<SignState>> { serde_json::from_slice(&std::fs::read(file).ok()?).ok() };
    taken(read().unwrap_or_default(), now())
}

fn keep(file: &Path, designs: &Designs) -> Result<()> {
    let one = |(name, k): (&String, &Arc<Known>)| SignState {
        name: name.clone(),
        version: k.version,
        design: k.json.clone(),
        by: k.by.clone(),
        at: k.at,
        retired: k.retired,
    };
    let all: Vec<SignState> = designs.iter().map(one).collect();
    write_atomic(file, &serde_json::to_vec(&all)?)
}

/// What one sign asks for.
#[derive(Debug, Default, PartialEq)]
pub struct Asked {
    /// Empty when it names none.
    pub design: String,
    pub values: Values,
    /// Whether it has the posts of its design.
    pub posts: bool,
    pub height: Option<f64>,
}

impl Asked {
    /// Whether this is part of a text in its values.
    pub fn says(&self, part: &str) -> bool {
        let part = part.to_lowercase();
        self.values.values().any(|v| matches!(v, Given::Text(t) if t.to_lowercase().contains(&part)))
    }
}

/// None when the object is no sign.
pub fn of(o: &Object) -> Option<Asked> {
    (o.kind == Kind::Sign).then(|| asked(&o.fields()))
}

/// What the fields of a sign say.
pub fn asked(fields: &Map<String, Value>) -> Asked {
    let text = |key| fields.get(key).and_then(Value::as_str);
    Asked {
        design: text("design").unwrap_or_default().to_owned(),
        values: fields.get("values").and_then(|v| Values::deserialize(v).ok()).unwrap_or_default(),
        posts: text("posts") != Some("none"),
        height: fields.get("height").and_then(Value::as_f64).map(|h| h.clamp(0.0, HIGHEST)),
    }
}

fn quoted(v: &Given) -> String {
    match v {
        Given::Number(n) => n.to_string(),
        Given::Text(t) => Value::from(t.as_str()).to_string(),
    }
}

/// `sign street-name street="Herestraat"`. The texts are quoted, because others wrote them.
pub fn title(asked: &Asked) -> String {
    let mut all = format!("sign {}", if asked.design.is_empty() { "without a design" } else { &asked.design });
    for (name, value) in &asked.values {
        all += &format!(" {name}={}", quoted(value));
    }
    all
}

/// What stands where a design is not known: it says so, and which one it is.
fn stand_in(asked: &Asked) -> (Design, Values) {
    let text = |y: f64, height: f64, text: &str| {
        json!({"area": [20, y, 560, height * 1.6], "color": "#1c1c1c", "draw": {"kind": "text", "text": text, "height": height}})
    };
    let design = json!({
        "title": "Unknown", "size": [600, 300], "sheet": {"shape": "rect", "radius": 15}, "color": "#ffffff", "back": "same",
        "posts": {"count": 1, "height": 2000, "width": 60, "color": "#8c9096"},
        "inputs": [{"name": "design", "takes": {"kind": "text", "default": "no design"}}],
        "layers": [
            {"area": [0, 0, 600, 300], "color": "#e83e9c", "draw": {"kind": "shape", "shape": {"shape": "rect", "radius": 15}, "line": 14}},
            text(60.0, 50.0, "Unknown sign"), text(170.0, 45.0, "{design}")
        ]
    });
    let design = Design::read(&design).expect("a design of the program itself");
    let name = (!asked.design.is_empty()).then(|| ("design".to_owned(), Given::Text(asked.design.clone())));
    (design, name.into_iter().collect())
}

/// Models by their names. A name says all that the model depends on, so a model never changes.
pub type Models = HashMap<Arc<str>, Arc<Shape>>;

fn design_of<'a>(designs: &'a Designs, name: &str) -> Option<&'a Design> {
    designs.get(name)?.design.as_ref().ok()
}

fn name_of(designs: &Designs, asked: &Asked) -> Arc<str> {
    let known = designs.get(&asked.design).filter(|k| k.design.is_ok());
    let what = json!([known.map(|k| &k.json), asked.design, asked.values, asked.posts, asked.height]).to_string();
    let (mut a, mut b) = (Fnv(1), Fnv(2));
    a.write(what.as_bytes());
    b.write(what.as_bytes());
    let design = if known.is_some() { &asked.design } else { "unknown" };
    format!("{FOLDER}{design}-{:016x}{:016x}", a.0, b.0).into()
}

/// Makes those models that are not there yet.
fn make<'a>(designs: &Designs, wanted: impl Iterator<Item = (&'a Arc<str>, &'a Asked)>, there: impl Fn(&Arc<str>) -> bool) -> Models {
    /// Less is done before others would have begun.
    const MANY: usize = 8;
    let missing: HashMap<&Arc<str>, &Asked> = wanted.filter(|(name, _)| !there(name)).collect();
    let one = |(name, asked): (&Arc<str>, &Asked)| {
        let shape = match design_of(designs, &asked.design) {
            Some(d) => model::make(name.clone(), d, &asked.values, asked.posts, asked.height),
            None => {
                let (design, values) = stand_in(asked);
                model::make(name.clone(), &design, &values, asked.posts, asked.height)
            }
        };
        (name.clone(), Arc::new(shape))
    };
    match missing.len() < MANY {
        true => missing.into_iter().map(one).collect(),
        false => missing.into_par_iter().map(one).collect(),
    }
}

/// The designs, and how the signs in this map look.
#[derive(Clone, Default)]
pub struct Signs {
    designs: Arc<Designs>,
    /// With how many signs have it.
    models: HashMap<Arc<str>, (Arc<Shape>, usize)>,
    /// By the number of the object. All signs in the map are in it.
    of: HashMap<u64, Arc<Shape>>,
    /// Objects that were there before this began to follow them were looked at.
    counted: bool,
    /// Goes up when signs look different without a change of the map.
    looks: u64,
}

impl Signs {
    pub fn designs(&self) -> &Arc<Designs> {
        &self.designs
    }

    pub fn looks(&self) -> u64 {
        self.looks
    }

    /// Numbers of all signs.
    pub fn ids(&self) -> impl Iterator<Item = u64> {
        self.of.keys().copied()
    }

    /// Whether a sign looks like this model.
    pub fn has(&self, model: &str) -> bool {
        self.models.contains_key(model)
    }

    /// Brings the models of these objects up to date; None is one that is gone. True when any looks different than before.
    fn follow(&mut self, objects: Vec<(u64, Option<Asked>)>, mut ready: Models) -> bool {
        let with_name = |a: Asked| (name_of(&self.designs, &a), a);
        let named: Vec<_> = objects.into_iter().map(|(id, a)| (id, a.map(with_name))).collect();
        let wanted = named.iter().filter_map(|(_, a)| a.as_ref()).map(|(name, a)| (name, a));
        let new = make(&self.designs, wanted, |name| ready.contains_key(name) || self.models.contains_key(name));
        ready.extend(new);
        let (mut other, mut left) = (false, vec![]);
        for (id, now) in named {
            let now = now.map(|(name, _)| {
                let model = self.models.entry(name).or_insert_with_key(|name| (ready[name].clone(), 0));
                model.1 += 1;
                model.0.clone()
            });
            let after = now.as_ref().map(|n| n.name.clone());
            let before = match now {
                Some(model) => self.of.insert(id, model),
                None => self.of.remove(&id),
            };
            other |= before.as_ref().map(|b| &b.name) != after.as_ref();
            left.extend(before);
        }
        // Afterwards, because another of these signs may want a model that one of them left.
        for name in left.iter().map(|b| &b.name) {
            if let Some(model) = self.models.get_mut(name) {
                model.1 -= 1;
                if model.1 == 0 {
                    self.models.remove(name);
                }
            }
        }
        other
    }
}

impl World {
    /// What shows of an object: its model, or the one that the program made of a sign.
    pub fn model_of(&self, o: &Object) -> Option<&Arc<Shape>> {
        match o.kind {
            Kind::Sign => self.signs.of.get(&o.id),
            _ => self.shape_of(o),
        }
    }

    /// After a change of these objects.
    pub(crate) fn follow_signs(&mut self, changed: impl Iterator<Item = u64>) {
        let now = |id: u64| {
            let asked = self.objects.get(&id).and_then(|o| of(o));
            (asked.is_some() || self.signs.of.contains_key(&id)).then_some((id, asked))
        };
        let signs: Vec<_> = changed.filter_map(now).collect();
        if !signs.is_empty() {
            self.signs.follow(signs, Models::new());
        }
    }

    fn all_signs(&self) -> Vec<(u64, Option<Asked>)> {
        match self.signs.counted {
            true => self.signs.ids().map(|id| (id, self.objects.get(&id).and_then(|o| of(o)))).collect(),
            false => self.objects.values().filter_map(|o| Some((o.id, Some(of(o)?)))).collect(),
        }
    }

    /// How many signs have this design.
    pub fn signs_with(&self, design: &str) -> usize {
        self.all_signs().iter().filter(|(_, a)| a.as_ref().is_some_and(|a| a.design == design)).count()
    }

    /// The models that the signs here get when these are the designs. Making them takes longest, and needs the world only for reading.
    pub fn models_with(&self, designs: &Designs) -> Models {
        let signs: Vec<(Arc<str>, Asked)> = self.all_signs().into_iter().filter_map(|(_, a)| a).map(|a| (name_of(designs, &a), a)).collect();
        make(designs, signs.iter().map(|(name, a)| (name, a)), |name| self.signs.has(name))
    }

    /// From now on these are the designs, and all signs follow them. This is no change of the map.
    pub fn learn(&mut self, designs: Arc<Designs>, ready: Models) {
        let signs = self.all_signs();
        self.signs.designs = designs;
        self.signs.counted = true;
        if self.signs.follow(signs, ready) {
            self.signs.looks += 1;
        }
    }
}

/// `street (text, "Herestraat")`, with the value that a sign has without its own.
fn describe_input(i: &Input) -> String {
    match &i.takes {
        Takes::Text { default } => format!("{} (text, {})", i.name, Value::from(default.as_str())),
        Takes::Choice { default, options } => {
            let all: Vec<String> = options.iter().map(|o| Value::from(o.as_str()).to_string()).collect();
            format!("{} (one of {}; {})", i.name, all.join(", "), Value::from(default.as_str()))
        }
        Takes::Turn { default } => format!("{} (degrees clockwise, 0 is straight on and 90 right; {default})", i.name),
        Takes::Side { default } => format!("{} (left or right; {})", i.name, json!(default).as_str().unwrap_or_default()),
    }
}

pub fn describe_inputs(design: &Design) -> String {
    match design.inputs.is_empty() {
        true => "no values".to_owned(),
        false => design.inputs.iter().map(describe_input).collect::<Vec<_>>().join(", "),
    }
}

fn takes(what: &Takes, value: &Given) -> bool {
    match (what, value) {
        (Takes::Text { .. }, _) | (Takes::Turn { .. }, Given::Number(_)) => true,
        (Takes::Choice { options, .. }, Given::Text(t)) => options.contains(t),
        // `30` is the option "30".
        (Takes::Choice { options, .. }, Given::Number(n)) => options.contains(&n.to_string()),
        (Takes::Side { .. }, Given::Text(t)) => t == "left" || t == "right",
        _ => false,
    }
}

/// The values that a design does not take.
fn misfits(design: &Design, values: &Values) -> Vec<String> {
    let wrong = values.iter().filter_map(|(name, value)| match design.input(name) {
        None => Some(format!("it has no value {name:?}")),
        Some(i) => (!takes(&i.takes, value)).then(|| format!("{name} cannot be {}", quoted(value))),
    });
    wrong.collect()
}

/// For a sign that somebody places or changes. `new` when it did not have this design before.
pub fn check(designs: &Designs, fields: &Map<String, Value>, new: bool) -> Result<()> {
    if let Some(h) = fields.get("height").and_then(Value::as_f64).filter(|h| !(0.0..=HIGHEST).contains(h)) {
        bail!("the `height` of a sign is that of its lower edge over the ground, from 0 to {HIGHEST} m, and not {h}");
    }
    let asked = asked(fields);
    if asked.design.is_empty() {
        bail!("a sign needs a `design` in `fields`; the tool `signs` lists them");
    }
    let name = &asked.design;
    let Some(known) = designs.get(name) else {
        bail!("there is no design of signs {name:?}; search one with the tool `signs`, or make it there");
    };
    if known.retired && new {
        bail!("the design {name} is retired: it is not for new signs. Search another one with the tool `signs`");
    }
    let design = known.design.as_ref().map_err(|e| anyhow!("this program does not understand the design {name}, so it needs an update: {e}"))?;
    check_values(design, &asked.values).with_context(|| format!("the design {name}"))
}

/// Whether a design takes all of these.
pub fn check_values(design: &Design, values: &Values) -> Result<()> {
    shared::signs::check_values(values).map_err(|e| anyhow!(e))?;
    let wrong = misfits(design, values);
    if !wrong.is_empty() {
        bail!("{}. It takes {}", wrong.join(", and "), describe_inputs(design));
    }
    Ok(())
}

/// Width and height of the sheet in millimetres, after it grew for its texts.
pub fn size(design: &Design, values: &Values) -> [f64; 2] {
    draw(design, values).size
}

/// Puts what an edit gives for `values` in the fields of a sign: what it does not name stays, and null takes one away.
pub fn merge(fields: &mut Map<String, Value>, new: &Map<String, Value>) {
    let mut all = fields.get("values").and_then(Value::as_object).cloned().unwrap_or_default();
    for (k, v) in new {
        match v {
            Value::Null => all.remove(k),
            v => all.insert(k.clone(), v.clone()),
        };
    }
    match all.is_empty() {
        true => fields.remove("values"),
        false => fields.insert("values".into(), all.into()),
    };
}

/// What is wrong with signs, over the whole map: object number and what to say.
pub fn faults(world: &World) -> Vec<(u64, String)> {
    let designs = world.signs.designs();
    let mut out = vec![];
    for (id, asked) in world.objects.values().filter_map(|o| Some((o.id, of(o)?))) {
        let name = &asked.design;
        match designs.get(name).map(|k| &k.design) {
            None if name.is_empty() => out.push((id, format!("sign {id} has no design"))),
            None => out.push((id, format!("sign {id} has the design {name:?}, which is not known here"))),
            Some(Err(why)) => out.push((id, format!("sign {id} has the design {name:?}, which this program does not understand: {why}"))),
            Some(Ok(design)) => {
                let wrong = misfits(design, &asked.values);
                out.extend((!wrong.is_empty()).then(|| {
                    (id, format!("sign {id} shows what its design {name} has by itself: {}. It takes: {}", wrong.join(", and "), describe_inputs(design)))
                }));
            }
        }
    }
    out
}

/// A server from before has no such address.
fn from_an_old_server(e: anyhow::Error) -> anyhow::Error {
    match e.downcast_ref::<Refused>() {
        Some(r) if r.0.code == Code::NotFound => anyhow!("the server has no signs yet: it needs an update"),
        _ => e,
    }
}

impl Online {
    pub(crate) fn forget_signs(&self) {
        *self.signs.lock() = None;
    }
}

impl Session {
    /// Changes the list here, and shows it on all signs at once.
    fn keep_signs(&self, change: impl FnOnce(&mut Designs)) -> Result<()> {
        let world = self.world()?;
        // One after another, so that none works from a list that another is about to change.
        let _one = self.online.learning.lock();
        let before = world.read().signs.designs().clone();
        let mut all = (*before).clone();
        change(&mut all);
        for (name, known) in &mut all {
            if let Some(b) = before.get(name).filter(|b| b.same(known)) {
                *known = b.clone();
            }
        }
        if all.len() == before.len() && all.iter().zip(before.iter()).all(|(a, b)| a.0 == b.0 && Arc::ptr_eq(a.1, b.1)) {
            return Ok(());
        }
        let ready = world.read().models_with(&all);
        let all = Arc::new(all);
        world.write().learn(all.clone(), ready);
        self.online.tell();
        keep(&self.library.signs(), &all)
    }

    pub fn look_at_signs(&self) -> Result<()> {
        let answer = self.server()?.signs().map_err(from_an_old_server)?;
        self.keep_signs(|all| *all = taken(answer.signs, answer.now))
    }

    /// Asks for them again when the server says that there is another state of them. 0 is from a server that has none.
    pub(crate) fn follow_designs(&self, number: u64) -> Result<()> {
        if number == 0 || *self.online.signs.lock() == Some(number) {
            return Ok(());
        }
        self.look_at_signs()?;
        *self.online.signs.lock() = Some(number);
        Ok(())
    }

    /// Before something is made with these designs: one that is not known here may be there since a moment ago, or the program has only just started. Asks
    /// the server at most once, and when that does not answer, the check of the sign says what is missing.
    pub fn look_for_designs<'a>(&self, names: impl IntoIterator<Item = &'a str>) -> Result<()> {
        let designs = self.world()?.read().signs.designs().clone();
        if names.into_iter().any(|n| check_name(n).is_ok() && !designs.contains_key(n)) {
            self.look_at_signs().ok();
        }
        Ok(())
    }

    fn keep_design(&self, state: SignState) -> Result<u32> {
        let (version, at) = (state.version, state.at);
        // It was made this moment, and the answer does not say what time it is there.
        let one = Known::taken(state, at);
        self.keep_signs(|all| all.extend(one.map(|(name, known)| (name, Arc::new(known)))))?;
        Ok(version)
    }

    /// Makes a design, or a new version of one. `base` is the version it was made from, 0 for a new one. Gives the new version.
    pub fn save_design(&self, name: &str, base: u32, design: &Value) -> Result<u32> {
        check_name(name).map_err(|e| anyhow!(e))?;
        Design::read(design).map_err(|e| anyhow!(e))?;
        let state = self.server()?.put_sign(name, &PutSign { base, design: design.clone() }).map_err(from_an_old_server)?;
        self.keep_design(state)
    }

    /// All versions of a design, newest first. Each is checked as one of the list is.
    pub fn design_versions(&self, name: &str) -> Result<Vec<Known>> {
        check_name(name).map_err(|e| anyhow!(e))?;
        let all = self.server()?.sign_versions(name)?.versions.into_iter();
        let state = |v: SignVersion| SignState { name: name.to_owned(), version: v.version, design: v.design, by: v.by, at: v.at, retired: false };
        Ok(all.filter_map(|v| Known::taken(state(v), now())).map(|(_, known)| known).collect())
    }

    /// Or takes that back.
    pub fn retire_design(&self, name: &str, retired: bool) -> Result<()> {
        check_name(name).map_err(|e| anyhow!(e))?;
        let state = self.server()?.retire_sign(name, retired)?;
        let at = state.at;
        let Some((name, mut known)) = Known::taken(state, at) else { return Ok(()) };
        self.keep_signs(|all| {
            // This says nothing about when the version was made.
            known.at = all.get(&name).map_or(known.at, |k| k.at);
            all.insert(name, Arc::new(known));
        })
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::claims::SERVER;
    use crate::edit::{Op, edit};
    use crate::model::Draft;
    use glam::Vec3;
    use shared::grid::{Place, Tile};

    /// A design as the server has it: a sheet with one text on a post.
    pub fn state(name: &str, version: u32, color: &str) -> SignState {
        let design = json!({
            "title": name, "size": [600, 150], "grow": 900, "sheet": {"shape": "rect", "radius": 10}, "color": color,
            "posts": {"count": 2, "height": 2200, "width": 60, "color": "#8c9096"},
            "inputs": [
                {"name": "street", "takes": {"kind": "text", "default": "Herestraat"}},
                {"name": "way", "takes": {"kind": "turn", "default": 0}},
                {"name": "speed", "takes": {"kind": "choice", "default": "30", "options": ["30", "50"]}},
                {"name": "to", "takes": {"kind": "side", "default": "right"}}
            ],
            "layers": [{"area": [30, 20, 540, 110], "hold": "both", "color": "#ffffff", "draw": {"kind": "text", "text": "{street}", "height": 70}}]
        });
        SignState { name: name.into(), version, design, by: "kim".into(), at: 100, retired: false }
    }

    pub fn learn(w: &mut World, all: Vec<SignState>) {
        let designs = taken(all, 100);
        let ready = w.models_with(&designs);
        w.learn(Arc::new(designs), ready);
    }

    fn op(v: Value) -> Op {
        serde_json::from_value(v).unwrap()
    }

    fn tried(w: &mut World, v: Value) -> Result<u64> {
        let done = edit(w, "a", "try", &[op(v)])?;
        Ok(done.added.first().copied().unwrap_or(0))
    }

    fn place(w: &mut World, x: f64, fields: Value) -> u64 {
        tried(w, json!({"do": "add", "kind": "sign", "pos": [x, 0, 0], "fields": fields})).unwrap()
    }

    fn model(w: &World, id: u64) -> &Arc<Shape> {
        w.model_of(&w.objects[&id]).unwrap()
    }

    fn has(w: &World, id: u64, color: &str) -> bool {
        model(w, id).materials().contains(&&*format!("{FOLDER}{color}"))
    }

    const BLUE: &str = "#1a3c8c";
    const GREEN: &str = "#0a7c3c";

    fn world() -> World {
        let mut w = World::default();
        learn(&mut w, vec![state("street-name", 1, BLUE)]);
        w
    }

    #[test]
    fn signs_that_are_alike_share_a_model_which_goes_with_the_last() {
        let mut w = world();
        let (a, b) = (place(&mut w, 0.0, json!({"design": "street-name"})), place(&mut w, 5.0, json!({"design": "street-name"})));
        let c = place(&mut w, 9.0, json!({"design": "street-name", "values": {"street": "Oude Ebbingestraat"}}));
        assert!(Arc::ptr_eq(model(&w, a), model(&w, b)) && !Arc::ptr_eq(model(&w, a), model(&w, c)));
        assert!(w.shapes.is_empty() && w.materials.is_empty(), "the map has none of it");
        assert!(w.objects.values().all(|o| o.shape.is_none()));
        assert_eq!(w.signs.models.len(), 2);
        tried(&mut w, json!({"do": "delete", "which": {"ids": [a]}})).unwrap();
        assert_eq!(w.signs.models.len(), 2);
        tried(&mut w, json!({"do": "delete", "which": {"ids": [b]}})).unwrap();
        assert_eq!((w.signs.models.len(), w.signs.ids().collect::<Vec<_>>()), (1, vec![c]));
    }

    #[test]
    fn a_changed_design_shows_on_all_signs_and_is_no_change_of_the_map() {
        let mut w = world();
        let ids = [0.0, 5.0].map(|x| place(&mut w, x, json!({"design": "street-name", "values": {"street": format!("Straat {x}")}})));
        let (rev, looks) = (w.rev, w.signs.looks());
        w.touched.clear();
        learn(&mut w, vec![state("street-name", 2, GREEN), state("other", 1, BLUE)]);
        assert!(ids.iter().all(|id| has(&w, *id, GREEN) && !has(&w, *id, BLUE)));
        assert!(w.rev == rev && w.touched.is_empty() && w.signs.looks() > looks);
        assert_eq!(w.signs.models.len(), 2, "nothing of before stays");

        let (looks, before) = (w.signs.looks(), model(&w, ids[0]).clone());
        learn(&mut w, vec![state("street-name", 2, GREEN), state("other", 2, GREEN)]);
        assert!(w.signs.looks() == looks && Arc::ptr_eq(&before, model(&w, ids[0])), "another design does not concern them");
    }

    #[test]
    fn a_sign_follows_undo_copies_and_moves() {
        let mut w = world();
        let a = place(&mut w, 0.0, json!({"design": "street-name", "values": {"street": "A", "way": 90}}));
        let before = model(&w, a).name.clone();
        tried(&mut w, json!({"do": "set", "which": {"ids": [a]}, "fields": {"values": {"street": "B"}}})).unwrap();
        assert_eq!(of(&w.objects[&a]).unwrap().values, serde_json::from_value(json!({"street": "B", "way": 90})).unwrap(), "the other value stays");
        assert_ne!(model(&w, a).name, before);
        learn(&mut w, vec![state("street-name", 2, GREEN)]);
        w.undo(w.rev, "a").unwrap();
        assert!(has(&w, a, GREEN), "the sign of before, as its design is now");
        assert!(of(&w.objects[&a]).unwrap().says("a"));

        let b = tried(&mut w, json!({"do": "copy", "which": {"ids": [a]}, "pos": [40, 0, 0]})).unwrap();
        assert!(Arc::ptr_eq(model(&w, a), model(&w, b)));
        assert!((w.sphere(&w.objects[&b]).0.x - 40.0).abs() < 0.1);
        w.undo(w.rev, "a").unwrap();
        assert!(!w.signs.of.contains_key(&b));
        tried(&mut w, json!({"do": "delete", "which": {"ids": [a]}})).unwrap();
        assert!(w.signs.models.is_empty());
        w.undo(w.rev, "a").unwrap();
        assert!(has(&w, a, GREEN));
    }

    #[test]
    fn an_unknown_design_shows_that_it_is_and_heals_when_it_comes() {
        let mut w = World::default();
        let sign = Object {
            id: 7,
            kind: Kind::Sign,
            group: "".into(),
            name: String::new(),
            pos: [0.0; 3],
            rot: None,
            scale: None,
            shape: None,
            nodes: vec![],
            extra: json!({"design": "street-name", "values": {"street": "A"}}).to_string(),
            tile: None,
            rev: 0,
            by: "".into(),
            why: "".into(),
            at: 0,
        };
        w.commit(SERVER, "", Draft { objects: vec![(7, Some(sign))], ..Default::default() });
        assert!(model(&w, 7).name.contains("unknown"));
        assert!(faults(&w)[0].1.contains("not known here"));
        let moved = tried(&mut w, json!({"do": "set", "which": {"ids": [7]}, "shift": [1, 0, 0]}));
        assert!(moved.is_ok(), "it can still be moved");

        let mut newer = state("street-name", 3, BLUE);
        newer.design["hologram"] = true.into();
        learn(&mut w, vec![newer, state("other", 1, BLUE)]);
        assert!(model(&w, 7).name.contains("unknown") && w.signs.designs().len() == 2, "it does not hide the others");
        assert!(faults(&w)[0].1.contains("does not understand"));
        learn(&mut w, vec![state("street-name", 1, BLUE)]);
        assert!(has(&w, 7, BLUE) && faults(&w).is_empty());
    }

    #[test]
    fn an_edit_says_what_a_design_takes() {
        let mut w = world();
        let mut old = state("old", 1, BLUE);
        old.retired = true;
        learn(&mut w, vec![state("street-name", 1, BLUE), old.clone()]);
        let mut add = |fields: Value| tried(&mut w, json!({"do": "add", "kind": "sign", "pos": [0, 0, 0], "fields": fields})).map_err(|e| format!("{e:#}"));
        assert!(add(json!({})).unwrap_err().contains("needs a `design`"));
        assert!(add(json!({"design": "none"})).unwrap_err().contains("no design"));
        assert!(add(json!({"design": "old"})).unwrap_err().contains("retired"));
        for wrong in [json!({"stret": "A"}), json!({"way": "left"}), json!({"to": "up"}), json!({"speed": 70})] {
            let said = add(json!({"design": "street-name", "values": wrong})).unwrap_err();
            assert!(said.contains("street (text, \"Herestraat\")") && said.contains("left or right"), "{said}");
        }
        assert!(add(json!({"design": "street-name", "height": 300})).unwrap_err().contains("height"));
        let a = add(json!({"design": "street-name", "values": {"speed": 50, "street": 7}, "height": 3})).unwrap();
        let b = add(json!({"design": "street-name"})).unwrap();
        assert_eq!(w.objects[&b].extra, json!({"design": "street-name"}).to_string(), "nothing of the sign beside it");
        assert!(tried(&mut w, json!({"do": "set", "which": {"ids": [a]}, "scale": [2, 2, 2]})).is_err());
        tried(&mut w, json!({"do": "set", "which": {"ids": [a]}, "aim": [1, 0, 0], "fields": {"values": null}})).unwrap();
        assert!(of(&w.objects[&a]).unwrap().values.is_empty());
        assert!(w.objects[&a].facing().distance(Vec3::X) < 1e-6 && w.objects[&b].facing().distance(-Vec3::Y) < 1e-6);
        // One that has it may still be changed when its design is retired.
        old.name = "street-name".into();
        learn(&mut w, vec![old]);
        tried(&mut w, json!({"do": "set", "which": {"ids": [b]}, "fields": {"values": {"street": "B"}}})).unwrap();
    }

    #[test]
    fn signs_are_found_by_design_and_by_text() {
        let mut w = world();
        let a = place(&mut w, 0.0, json!({"design": "street-name", "values": {"street": "Oude Ebbingestraat"}}));
        let b = place(&mut w, 5.0, json!({"design": "street-name"}));
        let found = |v: Value| -> Vec<u64> {
            let filter: crate::edit::Filter = serde_json::from_value(v).unwrap();
            filter.find(&w).unwrap().iter().map(|o| o.id).collect()
        };
        assert_eq!(found(json!({"design": "street"})), [a, b]);
        assert_eq!(found(json!({"text": "ebbinge"})), [a]);
        assert!(found(json!({"design": "other"})).is_empty());
        assert!(crate::edit::describe(&w, &w.objects[&a]).contains("sign street-name street=\"Oude Ebbingestraat\""));
    }

    #[test]
    fn the_check_looks_at_signs_as_well() {
        let mut w = world();
        let corner = |x: f32, y: f32| crate::model::Vertex { pos: [x, y, 0.0], normal: crate::model::pack_normal(Vec3::Z), uv: [0.0; 2] };
        let corners = vec![corner(-50.0, -50.0), corner(50.0, -50.0), corner(50.0, 50.0), corner(-50.0, 50.0)];
        let part = crate::model::Part { node: "a_a2".into(), detail: 2, material: "grass".into(), first_vertex: 0, vertex_count: 4, first_index: 0, index_count: 6 };
        let shape = Shape::new("ground".into(), vec![part], corners, vec![0, 1, 2, 0, 2, 3], None);
        let id = w.new_id();
        let lies = json!({"id": id, "kind": "model", "group": "g", "name": "", "pos": [0, 0, 0], "rot": null, "scale": null, "shape": "ground", "nodes": [],
            "extra": "{}", "rev": 0, "by": "a", "why": "", "at": 0});
        let lies = serde_json::from_value(lies).unwrap();
        w.commit("a", "", Draft { shapes: vec![("ground".into(), Some(shape))], objects: vec![(id, Some(lies))], ..Default::default() });
        let said = |w: &World| -> Vec<String> { crate::check::area(w, None, 0.0, 0.0, 30.0, None).into_iter().map(|f| f.text).filter(|t| !t.contains("grass")).collect() };
        let a = place(&mut w, 0.0, json!({"design": "street-name"}));
        assert_eq!(said(&w), [""; 0], "one on its posts is fine");
        let b = tried(&mut w, json!({"do": "add", "kind": "sign", "pos": [0, 0, 0], "aim": [0, 1, 0], "fields": {"design": "street-name"}})).unwrap();
        assert_eq!(said(&w), [""; 0], "and so is its back to back twin");
        tried(&mut w, json!({"do": "set", "which": {"ids": [b]}, "aim": [0, -1, 0]})).unwrap();
        assert!(said(&w).iter().any(|s| s.contains(&format!("{a} and {b} are the same sign"))), "{:?}", said(&w));
        tried(&mut w, json!({"do": "delete", "which": {"ids": [b]}})).unwrap();
        let c = tried(&mut w, json!({"do": "add", "kind": "sign", "pos": [9, 0, 4], "fields": {"design": "street-name", "posts": "none"}})).unwrap();
        assert!(said(&w).iter().any(|s| s.starts_with(&format!("{c} ")) && s.contains("floats")), "{:?}", said(&w));
    }

    #[test]
    fn nobody_makes_or_changes_a_model_of_a_sign() {
        let mut w = world();
        let a = place(&mut w, 0.0, json!({"design": "street-name"}));
        let name = model(&w, a).name.clone();
        assert!(tried(&mut w, json!({"do": "add", "shape": &*name, "pos": [0, 0, 0]})).is_err());
        assert!(tried(&mut w, json!({"do": "set", "which": {"ids": [a]}, "shape": "x"})).is_err());
        let own = crate::build::Mesh::default().into_shape(name.clone(), None);
        let refused = w.change("a", "", Draft { shapes: vec![(name, Some(own))], ..Default::default() });
        assert!(refused.err().unwrap().to_string().contains("tool `signs`"));
    }

    #[test]
    fn pictures_and_places_follow_the_designs() {
        let mut w = world();
        let a = place(&mut w, 0.0, json!({"design": "street-name", "posts": "none"}));
        let near = |w: &World, x: f32| w.around(x, 0.0, 0.01).iter().any(|o| o.id == a);
        assert!(near(&w, 0.0) && !near(&w, 2.0));
        let mut wide = state("street-name", 2, BLUE);
        wide.design["size"] = json!([6000, 150]);
        learn(&mut w, vec![wide]);
        assert!(near(&w, 2.0), "the larger sign is around there too");
        let hit = crate::geom::Caster::first(&w, Vec3::new(2.0, -5.0, 0.0), Vec3::Y, 50.0).unwrap();
        assert_eq!((hit.object, &*hit.material), (a, &*format!("{FOLDER}{BLUE}")));
    }

    #[test]
    fn the_list_is_kept_and_checked_again() {
        let file = std::env::temp_dir().join(format!("gme-signs-{}.json", std::process::id()));
        assert!(kept(&file).is_empty());
        let mut odd = state("odd", 1, BLUE);
        odd.design["script"] = "x".into();
        let all = taken(vec![state("street-name", 4, BLUE), odd, SignState { name: "../up".into(), ..state("x", 1, BLUE) }], 100);
        assert_eq!(all.keys().collect::<Vec<_>>(), ["odd", "street-name"]);
        keep(&file, &all).unwrap();
        let again = kept(&file);
        assert!(again.len() == 2 && again.iter().all(|(name, k)| k.same(&all[name])));
        assert!(again["odd"].design.is_err() && again["street-name"].design.is_ok());
        std::fs::write(&file, "half of i").unwrap();
        assert!(kept(&file).is_empty());
        std::fs::remove_file(file).unwrap();
    }

    #[test]
    fn a_sign_lies_in_the_tile_of_its_place_whatever_it_looks_like() {
        let tile = Tile { x: 16984, y: 10641 };
        let [x, y, _] = tile.origin();
        let sides = [World::default(), world()].map(|mut w| {
            let sign = json!({"id": 3, "kind": "sign", "group": "g", "name": "", "pos": [x + 0.1, y, 0], "rot": null, "scale": null, "shape": null, "nodes": [],
                "extra": "{\"design\":\"street-name\"}", "tile": null, "rev": 0, "by": "", "why": "", "at": 0});
            w.change("a", "", Draft { objects: vec![(3, Some(serde_json::from_value(sign).unwrap()))], ..Default::default() }).unwrap();
            w.objects[&3].tile
        });
        assert_eq!(sides[0], sides[1]);
        assert!(matches!(sides[0], Some(Place::At(_))));
    }
}
