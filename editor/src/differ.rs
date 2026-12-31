//! What differs between the world after some change and the world now.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::Arc;

use anyhow::{Result, bail};
use glam::Vec3;
use rayon::prelude::*;
use serde::Serialize;

use crate::geom::inside;
use crate::model::{Change, Object, Shape, World};
use shared::tile;

/// Metres.
pub const CELL: f32 = 0.5;

/// Lowest and highest z of what lies in a cell, by its number to the east and to the north.
type Cells = BTreeMap<(i32, i32), (f32, f32)>;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    Added,
    Changed,
    Deleted,
}

#[derive(Clone, Debug, Serialize)]
pub struct Difference {
    pub id: u64,
    pub kind: Kind,
    pub what: tile::Kind,
    pub group: Arc<str>,
    pub shape: Option<Arc<str>>,
    /// Where it is now, or was when it is gone.
    pub pos: [f64; 3],
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub nodes: Vec<[f64; 4]>,
    /// The last change that counts.
    pub rev: u64,
    pub by: Arc<str>,
    pub why: Arc<str>,
    /// Where triangles came, went or moved: [west side, south side, lowest z, highest z].
    pub cells: Vec<[f32; 4]>,
}

/// What one thing went through in changes that count, one after another without a change in between that does not count.
struct Run<'a, T> {
    before: Option<&'a Arc<T>>,
    after: Option<&'a Arc<T>>,
    last: &'a Arc<Change>,
    open: bool,
}

fn follow<'a, T>(
    runs: &mut Vec<Run<'a, T>>,
    edit: [Option<&'a Arc<T>>; 2],
    c: &'a Arc<Change>,
    counts: bool,
) {
    let [before, after] = edit;
    match runs.last_mut().filter(|r| r.open) {
        Some(r) if counts => (r.after, r.last) = (after, c),
        Some(r) => r.open = false,
        None if counts => runs.push(Run {
            before,
            after,
            last: c,
            open: true,
        }),
        None => {}
    }
}

/// The last change of the last run that did not end as it began.
fn last<'a, T>(runs: &[Run<'a, T>], same: impl Fn(&T, &T) -> bool) -> Option<&'a Arc<Change>> {
    let differs = |r: &&Run<T>| match (r.before, r.after) {
        (Some(a), Some(b)) => !Arc::ptr_eq(a, b) && !same(a, b),
        (a, b) => a.is_some() || b.is_some(),
    };
    runs.iter().rev().find(differs).map(|r| r.last)
}

