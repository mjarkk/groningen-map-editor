//! Which objects are around a place or along a line of sight, without looking at all of them: a picture with what is in view asks some hundred
//! times, and nobody can edit meanwhile.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use glam::Vec3;
use parking_lot::Mutex;

use crate::cells::{Ball, Cells, Spot};
use crate::model::{Object, World};

/// Belongs to one world, and follows its changes when somebody asks.
#[derive(Default)]
pub struct Near(Mutex<Index>);

#[derive(Default)]
struct Index {
    /// The change, and how many objects and shapes there were: worlds that are being read or made have no changes yet.
    of: Option<(u64, usize, usize)>,
    /// As `Signs::looks`.
    signs: u64,
    cells: Cells,
    objects: Vec<(u64, Spot)>,
    free: Vec<u32>,
    by_id: HashMap<u64, u32>,
}

impl Index {
    fn follow(&mut self, w: &World) {
        let now = (w.rev, w.objects.len(), w.shapes.len());
        let signs = self.signs != w.signs.looks();
        if self.of == Some(now) && !signs {
            return;
        }
        let changes = self.of.and_then(|of| w.since(of.0)).filter(|c| !c.is_empty() || signs);
        let all = || changes.into_iter().flatten();
        let shapes: HashSet<&Arc<str>> = all().flat_map(|c| &c.shapes).map(|s| &s.0).collect();
        let mut ids: HashSet<u64> = all().flat_map(|c| &c.objects).map(|o| o.0).collect();
        if !shapes.is_empty() {
            let theirs = w.objects.values().filter(|o| o.shape.as_ref().is_some_and(|s| shapes.contains(s)));
            ids.extend(theirs.map(|o| o.id));
        }
        if signs {
            ids.extend(w.signs.ids());
        }
        for id in ids {
            self.remove(id);
            if let Some(o) = w.objects.get(&id) {
                self.add(w, o);
            }
        }
        if changes.is_none() || self.by_id.len() != w.objects.len() {
            *self = Self::default();
            w.objects.values().for_each(|o| self.add(w, o));
        }
        self.cells.tighten();
        (self.of, self.signs) = (Some(now), w.signs.looks());
    }

    fn add(&mut self, w: &World, o: &Object) {
        let (center, radius) = w.sphere(o);
        let what = self.free.pop().unwrap_or(self.objects.len() as u32);
        let spot = self.cells.insert(Ball { center, radius, reach: 0.0, what });
        match self.objects.get_mut(what as usize) {
            Some(old) => *old = (o.id, spot),
            None => self.objects.push((o.id, spot)),
        }
        self.by_id.insert(o.id, what);
    }

    fn remove(&mut self, id: u64) {
        let Some(what) = self.by_id.remove(&id) else { return };
        self.free.push(what);
        let spot = self.objects[what as usize].1;
        if let Some(moved) = self.cells.remove(spot) {
            self.objects[moved as usize].1 = spot;
        }
    }
}

impl World {
    fn near(&self, look: impl FnOnce(&Cells) -> Vec<u32>) -> Vec<&Arc<Object>> {
        let mut index = self.near.0.lock();
        index.follow(self);
        let mut ids: Vec<u64> = look(&index.cells).into_iter().map(|what| index.objects[what as usize].0).collect();
        drop(index);
        ids.sort_unstable();
        ids.iter().filter_map(|id| self.objects.get(id)).collect()
    }

    /// Objects that come within `radius` metres of (x, y), at any height, by number.
    pub fn around(&self, x: f32, y: f32, radius: f32) -> Vec<&Arc<Object>> {
        self.near(|cells| cells.around(x, y, radius).map(|b| b.what).collect())
    }

    /// Objects that a line of sight may touch in its first `far` metres, by number. `dir` has length 1.
    pub fn along(&self, from: Vec3, dir: Vec3, far: f32) -> Vec<&Arc<Object>> {
        self.near(|cells| cells.along(from, dir, far).map(|b| b.what).collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Draft, Kind};

    #[test]
    fn follows_what_happens_to_the_world() {
        let mut w = World::default();
        let lamp = |x: f64, shape: Option<&str>| Object {
            id: 0,
            kind: Kind::Model,
            group: "".into(),
            name: String::new(),
            pos: [x, 0.0, 0.0],
            rot: None,
            scale: None,
            shape: shape.map(Into::into),
            nodes: vec![],
            extra: "{}".into(),
            tile: None,
            rev: 0,
            by: "".into(),
            why: "".into(),
            at: 0,
        };
        let wall = |long: u32| {
            let script = format!("mat('m') quad({{0,0,0}},{{{long},0,0}},{{{long},0,2}},{{0,0,2}},{{0,0,1,1}})");
            let made = crate::build::run_script("wall".into(), &script, &serde_json::json!({}), Vec3::ZERO, None, &|_| true);
            vec![(Arc::from("wall"), Some(made.unwrap()))]
        };
        let ids = |found: Vec<&Arc<Object>>| found.iter().map(|o| o.id).collect::<Vec<_>>();
        let objects = vec![(1, Some(lamp(0.0, None))), (2, Some(lamp(500.0, None))), (3, Some(lamp(20.0, Some("wall"))))];
        w.commit("a", "", Draft { objects, ..Default::default() });
        assert_eq!(ids(w.around(0.0, 0.0, 5.0)), [1]);
        assert_eq!(ids(w.along(Vec3::new(-10.0, 0.0, 0.0), Vec3::X, 1000.0)), [1, 2, 3]);
        assert_eq!(ids(w.along(Vec3::new(-10.0, 0.0, 0.0), Vec3::X, 100.0)), [1, 3]);
        assert!(w.along(Vec3::new(-10.0, 0.0, 0.0), -Vec3::X, 1000.0).is_empty());
        // One moves and one goes.
        let last = w.commit("a", "", Draft { objects: vec![(1, None), (2, Some(lamp(3.0, None)))], ..Default::default() });
        assert_eq!(ids(w.around(0.0, 0.0, 5.0)), [2]);
        w.undo(last.rev, "a").unwrap();
        assert_eq!(ids(w.around(0.0, 0.0, 5.0)), [1]);
        // The shape that an object waited for makes it larger.
        assert!(ids(w.around(60.0, 0.0, 5.0)).is_empty());
        w.commit("a", "", Draft { shapes: wall(80), ..Default::default() });
        assert_eq!(ids(w.around(60.0, 0.0, 5.0)), [3]);
        w.commit("a", "", Draft { shapes: wall(4), ..Default::default() });
        assert!(ids(w.around(60.0, 0.0, 5.0)).is_empty());
        // Put in by hand, as those do who read a map.
        w.objects.insert(9, Arc::new(Object { id: 9, ..lamp(61.0, None) }));
        assert_eq!(ids(w.around(60.0, 0.0, 5.0)), [9]);
        assert_eq!(ids(w.frozen().around(60.0, 0.0, 5.0)), [9]);
    }
}
