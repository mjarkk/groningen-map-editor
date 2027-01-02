//! Who may change what: people and agents only what lies in the tiles that this person has claimed. What they change elsewhere could never be
//! published, so it is refused at once, with what to do about it.

use std::collections::{BTreeSet, HashSet};
use std::sync::Arc;

use anyhow::{Error, Result, bail};
use glam::Vec3;
use shared::grid::{Place, Tile};
use shared::tile::{AUTOMATIC, AUTOMATIC_SIGNS, check_material, check_object};

use crate::files::MapFile;
use crate::model::{Change, Draft, Kind, Material, Object, Shape, World};
use crate::tile::{place_of, places_changed};

/// By whom changes are that came from the server.
pub const SERVER: &str = "server";

/// An object stays in its tile until it is further out than this: half a house may stand outside.
const FAR_OUT: f64 = 100.0;
/// A new object may stand this far outside the tiles that are open.
const JUST_OUT: f64 = 30.0;

/// Why nobody can work in a tile with this program, also who has it claimed.
#[derive(Clone, Debug, PartialEq)]
pub enum Lock {
    /// It is in the format of before. With what the server says when it cannot convert it.
    Unconverted(Option<String>),
    OldServer,
    /// It has a plan in this format, which this program does not know: the plan would no longer fit what is changed here.
    Plan(String),
}

impl Lock {
    /// For on the map.
    pub fn short(&self) -> &'static str {
        match self {
            Self::Unconverted(None) => "locked until the server converted it",
            Self::Unconverted(Some(_)) => "locked, it cannot be converted",
            Self::OldServer => "locked, the server is older than this program",
            Self::Plan(_) => "locked, it needs a newer editor",
        }
    }
}

/// Goes behind the name of the tile.
impl std::fmt::Display for Lock {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Unconverted(None) => f.write_str(
                "is still in the format of before. The server converts all tiles by itself; until that is done you can only look at this one. \
                 Try again in some minutes, or work in another tile",
            ),
            Self::Unconverted(Some(why)) => write!(f, "is still in the format of before, and the server cannot convert it: {why}"),
            Self::OldServer => f.write_str("can only be looked at: the server is older than this program, and has to be updated first"),
            Self::Plan(format) => write!(f, "has a plan in the format {format:?}, which this program does not know. Update the editor to work in it"),
        }
    }
}

/// What a change touches, before it is made.
#[derive(Default)]
struct Touch<'a> {
    objects: Vec<(u64, Option<&'a Object>)>,
    shapes: Vec<&'a Arc<str>>,
    materials: Vec<&'a Arc<str>>,
    new_materials: Vec<(&'a str, &'a Material)>,
    files: Vec<(&'a Arc<str>, Option<&'a MapFile>)>,
}

fn list(places: &BTreeSet<Place>) -> String {
    const MOST: usize = 6;
    let mut names: Vec<String> = places.iter().take(MOST).map(|p| p.full()).collect();
    if places.len() > MOST {
        names.push(format!("{} more", places.len() - MOST));
    }
    names.join(", ")
}

/// Where a thing is, for the question in which tile. Pieces of the ground stand at the corner of their tile, so for these the middle
/// counts.
fn spot(o: &Object, shape: Option<&Shape>) -> [f64; 2] {
    if let Some(n) = o.nodes.first() {
        return [n[0], n[1]];
    }
    let pos = [o.pos[0], o.pos[1]];
    let Some(s) = shape else { return pos };
    let middle: Vec3 = o.transform().transform_point3(s.center());
    let middle = [f64::from(middle.x), f64::from(middle.y)];
    let off = (middle[0] - pos[0]).hypot(middle[1] - pos[1]);
    if off > 20.0 { middle } else { pos }
}

impl World {
    /// As `commit`, for people and agents: refused when it touches a tile that is not open.
    pub fn change(&mut self, by: &str, why: &str, mut draft: Draft) -> Result<Arc<Change>> {
        self.give_tiles(&mut draft);
        let touch = Touch {
            objects: draft
                .objects
                .iter()
                .map(|(id, o)| (*id, o.as_ref()))
                .collect(),
            shapes: draft.shapes.iter().map(|(k, _)| k).collect(),
            materials: draft.materials.iter().map(|(k, _)| k).collect(),
            new_materials: draft.materials.iter().filter_map(|(k, m)| Some((&**k, m.as_ref()?))).collect(),
            files: draft.files.iter().map(|(k, f)| (k, f.as_ref())).collect(),
        };
        let touched = self.may(&touch)?;
        self.touched.extend(touched);
        Ok(self.commit(by, why, draft))
    }

