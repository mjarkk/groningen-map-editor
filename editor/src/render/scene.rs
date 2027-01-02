use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::Arc;

use glam::{Affine3A, Mat4, Vec3, Vec4, Vec4Swizzles};

use super::parts::{PartFacts, level_bytes};
use super::{Camera, MESH_QUALITY, Mode, SCREEN_HEIGHT, View};
use crate::cells::{Ball, Cells, Spot};
use crate::model::{self, COLLISION_DETAIL, Material, Object, Shape, World};
use crate::signs;

/// An object with a shape. Its place among the others stays the same until it changes.
pub struct Placed {
    pub kind: u32,
    pub xf: Affine3A,
    center: Vec3,
    radius: f32,
    collides: bool,
    id: u64,
    spot: Spot,
}

/// One level of detail of a shape.
pub struct Level {
    pub detail: i32,
    /// The card has its meshes by this number. Another version of the shape gets other numbers.
    pub id: u32,
    /// Which parts of the shape, with the numbers of their materials.
    pub parts: Vec<(u32, u32)>,
    /// Of its meshes on the card.
    pub bytes: u64,
    /// Read from the meshes when it is in sight for the first time.
    pub facts: Option<Vec<PartFacts>>,
}

/// A shape, for as long as the program runs under the same number.
pub struct Kind {
    pub shape: Arc<Shape>,
    /// Finest first. None when the shape is gone.
    pub levels: Vec<Level>,
}

/// Path in the map, and whether it holds colours.
pub type TextureKey = (Arc<str>, bool);

/// No texture.
pub const NONE: u32 = u32::MAX;
/// What the shader calls the textures of a material, in its order.
pub const FLAGS: [i32; 9] = [1, 2, 4, 8, 32, 64, 128, 256, 512];
const DETAILS: std::ops::Range<usize> = 4..7;

/// A material, for as long as the program runs under the same number.
pub struct Surface {
    pub material: Arc<Material>,
    /// Numbers of its textures in the order of the shader, as far as they are in the project.
    pub maps: [u32; 9],
}

impl Surface {
    /// How often a texture repeats for every time that the first one does.
    pub fn repeats(&self, nth: usize) -> f32 {
        let scale = self.material.detail_scale;
        match DETAILS.contains(&nth) {
            true => scale[0].min(scale[1]).max(1.0),
            false => 1.0,
        }
    }
}

pub struct Water {
    pub corners: [Vec3; 4],
    pub color: [f32; 4],
}

/// The world as lists for drawing, in which everything has a number: a picture looks up some ten thousand things, and names are slow
/// for that. The numbers stay the same while the world changes.
#[derive(Default)]
pub struct Scene {
    pub rev: u64,
    /// `World::moves` as of the last time; None when the world was never looked at.
    moves: Option<u64>,
    /// `Signs::looks` as of then.
    looks: u64,
    /// Models of signs that are in `kinds` with their levels.
    signs: Vec<(Arc<str>, u32)>,
    placed: Vec<Option<Placed>>,
    /// Places in that list that are free.
    free: Vec<u32>,
    by_id: HashMap<u64, u32>,
    cells: Cells,
    pub kinds: Vec<Kind>,
    known: HashMap<Arc<str>, u32>,
    /// Shapes that are not there, with the objects that ask for them.
    missing: HashMap<Arc<str>, Vec<u64>>,
    /// Numbers for levels: how many were given out, those of versions that are gone, and which of them can be given out again.
    levels: u32,
    gone: Vec<u32>,
    spare: Vec<u32>,
    pub surfaces: Vec<Surface>,
    surface_of: HashMap<String, u32>,
    pub textures: Vec<TextureKey>,
    texture_of: HashMap<TextureKey, u32>,
    pub water: BTreeMap<u64, Water>,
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
    /// Where the first of them stands.
    pub xf: Affine3A,
}

