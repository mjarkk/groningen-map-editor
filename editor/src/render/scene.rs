use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use glam::{Affine3A, Mat4, Vec3, Vec4, Vec4Swizzles};

use super::{Camera, GAME_DETAIL, GAME_HEIGHT, Mode, View};
use crate::model::{COLLISION_DETAIL, Object, Shape, World};

pub struct Placed {
    pub shape: usize,
    pub xf: Affine3A,
    pub center: Vec3,
    pub radius: f32,
    pub collides: bool,
    object: Arc<Object>,
}

pub struct Kind {
    pub shape: Arc<Shape>,
    /// Detail number and its parts, finest first.
    pub levels: Vec<(i32, Vec<usize>)>,
}

pub struct Water {
    pub corners: [Vec3; 4],
    pub color: [f32; 4],
}

/// The world as flat lists for drawing.
#[derive(Default)]
pub struct Scene {
    pub rev: u64,
    pub placed: Vec<Placed>,
    pub kinds: Vec<Kind>,
    pub water: Vec<Water>,
    known: HashMap<Arc<str>, usize>,
    /// Shapes that objects ask for and that are not there.
    missing: HashSet<Arc<str>>,
}

#[repr(C)]
#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
pub struct Instance {
    pub rows: [[f32; 4]; 3],
    pub tint: [f32; 4],
}

pub struct Batch {
    pub kind: usize,
    pub level: usize,
    pub first: u32,
    pub count: u32,
    /// Metres from the eye to the nearest of them.
    pub near: f32,
}

fn water(o: &Object) -> Water {
    let xf = o.transform();
    let color = o.field("baseColor").and_then(|v| {
        let c: Vec<f32> = v
            .as_array()?
            .iter()
            .map(|c| c.as_f64().unwrap_or(0.0) as f32 / 255.0)
            .collect();
        // The file has screen colours, lighting works with linear ones.
        Some([
            c.first()?.powf(2.2),
            c.get(1)?.powf(2.2),
            c.get(2)?.powf(2.2),
            1.0,
        ])
    });
    Water {
        corners: [(-0.5, -0.5), (0.5, -0.5), (0.5, 0.5), (-0.5, 0.5)]
            .map(|(x, y)| xf.transform_point3(Vec3::new(x, y, 0.0))),
        color: color.unwrap_or([0.01, 0.02, 0.015, 1.0]),
    }
}

impl Scene {
    #[cfg(test)]
    pub fn of(world: &World) -> Self {
        let mut scene = Self::default();
        scene.follow(world);
        scene
    }

    /// Did a save put shapes elsewhere? That is no change of the world.
    pub fn moved(&self, world: &World) -> bool {
        let same = |k: &Kind| {
            let now = world.shapes.get(&k.shape.name);
            now.is_some_and(|s| Arc::ptr_eq(s, &k.shape))
        };
        !self.kinds.iter().all(same)
    }

    /// Brings the lists up to date. What did not change since the last time is not worked out again: an edit is a few objects of
    /// a hundred thousand.
    pub fn follow(&mut self, world: &World) {
        let mut other = self.missing.iter().any(|m| world.shapes.contains_key(m));
        for (name, kind) in &self.known {
            let old = &mut self.kinds[*kind].shape;
            match world.shapes.get(name) {
                Some(new) if Arc::ptr_eq(new, old) => {}
                // Only saved: the old one goes, with the points it has in memory.
                Some(new) if new.hash == old.hash && new.parts == old.parts => *old = new.clone(),
                _ => other = true,
            }
        }
        if other {
            *self = Self::default();
        }
        self.rev = world.rev;
        self.water.clear();
        let mut old = std::mem::take(&mut self.placed).into_iter().peekable();
        // Both are in the order of the numbers.
        let mut placed = Vec::with_capacity(world.objects.len());
        for o in world.objects.values() {
            while old.peek().is_some_and(|p| p.object.id < o.id) {
                old.next();
            }
            match old.next_if(|p| Arc::ptr_eq(&p.object, o)) {
                Some(p) => placed.push(p),
                None => placed.extend(self.place(world, o)),
            }
        }
        self.placed = placed;
    }