    /// Whether a change may be taken back.
    pub(crate) fn may_undo(&mut self, change: &Change) -> Result<()> {
        if self.open.is_some() && &*change.by == SERVER {
            bail!(
                "change {} came from the server; others have that version too",
                change.rev
            );
        }
        let touch = Touch {
            objects: change
                .objects
                .iter()
                .map(|(id, before, _)| (*id, before.as_deref()))
                .collect(),
            shapes: change.shapes.iter().map(|(k, ..)| k).collect(),
            materials: change.materials.iter().map(|(k, ..)| k).collect(),
            new_materials: vec![],
            files: change
                .files
                .iter()
                .map(|(k, before, _)| (k, before.as_deref()))
                .collect(),
        };
        let touched = self.may(&touch)?;
        self.touched.extend(touched);
        Ok(())
    }

    /// Every object that is new or moved gets the tile it is in now.
    fn give_tiles(&self, draft: &mut Draft) {
        let new: std::collections::HashMap<&str, &Shape> = draft
            .shapes
            .iter()
            .filter_map(|(k, s)| Some((&**k, s.as_ref()?)))
            .collect();
        let is_open = |p: &Place| self.open.as_ref().is_none_or(|open| open.contains(p));
        for (id, o) in &mut draft.objects {
            let Some(o) = o else { continue };
            let natural = place_of(&Object {
                tile: None,
                ..o.clone()
            });
            if natural == Place::Base {
                o.tile = Some(Place::Base);
                continue;
            }
            let shape = o.shape.as_deref();
            let shape = shape.and_then(|s| {
                new.get(s)
                    .copied()
                    .or_else(|| self.shapes.get(s).map(|s| &**s))
            });
            let at = spot(o, shape);
            let within = |p: &Place, most: f64| matches!(p, Place::At(t) if t.outside(at) < most);
            let before = self
                .objects
                .get(id)
                .and_then(|b| b.tile)
                .filter(|p| within(p, FAR_OUT));
            // A copy or a piece that was cut out comes with the tile of what it was made from.
            let given = o.tile.filter(|p| is_open(p) && within(p, JUST_OUT));
            let here = Tile::at(at);
            let near = || {
                let around = here.neighbours().map(Place::At);
                around
                    .filter(|p| self.open.is_some() && is_open(p) && within(p, JUST_OUT))
                    .min()
            };
            let here = Place::At(here);
            let place = before
                .or(given)
                .or(Some(here).filter(is_open))
                .or_else(near);
            o.tile = Some(place.unwrap_or(here));
        }
    }