/// `history` is that of the world. What only changes with `not_why` in their reason did is left out, and so is what lies outside
/// `polygon`.
pub fn since(
    world: &World,
    history: &[Arc<Change>],
    rev: u64,
    polygon: Option<&[[f32; 2]]>,
    not_why: Option<&str>,
) -> Result<Vec<Difference>> {
    if rev > world.rev {
        bail!("the last change is {}", world.rev);
    }
    let first = history.first().map_or(world.rev + 1, |c| c.rev);
    if first > rev + 1 {
        bail!(
            "the history only goes back to change {first}; ask from {} on",
            first - 1
        );
    }
    let mut objects: HashMap<u64, Option<&Arc<Object>>> = HashMap::new();
    let mut shapes: HashMap<&Arc<str>, Option<&Arc<Shape>>> = HashMap::new();
    let mut object_by: HashMap<u64, Vec<Run<Object>>> = HashMap::new();
    let mut shape_by: HashMap<&Arc<str>, Vec<Run<Shape>>> = HashMap::new();
    for c in history.iter().filter(|c| c.rev > rev) {
        let counts = not_why.is_none_or(|n| !c.why.contains(n));
        for (id, before, after) in &c.objects {
            objects.entry(*id).or_insert(before.as_ref());
            let edit = [before.as_ref(), after.as_ref()];
            follow(object_by.entry(*id).or_default(), edit, c, counts);
        }
        for (name, before, after) in &c.shapes {
            shapes.entry(name).or_insert(before.as_ref());
            let edit = [before.as_ref(), after.as_ref()];
            follow(shape_by.entry(name).or_default(), edit, c, counts);
        }
    }
    let mut ids: BTreeSet<u64> = objects.keys().copied().collect();
    let uses = |o: &&Arc<Object>| o.shape.as_ref().is_some_and(|s| shapes.contains_key(s));
    ids.extend(world.objects.values().filter(uses).map(|o| o.id));

    let ids: Vec<u64> = ids.into_iter().collect();
    let one = |id: &u64| -> Option<Difference> {
        let now = world.objects.get(id);
        let then = objects.get(id).copied().unwrap_or(now);
        let shape_now = now.and_then(|o| world.shape_of(o));
        let shape_then = then.and_then(|o| {
            let name = o.shape.as_ref()?;
            shapes.get(name).copied().unwrap_or(world.shapes.get(name))
        });
        let same_shape = match (shape_then, shape_now) {
            (Some(a), Some(b)) => Arc::ptr_eq(a, b) || a.same_content(b),
            (a, b) => a.is_none() && b.is_none(),
        };
        let (kind, o) = match (then, now) {
            (None, None) => return None,
            (None, Some(o)) => (Kind::Added, o),
            (Some(o), None) => (Kind::Deleted, o),
            (Some(a), Some(b)) if same_object(a, b) && same_shape => return None,
            (Some(_), Some(b)) => (Kind::Changed, b),
        };
        let names = [then, now].map(|o| o.and_then(|o| o.shape.as_ref()));
        let by = names.iter().flatten().filter_map(|n| shape_by.get(*n));
        let by = by.filter_map(|runs| last(runs, Shape::same_content));
        let own = object_by.get(id).and_then(|runs| last(runs, same_object));
        let by = by.chain(own).max_by_key(|c| c.rev)?;

        let stays = same_shape && then.zip(now).is_some_and(|(a, b)| same_place(a, b));
        let mut cells = Cells::new();
        if !stays {
            // Positive: more often there now, negative: more often there then.
            let mut count: HashMap<[[i32; 3]; 3], ([Vec3; 3], i32)> = HashMap::new();
            for (o, shape, step) in [(then, shape_then, -1), (now, shape_now, 1)] {
                let (Some(o), Some(shape)) = (o, shape) else {
                    continue;
                };
                let xf = o.transform();
                for part in shape.finest_parts() {
                    for n in 0..part.index_count / 3 {
                        let t = shape.triangle(part, n).map(|p| xf.transform_point3(p));
                        // The same place may be reached by another sum, so whole millimetres count.
                        let mut key = t.map(|p| (p * 1000.0).round().as_ivec3().to_array());
                        key.sort_unstable();
                        count.entry(key).or_insert((t, 0)).1 += step;
                    }
                }
            }
            for (t, n) in count.values() {
                if *n != 0 {
                    mark(&mut cells, t);
                }
            }
        }
        if let Some(p) = polygon {
            let middle = |c: i32| (c as f32 + 0.5) * CELL;
            cells.retain(|(x, y), _| inside(p, middle(*x), middle(*y)));
            let near = |o: &Arc<Object>| {
                let nodes = o.nodes.iter().map(|n| [n[0], n[1]]);
                let own = o.nodes.is_empty().then_some([o.pos[0], o.pos[1]]);
                nodes
                    .chain(own)
                    .any(|q| inside(p, q[0] as f32, q[1] as f32))
            };
            // Without triangles that differ only the position can tell.
            let plain = stays || (shape_then.is_none() && shape_now.is_none());
            if cells.is_empty() && !(plain && [then, now].into_iter().flatten().any(near)) {
                return None;
            }
        }
        let round = |v: f32| (v * 1000.0).round() / 1000.0;
        let cells = cells.into_iter().map(|((x, y), (low, high))| {
            [x as f32 * CELL, y as f32 * CELL, round(low), round(high)]
        });
        Some(Difference {
            id: *id,
            kind,
            what: o.kind,
            group: o.group.clone(),
            shape: o.shape.clone(),
            pos: o.pos,
            nodes: o.nodes.clone(),
            rev: by.rev,
            by: by.by.clone(),
            why: by.why.clone(),
            cells: cells.collect(),
        })
    };
    Ok(ids.par_iter().filter_map(one).collect())
}

/// Whoever changed it last.
fn same_object(a: &Object, b: &Object) -> bool {
    let bare = |o: &Object| Object {
        rev: 0,
        at: 0,
        by: a.by.clone(),
        why: a.why.clone(),
        ..o.clone()
    };
    bare(a) == bare(b)
}

fn same_place(a: &Object, b: &Object) -> bool {
    a.pos == b.pos && a.rot == b.rot && a.scale == b.scale
}

fn mark(cells: &mut Cells, triangle: &[Vec3; 3]) {
    // A triangle of kilometres, or endless large ones, would take all memory.
    let (min, max) = crate::model::bounds(triangle.iter().copied());
    let across = (max - min) / CELL + 1.0;
    if across.x * across.y > 1e6 || cells.len() > 4_000_000 {
        return;
    }
    strips(triangle, 1, |y, row| {
        strips(row, 0, |x, piece| {
            let zs = piece.iter().map(|p| p.z);
            let (low, high) = zs.fold((f32::MAX, f32::MIN), |(a, b), z| (a.min(z), b.max(z)));
            let known = cells.entry((x, y)).or_insert((low, high));
            *known = (known.0.min(low), known.1.max(high));
        });
    });
}