    fn place(&mut self, world: &World, o: &Arc<Object>) -> Option<Placed> {
        if &*o.class == "WaterBlock" {
            self.water.push(water(o));
        }
        let name = o.shape.as_ref()?;
        let Some(shape) = world.shapes.get(name) else {
            self.missing.insert(name.clone());
            return None;
        };
        let known = self.known.get(name).copied();
        let kind = known.unwrap_or_else(|| {
            let mut levels: Vec<(i32, Vec<usize>)> = vec![];
            for (i, p) in shape.parts.iter().enumerate() {
                match levels.iter_mut().find(|l| l.0 == p.detail) {
                    Some(l) => l.1.push(i),
                    None => levels.push((p.detail, vec![i])),
                }
            }
            levels.sort_by_key(|l| -l.0);
            self.kinds.push(Kind {
                shape: shape.clone(),
                levels,
            });
            self.known.insert(name.clone(), self.kinds.len() - 1);
            self.kinds.len() - 1
        });
        let (center, radius) = world.sphere(o);
        Some(Placed {
            shape: kind,
            xf: o.transform(),
            center,
            radius,
            collides: o.collides(),
            object: o.clone(),
        })
    }

    /// `detail` below 1 takes simpler versions of the models than the game does.
    /// What is in sight, grouped so that copies of a model are drawn together.
    pub fn visible(
        &self,
        clip: &Mat4,
        view: &View,
        smallest: f32,
        detail: f32,
    ) -> (Vec<Instance>, Vec<Batch>) {
        let camera: &Camera = &view.camera;
        let rows = clip.transpose();
        let (x, y, z, w) = (rows.x_axis, rows.y_axis, rows.z_axis, rows.w_axis);
        let planes: [Vec4; 6] = [w + x, w - x, w + y, w - y, z, w - z].map(|p| {
            let n = p.xyz().length();
            if n > 1e-9 { p / n } else { Vec4::W }
        });
        let pixels_per_metre = match camera.flat {
            Some(h) => GAME_HEIGHT / h,
            None => GAME_HEIGHT / (2.0 * (camera.fov.to_radians() / 2.0).tan()),
        };
        let marked: HashMap<u64, [f32; 4]> = view.marked.iter().copied().collect();
        let mut hits: Vec<(u32, u32, &Placed)> = vec![];
        for p in &self.placed {
            if planes
                .iter()
                .any(|n| n.xyz().dot(p.center) + n.w < -p.radius)
            {
                continue;
            }
            let distance = match camera.flat {
                Some(_) => 1.0,
                None => ((p.center - camera.eye).length() - p.radius).max(0.1),
            };
            if p.radius * pixels_per_metre / distance * GAME_DETAIL * detail < smallest {
                continue;
            }
            let levels = &self.kinds[p.shape].levels;
            let level = match view.mode {
                Mode::Collision => {
                    if !p.collides {
                        continue;
                    }
                    levels
                        .iter()
                        .position(|l| l.0 == COLLISION_DETAIL)
                        .or(Some(0))
                }
                _ => {
                    let distance = match camera.flat {
                        Some(_) => 1.0,
                        None => (p.center - camera.eye).length().max(0.1),
                    };
                    let size = p.radius * pixels_per_metre / distance * GAME_DETAIL * detail;
                    levels
                        .iter()
                        .position(|l| l.0 != COLLISION_DETAIL && l.0 as f32 <= size)
                }
            };
            if let Some(level) = level {
                hits.push((p.shape as u32, level as u32, p));
            }
        }
        hits.sort_unstable_by_key(|h| (h.0, h.1));
        let mut batches: Vec<Batch> = vec![];
        let instances = hits
            .iter()
            .enumerate()
            .map(|(i, (kind, level, p))| {
                let (kind, level) = (*kind as usize, *level as usize);
                let near = ((p.center - camera.eye).length() - p.radius).max(0.0);
                match batches
                    .last_mut()
                    .filter(|b| b.kind == kind && b.level == level)
                {
                    Some(b) => {
                        b.count += 1;
                        b.near = b.near.min(near);
                    }
                    None => batches.push(Batch {
                        kind,
                        level,
                        first: i as u32,
                        count: 1,
                        near,
                    }),
                }
                let m = Mat4::from(p.xf).transpose();
                let tint = match view.mode {
                    Mode::Collision => match self.kinds[kind].levels[level].0 == COLLISION_DETAIL {
                        true => [0.9, 0.4, 0.05, 0.9],
                        false => [0.1, 0.55, 0.2, 0.75],
                    },
                    _ => marked.get(&p.object.id).copied().unwrap_or_default(),
                };
                Instance {
                    rows: [m.x_axis.into(), m.y_axis.into(), m.z_axis.into()],
                    tint,
                }
            })
            .collect();
        (instances, batches)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::Draft;

    fn list(s: &Scene) -> Vec<(u64, Arc<str>, Vec3, bool)> {
        let one = |p: &Placed| {
            let shape = &s.kinds[p.shape].shape;
            (p.object.id, shape.name.clone(), p.center, p.collides)
        };
        s.placed.iter().map(one).collect()
    }

    #[test]
    fn following_edits_gives_the_same_as_starting_again() {
        let mut world = World::default();
        let object = |id: u64, shape: &str, x: f64| {
            let o = Object {
                id,
                class: "TSStatic".into(),
                group: "".into(),
                name: String::new(),
                pos: [x, 0.0, 0.0],
                rot: None,
                scale: None,
                shape: Some(shape.into()),
                nodes: vec![],
                extra: String::new(),
                tile: None,
                rev: 0,
                by: "".into(),
                why: "".into(),
                at: 0,
            };
            (id, Some(o))
        };
        let shape = |name: &str, side: &str| {
            let script = format!(
                "mat('m') quad({{0,0,0}},{{{side},0,0}},{{{side},0,2}},{{0,0,2}},{{0,0,1,1}})"
            );
            let none = serde_json::json!({});
            let s =
                crate::build::run_script(name.into(), &script, &none, Vec3::ZERO, None, &|_| true);
            (Arc::from(name), Some(s.unwrap()))
        };
        let mut scene = Scene::of(&world);
        let steps = [
            (
                vec![object(3, "a", 1.0), object(5, "b", 2.0)],
                vec![shape("a", "1")],
            ),
            (vec![object(4, "a", 7.0)], vec![]),
            // The shape of an object that waited for it.
            (vec![], vec![shape("b", "2")]),
            (
                vec![(3, None), object(5, "b", 4.0), object(9, "b", 1.0)],
                vec![],
            ),
            (vec![], vec![shape("a", "9")]),
            (vec![object(4, "b", 0.0)], vec![("a".into(), None)]),
        ];
        for (objects, shapes) in steps {
            let draft = Draft {
                objects,
                shapes,
                ..Default::default()
            };
            world.commit("a", "", draft);
            scene.follow(&world);
            assert_eq!(list(&scene), list(&Scene::of(&world)));
            assert_eq!(scene.rev, world.rev);
            // As after a save.
            let saved: Vec<_> = world.shapes.values().cloned().collect();
            let saved: Vec<_> = saved
                .into_iter()
                .map(|s| (s.clone(), s.moved(s.geometry.again())))
                .collect();
            world.read_from_pack(&saved);
            assert_eq!(scene.moved(&world), !saved.is_empty());
            let before = scene.kinds.len();
            scene.follow(&world);
            assert!(!scene.moved(&world) && scene.kinds.len() == before);
        }
        assert_eq!(scene.placed.len(), 3);
    }
}