    /// The tiles it touches, or an error when one of these is not open.
    fn may(&self, touch: &Touch) -> Result<BTreeSet<Place>> {
        let mut places: BTreeSet<Place> = BTreeSet::new();
        for (id, after) in &touch.objects {
            places.extend(self.objects.get(id).map(|o| place_of(o)));
            places.extend(after.map(place_of));
        }
        for (name, after) in &touch.files {
            places.extend(places_changed(name, self.files.get(*name), *after)?);
        }
        for (id, o) in touch.objects.iter().filter_map(|(id, o)| Some((id, (*o)?))) {
            let same = self.objects.get(id).is_some_and(|b| (b.kind, &b.name, &b.extra) == (o.kind, &o.name, &o.extra));
            if !same {
                check_object(place_of(o), o.kind, &o.name, &serde_json::from_str(&o.extra)?).map_err(Error::msg)?;
            }
        }
        if touch.objects.iter().any(|(_, o)| o.is_some_and(|o| o.kind == Kind::Sign && o.shape.is_some())) {
            bail!("a sign takes no `shape`: its model follows from its `design`");
        }
        let names = touch.shapes.iter().chain(&touch.materials).copied();
        let names = names.chain(touch.objects.iter().filter_map(|(_, o)| (*o)?.shape.as_ref()));
        if let Some(name) = names.into_iter().find(|n| n.starts_with(AUTOMATIC_SIGNS)) {
            bail!("{name} is of a sign, and the program makes that itself. Place a sign with `kind: \"sign\"`, and change its design with the tool `signs`");
        }
        for (name, m) in &touch.new_materials {
            check_material(name, &serde_json::from_str(&m.json)?).map_err(Error::msg)?;
        }
        let Some(open) = &self.open else {
            // This map goes to nobody.
            places.extend(self.users(touch).into_iter().flat_map(|(_, p)| p));
            return Ok(places);
        };
        let closed: BTreeSet<Place> = places.difference(open).copied().collect();
        let shapes = touch.objects.iter().filter_map(|(_, o)| (*o)?.shape.as_ref()).chain(touch.shapes.iter().copied());
        if let Some(name) = shapes.into_iter().find(|s| s.starts_with(AUTOMATIC)) {
            bail!("{name} is automatic ground, which only lies in empty tiles. Make ground of your own with the tool `shape`");
        }
        if let Some((place, lock)) = closed.iter().find_map(|p| Some((p, self.locks.get(p)?))) {
            bail!("tile {} {lock}", place.full());
        }
        if !closed.is_empty() {
            let shapes = touch.objects.iter().filter_map(|(id, _)| self.objects.get(id).filter(|o| place_of(o) == Place::Base)?.shape.as_ref());
            if let Some(tile) = shapes.filter_map(|s| Tile::of_part(s)).find(|t| open.contains(&Place::At(*t))) {
                bail!("the ground of {} still lies in base. Move it into the tile first: the tool `tiles` with `do: \"take_ground\"`", tile.short());
            }
            let (tile, it) = if closed.len() == 1 {
                ("tile", "it")
            } else {
                ("tiles", "them")
            };
            bail!(
                "this changes {tile} {}, which this person has not claimed. Claim {it} first with the tool `tiles`, or stay out",
                list(&closed)
            );
        }
        for (what, users) in self.users(touch) {
            let elsewhere: BTreeSet<Place> = users.difference(open).copied().collect();
            if !elsewhere.is_empty() {
                bail!(
                    "{what} is also used in tile {}, which this person has not claimed. Make one with another name and use that here",
                    list(&elsewhere)
                );
            }
            places.extend(users);
        }
        Ok(places)
    }

    /// The models and materials that change and exist already, with the tiles that use them.
    fn users(&self, touch: &Touch) -> Vec<(String, BTreeSet<Place>)> {
        let shapes: HashSet<&str> = touch
            .shapes
            .iter()
            .filter(|s| self.shapes.contains_key(**s))
            .map(|s| &***s)
            .collect();
        let materials: HashSet<&str> = touch
            .materials
            .iter()
            .filter(|m| self.materials.contains_key(**m))
            .map(|m| &***m)
            .collect();
        if shapes.is_empty() && materials.is_empty() {
            return vec![];
        }
        // Objects that this very change deletes or gives another model do not count.
        let leaving: HashSet<u64> = touch.objects.iter().map(|(id, _)| *id).collect();
        let mut of_shape: std::collections::HashMap<&str, BTreeSet<Place>> = Default::default();
        for o in self.objects.values().filter(|o| !leaving.contains(&o.id)) {
            if let Some(s) = &o.shape {
                of_shape.entry(s).or_default().insert(place_of(o));
            }
        }
        let mut found: Vec<(String, BTreeSet<Place>)> = vec![];
        for s in &shapes {
            found.push((
                format!("the model {s}"),
                of_shape.get(s).cloned().unwrap_or_default(),
            ));
        }
        for m in &materials {
            let with = of_shape.iter().filter(|(s, _)| {
                self.shapes
                    .get(**s)
                    .is_some_and(|s| s.parts.iter().any(|p| p.material == **m))
            });
            let places = with.flat_map(|(_, p)| p.iter().copied()).collect();
            found.push((format!("the material {m}"), places));
        }
        found.sort();
        found
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Kind, Material, Part, Vertex};
    use serde_json::json;

    const A: Tile = Tile { x: 16984, y: 10641 };
    const B: Tile = Tile { x: 16985, y: 10641 };

    fn lamp(x: f64) -> Object {
        Object {
            id: 0,
            kind: Kind::Model,
            group: "g".into(),
            name: "".into(),
            pos: [x, 0.0, 0.0],
            rot: None,
            scale: None,
            shape: Some("lamp.dae".into()),
            nodes: vec![],
            extra: "{}".into(),
            tile: None,
            rev: 0,
            by: "".into(),
            why: "".into(),
            at: 0,
        }
    }

