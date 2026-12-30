//! Ground that nobody made. Every tile has its own ground, made by who works in it. Around the tiles that were made the map would end in
//! nothing, so the program lays flat grass in the empty ones there, until somebody starts to work in them.
//!
//! This ground is in no version of a tile: every program lays its own, by which tiles there are.

use std::collections::BTreeSet;
use std::sync::Arc;

use glam::{DAffine3, DVec2, DVec3, Vec3};
use parking_lot::RwLock;
use shared::grid::{Place, Tile};

use crate::build::Mesh;
use crate::claims::SERVER;
use crate::divide::settle;
use crate::model::{Draft, Object, Shape, Vertex, World, pack_normal};
use crate::tile::place_of;

/// So many tiles around one that was made, also slantwise.
const STEPS: u32 = 5;
/// The height of the ground around the city before it was automatic, so that the edges meet.
pub const HEIGHT: f64 = 0.97;
/// Metres of a picture of the material.
const PICTURE: f64 = 3.5;
/// Squares along a side.
const SQUARES: usize = 4;
/// Models in it are automatic ground, and nothing else is.
pub const FOLDER: &str = "art/automatic_ground/";
/// This field of a group in `base` names the material. Without it there is no automatic ground.
pub(crate) const FIELD: &str = "automaticGround";
const FIELDS: &str = r#"{"collisionType":"Visible Mesh Final","decalType":"Visible Mesh Final","useInstanceRenderData":true}"#;

pub fn is_automatic(o: &Object) -> bool {
    o.shape.as_ref().is_some_and(|s| s.starts_with(FOLDER))
}

/// The group and the material of the ground, when `base` has them.
fn kind(w: &World) -> Option<(Arc<str>, String)> {
    let mut groups = w.objects.values().filter(|o| &*o.class == "SimGroup" && place_of(o) == Place::Base);
    let (group, material) = groups.find_map(|o| Some((o, o.field(FIELD)?.as_str()?.to_owned())))?;
    let known = w.materials.contains_key(&*material);
    known.then(|| (format!("{}/{}", group.group, group.name).into(), material))
}

fn around(made: &BTreeSet<Tile>) -> BTreeSet<Tile> {
    let near = |v: u32| v.saturating_sub(STEPS)..=v + STEPS;
    made.iter().flat_map(|t| near(t.x).flat_map(move |x| near(t.y).map(move |y| Tile { x, y }))).collect()
}

fn model(tile: Tile, material: &str) -> Shape {
    let origin = DVec3::from(tile.origin());
    let [sw, se, ne, nw] = tile.outline().map(DVec2::from);
    let corner = |x: usize, y: usize| {
        let (x, y) = (x as f64 / SQUARES as f64, y as f64 / SQUARES as f64);
        let at = sw.lerp(se, x).lerp(nw.lerp(ne, x), y);
        Vertex {
            pos: (at.extend(HEIGHT) - origin).as_vec3().into(),
            normal: pack_normal(Vec3::Z),
            uv: (at / PICTURE).as_vec2().into(),
        }
    };
    let square = |i: usize| {
        let (x, y) = (i % SQUARES, i / SQUARES);
        let c = [corner(x, y), corner(x + 1, y), corner(x + 1, y + 1), corner(x, y + 1)];
        [[c[0], c[1], c[2]], [c[0], c[2], c[3]]]
    };
    let mut mesh = Mesh::default();
    mesh.triangles.insert((2, material.to_owned()), (0..SQUARES * SQUARES).flat_map(square).collect());
    // On the grid on which the pieces lie that were cut on the borders.
    settle(&mut mesh, &DAffine3::from_translation(origin), origin);
    mesh.into_shape(format!("{FOLDER}{tile}.dae").into(), None, None)
}