/// Divides a flat outline into strips of one cell wide along an axis.
fn strips(outline: &[Vec3], axis: usize, mut each: impl FnMut(i32, &[Vec3])) {
    let along = outline.iter().map(|p| p[axis] / CELL);
    let (low, high) = along.fold((f32::MAX, f32::MIN), |(a, b), v| (a.min(v), b.max(v)));
    let from = low.floor() as i32;
    let to = (high.ceil() as i32).max(from + 1);
    for n in from..to {
        let part = side(outline, axis, n as f32 * CELL, 1.0);
        let part = side(&part, axis, (n + 1) as f32 * CELL, -1.0);
        if !part.is_empty() {
            each(n, &part);
        }
    }
}

/// The part of the outline above (`sign` 1) or below (-1) a value on an axis.
fn side(outline: &[Vec3], axis: usize, at: f32, sign: f32) -> Vec<Vec3> {
    let mut out = vec![];
    for (i, a) in outline.iter().enumerate() {
        let b = outline[(i + 1) % outline.len()];
        let (da, db) = ((a[axis] - at) * sign, (b[axis] - at) * sign);
        if da >= 0.0 {
            out.push(*a);
        }
        if (da > 0.0 && db < 0.0) || (da < 0.0 && db > 0.0) {
            out.push(a.lerp(b, da / (da - db)));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::edit::{Op, edit};
    use crate::model::Draft;
    use serde_json::{Value, json};

    fn shape(world: &mut World, name: &str, script: &str, why: &str) {
        let none = json!({});
        let made =
            crate::build::run_script(name.into(), script, &none, Vec3::ZERO, None, &|_| true);
        let draft = Draft {
            shapes: vec![(name.into(), Some(made.unwrap()))],
            ..Default::default()
        };
        world.commit("a", why, draft);
    }

    fn change(world: &mut World, why: &str, op: Value) -> u64 {
        let op: Op = serde_json::from_value(op).unwrap();
        edit(world, "b", why, &[op]).unwrap();
        world.rev
    }

    const ONE: &str = "mat('m') quad({0,0,0},{2,0,0},{2,2,1},{0,2,1},{0,0,1,1})";
    const TWO: &str = "mat('m') quad({0,0,0},{2,0,0},{2,2,1},{0,2,1},{0,0,1,1}) \
        quad({10,0,0},{11,0,0},{11,0,3},{10,0,3},{0,0,1,1})";

    #[test]
    fn only_what_really_differs_is_listed_with_the_cells_where_it_does() {
        let mut w = World::default();
        shape(&mut w, "s", ONE, "start");
        for x in [0, 100, 200] {
            let op = json!({"do": "add", "shape": "s", "pos": [x, 0, 0]});
            change(&mut w, "start", op);
        }
        let ids: Vec<u64> = w.objects.keys().copied().collect();
        let start = w.rev;
        let list = |w: &World, polygon: Option<&[[f32; 2]]>, not_why| {
            since(w, &w.history, start, polygon, not_why).unwrap()
        };
        assert!(list(&w, None, None).is_empty());

        // Undone, and moved there and back.
        let shift =
            |id: u64, x: i32| json!({"do": "set", "which": {"ids": [id]}, "shift": [x, 0, 0]});
        let moved = change(&mut w, "try", shift(ids[0], 5));
        w.undo(moved, "b").unwrap();
        change(&mut w, "try", shift(ids[1], 5));
        change(&mut w, "try", shift(ids[1], -5));
        assert!(list(&w, None, None).is_empty());

        let op = json!({"do": "delete", "which": {"ids": [ids[2]]}});
        change(&mut w, "gone", op);
        let all = list(&w, None, None);
        assert_eq!((all.len(), all[0].kind), (1, Kind::Deleted));
        assert_eq!(all[0].cells.len(), 16);
        assert_eq!(all[0].cells[0], [200.0, 0.0, 0.0, 0.25]);
        assert_eq!(all[0].cells[3], [200.0, 1.5, 0.75, 1.0]);

        // The object itself stays the same: only the new wall counts.
        shape(&mut w, "s", TWO, "build of x");
        let square = [[-1.0, -1.0], [50.0, -1.0], [50.0, 9.0], [-1.0, 9.0]];
        let all = list(&w, Some(&square), None);
        assert_eq!(
            (all.len(), all[0].id, all[0].kind),
            (1, ids[0], Kind::Changed)
        );
        let wall = [[10.0, 0.0, 0.0, 3.0], [10.5, 0.0, 0.0, 3.0]];
        assert_eq!(all[0].cells, wall);
        let others = list(&w, None, Some("build of x"));
        assert_eq!(others.iter().map(|d| d.id).collect::<Vec<_>>(), [ids[2]]);

        assert!(since(&w, &w.history[2..], 1, None, None).is_err());
    }
}