    fn shape(name: &str, x: f32) -> Shape {
        let part = Part {
            node: "a_a2".into(),
            detail: 2,
            material: "iron".into(),
            first_vertex: 0,
            vertex_count: 3,
            first_index: 0,
            index_count: 3,
        };
        let v = [0.0, 1.0, 2.0].map(|d| Vertex {
            pos: [x + d, d * d, 0.0],
            ..Default::default()
        });
        Shape::new(
            name.into(),
            vec![part],
            v.into(),
            vec![0, 1, 2],
            None,
        )
    }

    /// Lamps at x = 0 (tile A, open) and x = 500 (tile B, closed); a post that only tile A has.
    fn world() -> World {
        let mut w = World::default();
        let mut draft = Draft::default();
        for (x, name) in [(0.0, "lamp.dae"), (500.0, "lamp.dae"), (5.0, "post.dae")] {
            draft.objects.push((
                w.new_id(),
                Some(Object {
                    shape: Some(name.into()),
                    ..lamp(x)
                }),
            ));
        }
        draft.shapes = ["lamp.dae", "post.dae"]
            .map(|n| (n.into(), Some(shape(n, 0.0))))
            .into();
        let iron = Material::parse("iron", &json!({})).unwrap();
        draft.materials = vec![("iron".into(), Some(iron))];
        w.change("import", "", draft).unwrap();
        w.touched.clear();
        w.open = Some([Place::At(A)].into());
        w
    }

    fn objects(list: Vec<(u64, Option<Object>)>) -> Draft {
        Draft {
            objects: list,
            ..Default::default()
        }
    }

    #[test]
    fn only_what_is_claimed_can_change() {
        let mut w = world();
        assert_eq!(w.objects[&2].tile, Some(Place::At(B)));
        let moved = |w: &World, id: u64, x: f64| {
            let mut o = (*w.objects[&id]).clone();
            o.pos[0] = x;
            objects(vec![(id, Some(o))])
        };
        let rev = w.rev;
        for refused in [
            moved(&w, 2, 501.0),
            moved(&w, 1, 600.0),
            objects(vec![(2, None)]),
            objects(vec![(9, Some(lamp(500.0)))]),
        ] {
            let said = w.change("me", "", refused).err().unwrap().to_string();
            assert!(
                said.contains("16985-10641") && said.contains("Claim"),
                "{said}"
            );
        }
        assert_eq!((w.rev, w.touched.len()), (rev, 0), "nothing happened");
        let good = moved(&w, 1, 3.0);
        w.change("me", "", good).unwrap();
        assert_eq!(w.touched, [Place::At(A)].into());
    }

    #[test]
    fn ground_that_is_still_in_base_is_taken_out_first() {
        let mut w = world();
        let part = |t: Tile| Object { tile: Some(Place::Base), shape: Some(t.name_in("ground.dae").into()), ..lamp(0.0) };
        w.commit(SERVER, "", objects(vec![(7, Some(part(A))), (8, Some(part(B)))]));
        let said = |w: &mut World, id| w.change("me", "", objects(vec![(id, None)])).err().unwrap().to_string();
        assert!(said(&mut w, 7).contains("take_ground"));
        assert!(!said(&mut w, 8).contains("take_ground"), "that tile is of somebody else");
    }

    #[test]
    fn a_thing_just_over_the_border_belongs_to_the_open_tile() {
        let mut w = world();
        w.change("me", "", objects(vec![(9, Some(lamp(270.0)))]))
            .unwrap();
        assert_eq!(
            w.objects[&9].tile,
            Some(Place::At(A)),
            "10 m over the border"
        );
        assert!(
            w.change("me", "", objects(vec![(10, Some(lamp(310.0)))]))
                .is_err()
        );
        // What is there already may move a little further.
        w.change("me", "", objects(vec![(9, Some(lamp(310.0)))]))
            .unwrap();
        assert_eq!(w.objects[&9].tile, Some(Place::At(A)));
    }

    #[test]
    fn a_model_or_material_that_others_use_stays_as_it_is() {
        let mut w = world();
        let new = |name: &str| Draft {
            shapes: vec![(name.into(), Some(shape(name, 1.0)))],
            ..Default::default()
        };
        let said = w
            .change("me", "", new("lamp.dae"))
            .err()
            .unwrap()
            .to_string();
        assert!(
            said.contains("another name") && said.contains("16985-10641"),
            "{said}"
        );
        w.change("me", "", new("post.dae")).unwrap();
        w.change("me", "", new("lamp_2.dae")).unwrap();
        let iron = Material::parse("iron", &json!({"two_sided": true})).unwrap();
        let iron = Draft {
            materials: vec![("iron".into(), Some(iron))],
            ..Default::default()
        };
        assert!(w.change("me", "", iron).is_err());
    }