/// Lays and takes away automatic ground, until it lies in all tiles around those that were made in which nothing is. `made` are the tiles
/// that have a version, and `here` those of which one is in this map.
pub fn lay(world: &RwLock<World>, made: &BTreeSet<Tile>, here: &BTreeSet<Place>) {
    let near = around(made);
    let differs = |w: &World| {
        let kind = kind(w);
        let used = |t: &Tile| {
            let p = Place::At(*t);
            here.contains(&p) || w.touched.contains(&p) || w.open.as_ref().is_some_and(|open| open.contains(&p))
        };
        let mut new: BTreeSet<Tile> = match kind {
            Some(_) => near.iter().filter(|t| !used(t)).copied().collect(),
            None => BTreeSet::new(),
        };
        let mut gone = vec![];
        for o in w.objects.values().filter(|o| is_automatic(o)) {
            let right = kind.as_ref().is_some_and(|(_, m)| w.shape_of(o).is_some_and(|s| s.materials() == [m]));
            let lies = matches!(place_of(o), Place::At(t) if right && new.remove(&t));
            if !lies {
                gone.push((o.id, o.shape.clone()));
            }
        }
        (kind, new, gone)
    };
    // Almost always nothing does, and then nobody has to wait.
    let (_, new, gone) = differs(&world.read());
    if new.is_empty() && gone.is_empty() {
        return;
    }
    let mut w = world.write();
    let (kind, new, gone) = differs(&w);
    let mut draft = Draft::default();
    for (id, shape) in gone {
        draft.objects.push((id, None));
        draft.shapes.extend(shape.map(|s| (s, None)));
    }
    for tile in new {
        let Some((group, material)) = &kind else { break };
        let shape = model(tile, material);
        let o = Object {
            id: 0,
            class: "TSStatic".into(),
            group: group.clone(),
            name: String::new(),
            pos: tile.origin(),
            rot: None,
            scale: None,
            shape: Some(shape.name.clone()),
            nodes: vec![],
            extra: FIELDS.into(),
            tile: Some(Place::At(tile)),
            rev: 0,
            by: "".into(),
            why: "".into(),
            at: 0,
        };
        draft.objects.push((w.new_id(), Some(o)));
        draft.shapes.push((shape.name.clone(), Some(shape)));
    }
    w.commit(SERVER, "automatic ground", draft);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::Material;
    use serde_json::json;

    const A: Tile = Tile { x: 16984, y: 10641 };

    fn tile(dx: u32, dy: u32) -> Tile {
        Tile { x: A.x + dx, y: A.y + dy }
    }

    fn world() -> RwLock<World> {
        let mut w = World { open: Some(BTreeSet::new()), ..Default::default() };
        let group = Object {
            id: 0,
            class: "SimGroup".into(),
            group: "main/MissionGroup".into(),
            name: "outer".into(),
            pos: [0.0; 3],
            rot: None,
            scale: None,
            shape: None,
            nodes: vec![],
            extra: json!({FIELD: "grass"}).to_string(),
            tile: Some(Place::Base),
            rev: 0,
            by: "".into(),
            why: "".into(),
            at: 0,
        };
        let grass = Material::parse("grass", &json!({})).unwrap();
        let draft = Draft { objects: vec![(w.new_id(), Some(group))], materials: vec![("grass".into(), Some(grass))], ..Default::default() };
        w.commit(SERVER, "", draft);
        w.into()
    }

    /// Where automatic ground lies.
    fn laid(w: &RwLock<World>) -> BTreeSet<Tile> {
        let w = w.read();
        let all: Vec<Tile> = w.objects.values().filter(|o| is_automatic(o)).map(|o| place_of(o).tile().unwrap()).collect();
        let shapes = w.shapes.keys().filter(|s| s.starts_with(FOLDER)).count();
        let once: BTreeSet<Tile> = all.iter().copied().collect();
        assert_eq!((all.len(), shapes), (once.len(), once.len()), "one model for each, and none left behind");
        once
    }

    #[test]
    fn it_lies_five_tiles_around_what_was_made() {
        let w = world();
        let (made, here) = (BTreeSet::from([A]), BTreeSet::from([Place::At(A), Place::Base]));
        lay(&w, &made, &here);
        let all = laid(&w);
        assert_eq!(all.len(), 11 * 11 - 1);
        assert!(!all.contains(&A) && all.contains(&tile(5, 5)) && !all.contains(&tile(6, 0)));
        assert!(w.read().touched.is_empty(), "it is nobody's work");

        let rev = w.read().rev;
        lay(&w, &made, &here);
        assert_eq!(w.read().rev, rev, "nothing to do the second time");
        // One more tile was made, but is not here yet: until then its ground stays.
        lay(&w, &[A, tile(1, 0)].into(), &here);
        assert_eq!(laid(&w).len(), 12 * 11 - 1);
    }

    #[test]
    fn who_starts_in_a_tile_makes_its_ground() {
        let w = world();
        let (made, here) = (BTreeSet::from([A]), BTreeSet::from([Place::At(A)]));
        lay(&w, &made, &here);
        let mine = tile(1, 0);
        w.write().open = Some([Place::At(mine)].into());
        lay(&w, &made, &here);
        assert!(!laid(&w).contains(&mine), "it goes when the tile is claimed");
        w.write().open = Some(BTreeSet::new());
        lay(&w, &made, &here);
        assert!(laid(&w).contains(&mine), "let go without work, so it is back");

        w.write().touched = [Place::At(mine)].into();
        lay(&w, &made, &here);
        assert!(!laid(&w).contains(&mine), "work that was not published stays alone, also without a claim");
        w.write().touched.clear();
        lay(&w, &[A, mine].into(), &[Place::At(A), Place::At(mine)].into());
        assert!(!laid(&w).contains(&mine), "it was published");
    }

    #[test]
    fn base_says_what_it_is_made_of() {
        let w = world();
        let (made, here) = (BTreeSet::from([A]), BTreeSet::from([Place::At(A)]));
        lay(&w, &made, &here);
        let group = w.read().objects.values().find(|o| &*o.class == "SimGroup").unwrap().clone();
        let with = |fields: serde_json::Value| Draft {
            objects: vec![(group.id, Some(Object { extra: fields.to_string(), ..(*group).clone() }))],
            materials: vec![("sand".into(), Some(Material::parse("sand", &json!({})).unwrap()))],
            ..Default::default()
        };
        w.write().commit(SERVER, "", with(json!({FIELD: "sand"})));
        lay(&w, &made, &here);
        assert_eq!(laid(&w).len(), 120);
        let sand = |w: &World| w.shapes.values().all(|s| s.materials() == ["sand"]);
        assert!(sand(&w.read()));
        w.write().commit(SERVER, "", with(json!({})));
        lay(&w, &made, &here);
        assert!(laid(&w).is_empty(), "a base from before has the ground itself");
    }

    #[test]
    fn it_fills_the_tile_and_meets_the_next_one() {
        let (a, b) = (model(A, "grass"), model(tile(1, 0), "grass"));
        let points = |s: &Shape, t: Tile| -> BTreeSet<[i64; 3]> {
            let o = t.origin();
            s.vertices().iter().map(|v| std::array::from_fn(|i| ((f64::from(v.pos[i]) + o[i]) * 2048.0).round() as i64)).collect()
        };
        assert_eq!(points(&a, A).intersection(&points(&b, tile(1, 0))).count(), SQUARES + 1, "they share the points of that side");
        let part = a.finest_parts().next().unwrap();
        let twice = |t| {
            let [p, q, r] = a.triangle(part, t).map(|v| v.as_dvec3());
            (q - p).cross(r - p)
        };
        let all: Vec<DVec3> = (0..part.index_count / 3).map(twice).collect();
        assert!(all.iter().all(|n| n.z > 0.0), "seen from above");
        let [sw, se, ne, nw] = A.outline().map(DVec2::from);
        let tile = (ne - sw).perp_dot(nw - se) / 2.0;
        assert!((all.iter().map(|n| n.z / 2.0).sum::<f64>() - tile).abs() < 2.0);
    }
}