fn water(o: &Object) -> Water {
    let xf = o.transform();
    let color = o.field("color").and_then(|v| {
        let c: Vec<f32> = v
            .as_array()?
            .iter()
            .map(|c| c.as_f64().unwrap_or(0.0) as f32)
            .collect();
        // The field has screen colours, lighting works with linear ones.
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

/// Everything outside one of these is not in the picture.
pub fn planes(clip: &Mat4) -> [Vec4; 6] {
    let rows = clip.transpose();
    let (x, y, z, w) = (rows.x_axis, rows.y_axis, rows.z_axis, rows.w_axis);
    [w + x, w - x, w + y, w - y, z, w - z].map(|p| {
        let n = p.xyz().length();
        if n > 1e-9 { p / n } else { Vec4::W }
    })
}

/// The material as the world has it, or one that shows that it is not there.
fn material(world: &World, name: &str) -> Arc<Material> {
    let own = || signs::material(name).map(Arc::new);
    world.materials.get(name).cloned().or_else(own).unwrap_or_else(|| {
        Arc::new(Material {
            name: name.to_owned(),
            color: [1.0, 0.0, 1.0, 1.0],
            roughness: 1.0,
            ..Default::default()
        })
    })
}

impl Scene {
    #[cfg(test)]
    pub fn of(world: &World) -> Self {
        let mut scene = Self::default();
        scene.follow(world);
        scene
    }

    /// Is this still what the world looks like?
    pub fn is_of(&self, world: &World) -> bool {
        (self.rev, self.moves, self.looks) == (world.rev, Some(world.moves), world.signs.looks())
    }

    /// Brings the lists up to date. Only what changed since the last time is worked out: an edit is a few objects of some hundred
    /// thousand.
    pub fn follow(&mut self, world: &World) {
        if self.is_of(world) {
            return;
        }
        let changes = self.moves.and_then(|_| world.since(self.rev));
        let (mut objects, mut shapes): (Vec<u64>, HashSet<Arc<str>>) = Default::default();
        let mut materials: HashSet<&str> = HashSet::new();
        match changes {
            Some(changes) => {
                for c in changes {
                    objects.extend(c.objects.iter().map(|o| o.0));
                    shapes.extend(c.shapes.iter().map(|s| s.0.clone()));
                    materials.extend(c.materials.iter().map(|m| &*m.0));
                }
            }
            None => {
                objects.extend(self.by_id.keys().chain(self.water.keys()));
                objects.extend(world.objects.keys());
                shapes.extend(self.known.keys().chain(self.missing.keys()).cloned());
                materials.extend(world.materials.keys().map(|k| &**k));
            }
        }
        if self.moves != Some(world.moves) {
            // The old ones go, with the points they have in memory.
            for (name, kind) in &self.known {
                let old = &mut self.kinds[*kind as usize].shape;
                if let Some(new) = world.shapes.get(name).filter(|new| same(new, old)) {
                    *old = new.clone();
                }
            }
        }
        let known: Vec<(u32, String)> = match changes {
            Some(_) => materials.iter().filter_map(|m| Some((*self.surface_of.get(*m)?, m.to_string()))).collect(),
            None => self.surface_of.iter().map(|(name, i)| (*i, name.clone())).collect(),
        };
        for (i, name) in known {
            self.surfaces[i as usize] = self.surface(world, &name);
        }
        let mut other: HashSet<u32> = HashSet::new();
        for name in shapes {
            objects.extend(self.missing.remove(&name).unwrap_or_default());
            let Some(&kind) = self.known.get(&name) else { continue };
            let old = &mut self.kinds[kind as usize];
            match world.shapes.get(&name) {
                Some(new) if same(new, &old.shape) && !old.levels.is_empty() => old.shape = new.clone(),
                new => {
                    self.gone.extend(old.levels.drain(..).map(|l| l.id));
                    other.insert(kind);
                    if let Some(new) = new.cloned() {
                        let levels = self.levels_of(world, &new);
                        self.kinds[kind as usize] = Kind { shape: new, levels };
                    }
                }
            }
        }
        if !other.is_empty() {
            let theirs = self.placed.iter().flatten().filter(|p| other.contains(&p.kind));
            objects.extend(theirs.map(|p| p.id));
        }
        if self.looks != world.signs.looks() {
            objects.extend(world.signs.ids());
        }
        objects.sort_unstable();
        objects.dedup();
        for id in objects {
            self.remove(id);
            if let Some(o) = world.objects.get(&id) {
                self.place(world, o);
            }
        }
        self.let_signs_go(world);
        self.cells.tighten();
        (self.rev, self.moves, self.looks) = (world.rev, Some(world.moves), world.signs.looks());
    }

    /// Each text makes another model, so those that no sign has any more do not stay.
    fn let_signs_go(&mut self, world: &World) {
        let (kinds, gone) = (&mut self.kinds, &mut self.gone);
        self.signs.retain(|(name, kind)| {
            let stays = world.signs.has(name);
            if !stays {
                let old = &mut kinds[*kind as usize];
                gone.extend(old.levels.drain(..).map(|l| l.id));
                old.shape = Arc::new(Shape::new(name.clone(), vec![], vec![], vec![], None));
            }
            stays
        });
    }

    /// Every level has a smaller number than this.
    pub fn level_numbers(&self) -> usize {
        self.levels as usize
    }

    /// Numbers of levels that are not there any more. They are given out again after this.
    pub fn take_gone(&mut self) -> Vec<u32> {
        let gone = std::mem::take(&mut self.gone);
        self.spare.extend(&gone);
        gone
    }

    fn surface(&mut self, world: &World, name: &str) -> Surface {
        let m = material(world, name);
        let color = |p| (p, true);
        let data = |p| (p, false);
        let maps = [
            color(&m.base),
            data(&m.normal),
            data(&m.roughness_map),
            data(&m.opacity),
            data(&m.details[0]),
            data(&m.details[1]),
            data(&m.details[2]),
            data(&m.metallic_map),
            data(&m.coat_map),
        ]
        .map(|(path, color)| {
            let Some(path) = path else { return NONE };
            let key: TextureKey = (path.as_str().into(), color);
            *self.texture_of.entry(key).or_insert_with_key(|key| {
                self.textures.push(key.clone());
                self.textures.len() as u32 - 1
            })
        });
        Surface { material: m, maps }
    }

    fn levels_of(&mut self, world: &World, shape: &Shape) -> Vec<Level> {
        let mut levels: Vec<Level> = vec![];
        for (i, p) in shape.parts.iter().enumerate() {
            let known = self.surface_of.get(&p.material).copied();
            let material = known.unwrap_or_else(|| {
                let new = self.surface(world, &p.material);
                self.surfaces.push(new);
                let number = self.surfaces.len() as u32 - 1;
                self.surface_of.insert(p.material.clone(), number);
                number
            });
            let part = (i as u32, material);
            match levels.iter_mut().find(|l| l.detail == p.detail) {
                Some(l) => l.parts.push(part),
                None => {
                    let id = self.spare.pop().unwrap_or_else(|| {
                        self.levels += 1;
                        self.levels - 1
                    });
                    let bytes = level_bytes(shape, p.detail);
                    levels.push(Level { detail: p.detail, id, parts: vec![part], bytes, facts: None });
                }
            }
        }
        levels.sort_by_key(|l| -l.detail);
        levels
    }

    fn remove(&mut self, id: u64) {
        self.water.remove(&id);
        let Some(at) = self.by_id.remove(&id) else { return };
        let Some(old) = self.placed[at as usize].take() else { return };
        self.free.push(at);
        if let Some(moved) = self.cells.remove(old.spot)
            && let Some(moved) = &mut self.placed[moved as usize]
        {
            moved.spot = old.spot;
        }
    }

    fn place(&mut self, world: &World, o: &Object) {
        if o.kind == model::Kind::Water {
            self.water.insert(o.id, water(o));
        }
        let Some(shape) = world.model_of(o) else {
            if let Some(name) = &o.shape {
                self.missing.entry(name.clone()).or_default().push(o.id);
            }
            return;
        };
        let name = &shape.name;
        let is_sign = o.kind == model::Kind::Sign;
        let known = self.known.get(name).copied();
        let kind = known.unwrap_or_else(|| {
            let levels = self.levels_of(world, shape);
            self.kinds.push(Kind { shape: shape.clone(), levels });
            let number = self.kinds.len() as u32 - 1;
            self.known.insert(name.clone(), number);
            if is_sign {
                self.signs.push((name.clone(), number));
            }
            number
        });
        if is_sign && self.kinds[kind as usize].levels.is_empty() {
            // It was gone for a while.
            let levels = self.levels_of(world, shape);
            self.kinds[kind as usize] = Kind { shape: shape.clone(), levels };
            self.signs.push((name.clone(), kind));
        }
        let (center, radius) = world.sphere(o);
        let details = self.kinds[kind as usize].levels.iter().map(|l| l.detail);
        let reach = match details.filter(|d| *d != COLLISION_DETAIL).min() {
            Some(lowest) if lowest > 0 => radius / lowest as f32,
            Some(_) => f32::INFINITY,
            None => 0.0,
        };
        let at = self.free.pop().unwrap_or_else(|| {
            self.placed.push(None);
            self.placed.len() as u32 - 1
        });
        let spot = self.cells.insert(Ball { center, radius, reach, what: at });
        self.by_id.insert(o.id, at);
        let (xf, collides, id) = (o.transform(), o.collides(), o.id);
        self.placed[at as usize] = Some(Placed { kind, xf, center, radius, collides, id, spot });
    }

    /// What is in sight, grouped so that copies of a model are drawn together. `detail` below 1 takes simpler versions of the models than
    /// usual.
    pub fn visible(
        &self,
        clip: &Mat4,
        view: &View,
        smallest: f32,
        detail: f32,
    ) -> (Vec<Instance>, Vec<Batch>) {
        let camera: &Camera = &view.camera;
        let eye = camera.eye;
        let pixels_per_metre = match camera.flat {
            Some(h) => SCREEN_HEIGHT / h,
            None => SCREEN_HEIGHT / (2.0 * (camera.fov.to_radians() / 2.0).tan()),
        };
        // Pixels that a metre covers, one metre from the eye.
        let scale = pixels_per_metre * MESH_QUALITY * detail;
        let away = |d: f32| if camera.flat.is_some() { 1.0 } else { d.max(0.1) };
        let hidden = view.mode == Mode::Collision;
        // A little to spare, for what is lost by rounding.
        let too_far = |d: f32, radius: f32, reach: f32| {
            (!hidden && reach * scale * 1.001 < away(d)) || radius * scale * 1.001 < smallest * away(d - radius)
        };
        // Kind, level and which one.
        let mut hits: Vec<(u32, u32, u32)> = vec![];
        self.cells.inside(&planes(clip), eye, too_far, |b| {
            let distance = (b.center - eye).length();
            if too_far(distance, b.radius, b.reach) || b.radius / away(distance - b.radius) * scale < smallest {
                return;
            }
            let Some(p) = &self.placed[b.what as usize] else { return };
            let levels = &self.kinds[p.kind as usize].levels;
            let level = match hidden {
                true if !p.collides || levels.is_empty() => None,
                true => levels.iter().position(|l| l.detail == COLLISION_DETAIL).or(Some(0)),
                false => {
                    let size = p.radius * scale / away(distance);
                    levels.iter().position(|l| l.detail != COLLISION_DETAIL && l.detail as f32 <= size)
                }
            };
            hits.extend(level.map(|l| (p.kind, l as u32, b.what)));
        });
        hits.sort_unstable();
        let marked: HashMap<u64, [f32; 4]> = view.marked.iter().copied().collect();
        let mut batches: Vec<Batch> = vec![];
        let mut instances: Vec<Instance> = Vec::with_capacity(hits.len());
        for (kind, level, at) in hits {
            let Some(p) = &self.placed[at as usize] else { continue };
            let (kind, level) = (kind as usize, level as usize);
            let near = ((p.center - eye).length() - p.radius).max(0.0);
            match batches.last_mut().filter(|b| b.kind == kind && b.level == level) {
                Some(b) => {
                    b.count += 1;
                    b.near = b.near.min(near);
                }
                None => batches.push(Batch {
                    kind,
                    level,
                    first: instances.len() as u32,
                    count: 1,
                    near,
                    xf: p.xf,
                }),
            }
            let m = Mat4::from(p.xf).transpose();
            let tint = match hidden {
                true => match self.kinds[kind].levels[level].detail == COLLISION_DETAIL {
                    true => [0.9, 0.4, 0.05, 0.9],
                    false => [0.1, 0.55, 0.2, 0.75],
                },
                false if marked.is_empty() => [0.0; 4],
                false => marked.get(&p.id).copied().unwrap_or_default(),
            };
            instances.push(Instance {
                rows: [m.x_axis.into(), m.y_axis.into(), m.z_axis.into()],
                tint,
            });
        }
        (instances, batches)
    }
}

/// Only saved, or read again: it looks the same.
fn same(new: &Arc<Shape>, old: &Arc<Shape>) -> bool {
    Arc::ptr_eq(new, old) || (new.hash == old.hash && new.parts == old.parts)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::Draft;

    fn list(s: &Scene) -> Vec<(u64, Arc<str>, Vec3, bool)> {
        let one = |p: &Placed| {
            let kind = &s.kinds[p.kind as usize];
            let materials = kind.levels.iter().flat_map(|l| &l.parts).map(|(_, m)| &s.surfaces[*m as usize].material);
            assert!(materials.map(|m| &m.name).eq(kind.shape.parts.iter().map(|p| &p.material)));
            (p.id, kind.shape.name.clone(), p.center, p.collides)
        };
        let mut all: Vec<_> = s.placed.iter().flatten().map(one).collect();
        all.sort_by_key(|p| p.0);
        all
    }

    #[test]
    fn signs_are_drawn_anew_when_their_design_changes() {
        use crate::signs::tests::{learn, state};
        let mut world = World::default();
        learn(&mut world, vec![state("a", 1, "#1a3c8c"), state("b", 1, "#1a3c8c")]);
        let sign = |id: u64, design: &str| {
            let fields = serde_json::json!({"design": design}).to_string();
            let o = serde_json::json!({"id": id, "kind": "sign", "group": "g", "name": "", "pos": [id, 0, 0], "rot": null, "scale": null, "shape": null,
                "nodes": [], "extra": fields, "rev": 0, "by": "a", "why": "", "at": 0});
            (id, Some(serde_json::from_value::<Object>(o).unwrap()))
        };
        world.commit("a", "", Draft { objects: vec![sign(1, "a"), sign(2, "a"), sign(3, "b")], ..Default::default() });
        let mut scene = Scene::of(&world);
        let drawn = |s: &Scene| s.kinds.iter().filter(|k| !k.levels.is_empty()).count();
        assert_eq!((list(&scene).len(), drawn(&scene)), (3, 2));
        assert!(scene.surfaces.iter().any(|s| s.material.name.ends_with("#1a3c8c")) && scene.textures.is_empty());

        let first: Vec<Arc<str>> = scene.kinds.iter().map(|k| k.shape.name.clone()).collect();
        learn(&mut world, vec![state("a", 2, "#0a7c3c"), state("b", 1, "#1a3c8c")]);
        assert!(!scene.is_of(&world));
        scene.follow(&world);
        assert!(scene.is_of(&world));
        assert_eq!(list(&scene), list(&Scene::of(&world)));
        assert!(drawn(&scene) == 2 && !scene.take_gone().is_empty(), "the model of before leaves the card");
        assert!(list(&scene)[0].1 != first[0] && list(&scene)[2].1 == first[1]);

        // Back to what it was, and then nothing.
        learn(&mut world, vec![state("a", 1, "#1a3c8c"), state("b", 1, "#1a3c8c")]);
        scene.follow(&world);
        assert!(list(&scene)[0].1 == first[0] && list(&scene) == list(&Scene::of(&world)) && drawn(&scene) == 2);
        world.commit("a", "", Draft { objects: vec![(1, None), (2, None), (3, None)], ..Default::default() });
        scene.follow(&world);
        assert!(list(&scene).is_empty() && drawn(&scene) == 0);
    }

    #[test]
    fn following_edits_gives_the_same_as_starting_again() {
        let mut world = World::default();
        let object = |id: u64, shape: &str, x: f64| {
            let o = Object {
                id,
                kind: model::Kind::Model,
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
            assert_eq!(scene.is_of(&world), saved.is_empty());
            let before = scene.levels;
            scene.follow(&world);
            assert!(scene.is_of(&world) && scene.levels == before && scene.take_gone().len() < 2);
            let here = |k: &Kind| world.shapes.get(&k.shape.name).is_none_or(|s| Arc::ptr_eq(s, &k.shape));
            assert!(scene.kinds.iter().all(here), "nothing old stays in memory");
        }
        assert_eq!(list(&scene).len(), 3);
        // The new version of a shape has another number than the old one, which is still on the card then.
        assert_eq!(scene.levels, 3);
        // Without the history of what happened in between.
        world.history.clear();
        world.commit("a", "", Draft { objects: vec![(3, None), object(5, "b", 1.0)], ..Default::default() });
        world.history.clear();
        scene.follow(&world);
        assert_eq!(list(&scene), list(&Scene::of(&world)));
    }
}