    #[test]
    fn only_what_belongs_in_a_tile_gets_into_one() {
        let mut w = world();
        let add = |kind: Kind, name: &str, extra: &str| {
            let o = Object { kind, name: name.into(), extra: extra.into(), ..lamp(1.0) };
            objects(vec![(9, Some(o))])
        };
        for bad in [
            add(Kind::Start, "", r#"{"script": "echo(1);"}"#),
            add(Kind::Model, "", r#"{"Lua": "x"}"#),
            add(Kind::Model, "", r#"{"collision": "sometimes"}"#),
            add(Kind::Model, "a\"}) os.exit()", "{}"),
        ] {
            assert!(w.change("me", "", bad).is_err());
        }
        w.change("me", "", add(Kind::Model, "post 1", r#"{"collision": "none"}"#)).unwrap();
        let odd = Material::parse("odd", &json!({"class": "Prefab"})).unwrap();
        let odd = Draft { materials: vec![("odd".into(), Some(odd))], ..Default::default() };
        assert!(w.change("me", "", odd).is_err());
    }

    #[test]
    fn who_cannot_work_in_a_tile_hears_why() {
        let mut w = world();
        w.locks = [(Place::At(B), Lock::Plan("ground-9".into()))].into();
        let there = || objects(vec![(9, Some(lamp(500.0)))]);
        let said = w.change("me", "", there()).err().unwrap().to_string();
        assert!(said.contains("Update the editor") && said.contains("ground-9"), "{said}");
        w.locks.clear();
        let said = w.change("me", "", there()).err().unwrap().to_string();
        assert!(said.contains("Claim it first"), "{said}");
    }

    #[test]
    fn automatic_ground_is_no_model_to_place() {
        let mut w = world();
        let name = format!("{}16990-10641.dae", AUTOMATIC);
        w.commit(SERVER, "", Draft { shapes: vec![(name.as_str().into(), Some(shape(&name, 1.0)))], ..Default::default() });
        let copy = Object { shape: Some(name.as_str().into()), ..lamp(1.0) };
        let said = w.change("me", "", objects(vec![(9, Some(copy))])).err().unwrap().to_string();
        assert!(said.contains("automatic ground"), "{said}");
        let made = Draft { shapes: vec![(name.as_str().into(), Some(shape(&name, 2.0)))], ..Default::default() };
        assert!(w.change("me", "", made).is_err());
    }

    #[test]
    fn undo_goes_by_the_same_rules() {
        let mut w = world();
        let rev = w.change("me", "", objects(vec![(1, None)])).unwrap().rev;
        w.open = Some(BTreeSet::new());
        assert!(
            w.undo(rev, "me").is_err(),
            "the tile was published meanwhile"
        );
        w.open = Some([Place::At(A)].into());
        w.undo(rev, "me").unwrap();
        let rev = w.commit(SERVER, "", objects(vec![(1, None)])).rev;
        assert!(w.undo(rev, "me").is_err());
    }

    #[test]
    fn labels_can_change_only_in_open_tiles() {
        let mut w = world();
        let file = |list: &[(&str, f64)]| {
            let list: Vec<_> = list
                .iter()
                .map(|(n, x)| json!({"name": n, "spot": {"at": [x, 0.0, 0.0], "radius": 5.0}}))
                .collect();
            let f = MapFile::new(&serde_json::to_vec(&list).unwrap());
            Draft {
                files: vec![("labels.json".into(), Some(f))],
                ..Default::default()
            }
        };
        w.change("me", "", file(&[("mine", 0.0)])).unwrap();
        w.commit(SERVER, "", file(&[("mine", 0.0), ("theirs", 500.0)]));
        w.change("me", "", file(&[("mine", 3.0), ("theirs", 500.0)]))
            .unwrap();
        assert!(
            w.change("me", "", file(&[("mine", 3.0)])).is_err(),
            "that would drop the label of others"
        );
        assert!(
            w.change("me", "", file(&[("mine", 3.0), ("theirs", 501.0)]))
                .is_err()
        );
    }
}
