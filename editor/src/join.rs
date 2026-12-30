//! Fewer material slots for what loads by distance (see [`crate::stream`]): models that stand on the map once go together
//! per loading square, so that asphalt takes one slot there and not one for every piece that has some.
//!
//! First only numbers are looked at: [`groups`] says what goes together and what that costs. The meshes are made one at a
//! time while they are written, by [`Joined::shape`], for all of them together would not fit in memory beside the game.

use std::collections::{BTreeMap, HashMap};

use glam::{Affine3A, Mat3, Vec3};
use serde_json::Value;

use crate::build::{Mesh, Triangle};
use crate::model::{COLLISION_DETAIL, Fnv, Shape, World, bounds, pack_normal, unpack_normal};
use crate::simplify::{detail_at, in_use_until};

/// Raised when the same members give another mesh than before, so that an export writes them again.
const VERSION: u64 = 1;
/// Metres from the edge of a model at which its levels of detail end. Levels that end about as far share one in the joined
/// model, and the last is for those that never end.
const ENDS: [f32; 7] = [100.0, 150.0, 200.0, 350.0, 500.0, 700.0, 1000.0];
const CLASSES: usize = ENDS.len() + 1;
/// Triangles that may be held twice to save one slot. The game has room for about nine thousand for each slot.
const SLOT: u64 = 5_000;
/// A material with more triangles than this in one model stays by itself: in a larger model they would be drawn from farther
/// away, and also when only another corner of it is in view. On Groningen 5,000 draws 8% more triangles than no joining at
/// all and has 700 m around the car loaded where that had 400; without this limit it is 33% and 800 m.
const HEAVY: u32 = 5_000;
/// A joined model of more triangles is divided by material, which takes no more slots: the game makes a model in one frame.
const FULL: u64 = 30_000;

/// Whether a material of a model is worth a slot of its own.
pub fn is_heavy(shape: &Shape, material: &str) -> bool {
    let own = shape.finest_parts().filter(|p| p.material == material);
    own.map(|p| p.index_count / 3).sum::<u32>() > HEAVY
}

/// Materials that are equal but for their name -> the first of them.
pub type Same<'a> = HashMap<&'a str, &'a str>;

pub fn same(world: &World) -> Same<'_> {
    let mut first: BTreeMap<String, &str> = BTreeMap::new();
    let mut names: Vec<&str> = world.materials.keys().map(|k| &**k).collect();
    names.sort_unstable();
    let looks = names.into_iter().filter_map(|name| {
        let mut json: Value = serde_json::from_str(&world.materials[name].json).ok()?;
        let fields = json.as_object_mut()?;
        // What the wheels feel comes from the collision meshes, which keep their own materials.
        for k in ["name", "mapTo", "persistentId", "groundType", "groundDepth"] {
            fields.remove(k);
        }
        Some((name, *first.entry(json.to_string()).or_insert(name)))
    });
    looks.collect()
}

/// A model that is placed, or some of its materials.
#[derive(Clone)]
pub struct Member<'a> {
    pub shape: &'a Shape,
    /// To metres from the corner of the square.
    pub at: Affine3A,
    pub materials: Vec<&'a str>,
}

/// One level of detail of a member.
struct Step {
    detail: i32,
    class: usize,
    /// Metres from the middle of the member; none when it does not end.
    end: Option<f32>,
}

impl Member<'_> {
    fn middle(&self) -> Vec3 {
        self.at.transform_point3(self.shape.center())
    }

    /// Finest first.
    fn steps(&self) -> Vec<Step> {
        let m = self.at.matrix3;
        let scale = [m.x_axis, m.y_axis, m.z_axis].map(|a| a.length());
        let radius = self.shape.radius() * scale.into_iter().fold(0.0, f32::max);
        let parts = self.shape.parts.iter();
        let mut details: Vec<i32> = parts
            .map(|p| p.detail)
            .filter(|d| *d != COLLISION_DETAIL)
            .collect();
        details.sort_unstable_by_key(|d| -d);
        details.dedup();
        let step = |detail: i32| {
            if detail <= 2 {
                return Step {
                    detail,
                    class: CLASSES - 1,
                    end: None,
                };
            }
            let end = in_use_until(radius, detail);
            // Detail numbers are whole, so a level ends a little beside where it was meant to.
            let edge = (end - radius) * 0.98 - 1.0;
            let class = ENDS.iter().position(|e| edge <= *e).unwrap_or(CLASSES - 1);
            Step {
                detail,
                class,
                end: Some(end),
            }
        };
        details.into_iter().map(step).collect()
    }

    /// Triangles that are drawn as long as levels of this class are, per material.
    fn drawn(&self, steps: &[Step], class: usize) -> impl Iterator<Item = (&str, u64)> {
        let detail = steps.iter().find(|s| s.class >= class).map(|s| s.detail);
        let parts = self.shape.parts.iter();
        parts
            .filter(move |p| Some(p.detail) == detail && self.materials.contains(&&*p.material))
            .map(|p| (p.material.as_str(), u64::from(p.index_count / 3)))
    }
}

/// Members that go together, as numbers in the list they came from.
pub struct Group {
    pub members: Vec<usize>,
    /// Bit n: the joined model has a level that ends where those of class n do.
    classes: u16,
    /// Triangles over all levels, per material.
    materials: BTreeMap<String, u64>,
}

/// A group while it grows. Materials are numbers.
struct Growing {
    members: Vec<usize>,
    classes: u16,
    /// Triangles that are drawn in each class.
    triangles: [u64; CLASSES],
    materials: Vec<u64>,
}

impl Growing {
    fn held(&self, classes: u16) -> u64 {
        let all = self.triangles.iter().enumerate();
        all.filter(|(n, _)| classes & (1 << n) != 0)
            .map(|(_, t)| t)
            .sum()
    }

    /// Triangles that are saved when both become one, a slot counted as [`SLOT`].
    fn gain(&self, other: &Self) -> i64 {
        let shared = self.materials.iter().zip(&other.materials);
        let shared: u32 = shared.map(|(a, b)| (a & b).count_ones()).sum();
        let all = self.classes | other.classes;
        let more = |g: &Self| g.held(all) - g.held(g.classes);
        i64::from(shared) * SLOT as i64 - (more(self) + more(other)) as i64
    }

    fn take(&mut self, other: Self) {
        self.members.extend(other.members);
        self.classes |= other.classes;
        for (a, b) in self.triangles.iter_mut().zip(other.triangles) {
            *a += b;
        }
        for (a, b) in self.materials.iter_mut().zip(other.materials) {
            *a |= b;
        }
    }
}

/// What goes together of the models of one square. A model that has no level where another in its group has one holds the
/// finer one twice, so what differs much in its levels stays apart unless that saves enough slots.
pub fn groups(members: &[Member], same: &Same) -> Vec<Group> {
    let steps: Vec<Vec<Step>> = members.iter().map(Member::steps).collect();
    let mut numbers: HashMap<&str, usize> = HashMap::new();
    for m in members.iter().flat_map(|m| &m.materials) {
        let next = numbers.len();
        numbers.entry(same.get(m).unwrap_or(m)).or_insert(next);
    }
    let words = numbers.len().div_ceil(64);
    let mut by_classes: BTreeMap<u16, Growing> = BTreeMap::new();
    for (n, m) in members.iter().enumerate() {
        let mut materials = vec![0u64; words];
        for name in &m.materials {
            let i = numbers[*same.get(name).unwrap_or(name)];
            materials[i / 64] |= 1 << (i % 64);
        }
        let new = Growing {
            members: vec![n],
            classes: steps[n].iter().fold(0, |a, s| a | 1 << s.class),
            triangles: std::array::from_fn(|c| m.drawn(&steps[n], c).map(|d| d.1).sum()),
            materials,
        };
        match by_classes.get_mut(&new.classes) {
            Some(g) => g.take(new),
            None => drop(by_classes.insert(new.classes, new)),
        }
    }
    let mut growing: Vec<Growing> = by_classes.into_values().collect();
    loop {
        let pairs = (0..growing.len()).flat_map(|a| (0..a).map(move |b| (a, b)));
        let best = pairs
            .map(|(a, b)| (growing[a].gain(&growing[b]), a, b))
            .max();
        let Some((_, a, b)) = best.filter(|b| b.0 > 0) else {
            break;
        };
        let other = growing.swap_remove(a);
        growing[b].take(other);
    }
    let done = growing.into_iter().map(|mut g| {
        g.members.sort_unstable();
        let mut materials: BTreeMap<String, u64> = BTreeMap::new();
        for &n in &g.members {
            for class in (0..CLASSES).filter(|c| g.classes & (1 << c) != 0) {
                for (name, count) in members[n].drawn(&steps[n], class) {
                    let name = *same.get(name).unwrap_or(&name);
                    *materials.entry(name.to_owned()).or_default() += count;
                }
            }
        }
        materials.retain(|_, count| *count > 0);
        Group {
            members: g.members,
            classes: g.classes,
            materials,
        }
    });
    done.filter(|g| !g.materials.is_empty()).collect()
}

/// One model of a group: some of its materials.
pub struct Joined<'a> {
    pub name: String,
    pub members: Vec<Member<'a>>,
    classes: u16,
    /// Name in a member -> name here.
    materials: BTreeMap<&'a str, String>,
    pub triangles: u64,
    pub slots: u64,
}

impl Group {
    /// The models of this group, each with a part of the materials.
    pub fn models<'a>(&self, name: &str, all: &[Member<'a>], same: &Same) -> Vec<Joined<'a>> {
        let total: u64 = self.materials.values().sum();
        // Doubles, and a material goes by its name: one change must not move all others to another model.
        let count = total.div_ceil(FULL).next_power_of_two();
        let mut models: BTreeMap<u64, Vec<(&String, u64)>> = BTreeMap::new();
        for (material, triangles) in &self.materials {
            let mut h = Fnv(5);
            h.write(material.as_bytes());
            let list = models.entry((h.0 >> 32) % count).or_default();
            list.push((material, *triangles));
        }
        let model = |(n, list): (u64, Vec<(&String, u64)>)| {
            let mut materials = BTreeMap::new();
            let mut members = vec![];
            for &i in &self.members {
                let mut m = all[i].clone();
                m.materials.retain(|own| {
                    let to = same.get(own).unwrap_or(own);
                    let here = list.iter().any(|(l, _)| l == to);
                    if here {
                        materials.insert(*own, (*to).to_owned());
                    }
                    here
                });
                if !m.materials.is_empty() {
                    members.push(m);
                }
            }
            Joined {
                name: format!("{name}_{:x}_{n}.dae", self.classes),
                members,
                classes: self.classes,
                materials,
                triangles: list.iter().map(|l| l.1).sum(),
                slots: list.len() as u64,
            }
        };
        models.into_iter().map(model).collect()
    }
}

impl Joined<'_> {
    /// Changes when the mesh does, without making it.
    pub fn print(&self) -> u64 {
        let mut h = Fnv(VERSION);
        h.write(self.name.as_bytes());
        for m in &self.members {
            h.write(&m.shape.hash.to_le_bytes());
            h.write(bytemuck::cast_slice(&m.at.to_cols_array()));
            for own in &m.materials {
                h.write(own.as_bytes());
                h.write(self.materials[own].as_bytes());
            }
        }
        h.0
    }

    pub fn shape(&self) -> Shape {
        let steps: Vec<Vec<Step>> = self.members.iter().map(Member::steps).collect();
        let classes = (0..CLASSES).filter(|c| self.classes & (1 << c) != 0);
        let mut levels: Vec<(usize, BTreeMap<&str, Vec<Triangle>>)> = vec![];
        for class in classes {
            let mut level: BTreeMap<&str, Vec<Triangle>> = BTreeMap::new();
            for (m, steps) in self.members.iter().zip(&steps) {
                let Some(step) = steps.iter().find(|s| s.class >= class) else {
                    continue;
                };
                self.gather(m, step.detail, &mut level);
            }
            levels.push((class, level));
        }
        let points = levels.iter().flat_map(|l| l.1.values().flatten().flatten());
        let (min, max) = bounds(points.map(|v| Vec3::from(v.pos)));
        let (middle, radius) = ((min + max) / 2.0, (max - min).length() / 2.0);

        let mut mesh = Mesh::default();
        let (mut far, mut last) = (0f32, i32::MAX);
        for (class, level) in levels {
            // As far as the farthest member of it goes, seen from its far side.
            let ends = self.members.iter().zip(&steps).flat_map(|(m, steps)| {
                let off = (m.middle() - middle).length();
                let own = steps.iter().filter(|s| s.class == class);
                own.map(move |s| s.end.map_or(f32::MAX, |e| e + off))
            });
            far = ends.fold(far, f32::max);
            let detail = match far == f32::MAX {
                true => 2,
                false => detail_at(radius, far - radius),
            };
            // A level that would end where a finer one does is never drawn.
            if detail >= last {
                continue;
            }
            last = detail;
            for (material, list) in level {
                mesh.triangles.insert((detail, material.to_owned()), list);
            }
        }
        mesh.into_shape(self.name.as_str().into(), None, None)
    }

    fn gather<'b>(&'b self, m: &Member, detail: i32, level: &mut BTreeMap<&'b str, Vec<Triangle>>) {
        let plain = m.at.matrix3 == glam::Mat3A::IDENTITY;
        // Normals of a stretched model lean the other way, and a mirrored one is wound the other way.
        let upright = Mat3::from(m.at.matrix3).inverse().transpose();
        let mirrored = m.at.matrix3.determinant() < 0.0;
        let (vertices, indices) = (m.shape.vertices(), m.shape.indices());
        for p in m.shape.parts.iter().filter(|p| p.detail == detail) {
            if !m.materials.contains(&&*p.material) {
                continue;
            }
            let list = level.entry(&self.materials[&*p.material]).or_default();
            let from = p.first_index as usize;
            for t in indices[from..from + p.index_count as usize].chunks_exact(3) {
                let mut corners: Triangle = std::array::from_fn(|i| {
                    let mut v = vertices[(p.first_vertex + t[i]) as usize];
                    v.pos = m.at.transform_point3(v.pos.into()).into();
                    if !plain {
                        let n = upright * unpack_normal(v.normal);
                        v.normal = pack_normal(n.normalize_or(Vec3::Z));
                    }
                    v
                });
                if mirrored {
                    corners.swap(1, 2);
                }
                list.push(corners);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Material, Vertex};
    use serde_json::json;
    use std::sync::Arc;

    /// A square of `side` metres in as many triangles as asked, per level of detail.
    fn model(name: &str, side: f32, levels: &[(i32, &str, usize)]) -> Shape {
        let vertex = |x: f32, y: f32| Vertex {
            pos: [x, y, 0.0],
            normal: pack_normal(Vec3::Z),
            uv: [x, y],
        };
        let mut mesh = Mesh::default();
        for (detail, material, count) in levels {
            let list = mesh
                .triangles
                .entry((*detail, (*material).to_owned()))
                .or_default();
            for i in 0..*count {
                let (a, b) = (i as f32 / *count as f32, (i + 1) as f32 / *count as f32);
                list.push([
                    vertex(0.0, 0.0),
                    vertex(side, a * side),
                    vertex(side, b * side),
                ]);
            }
        }
        mesh.into_shape(name.into(), None, None)
    }

    fn at(x: f32, y: f32) -> Affine3A {
        Affine3A::from_translation(Vec3::new(x, y, 0.0))
    }

    fn all<'a>(shape: &'a Shape, at: Affine3A) -> Member<'a> {
        Member {
            shape,
            at,
            materials: shape.materials(),
        }
    }

    fn area(shape: &Shape) -> f32 {
        let of = |t: [Vec3; 3]| (t[1] - t[0]).cross(t[2] - t[0]).z / 2.0;
        let parts = shape.finest_parts();
        parts
            .flat_map(|p| (0..p.index_count / 3).map(move |n| of(shape.triangle(p, n))))
            .sum()
    }

    /// Metres from `eye` at which the levels of a placed shape end, and the triangles of each.
    fn seen(m: &Member, eye: Vec3) -> u32 {
        let far = (m.middle() - eye).length();
        let steps = m.steps();
        let step = steps.iter().find(|s| s.end.is_none_or(|e| far <= e));
        let parts = m.shape.parts.iter();
        let drawn = parts.filter(|p| Some(p.detail) == step.map(|s| s.detail));
        drawn.map(|p| p.index_count / 3).sum()
    }

    #[test]
    fn equal_materials_are_one_and_what_only_wheels_feel_does_not_count() {
        let mut w = World::default();
        for (name, colour, ground) in [("a", 1, "x"), ("b", 1, "y"), ("c", 2, "x")] {
            let v = json!({"name": name, "mapTo": name, "groundType": ground, "Stages": [{"baseColorFactor": colour}]});
            let m = Material::parse(name, &v).unwrap();
            w.materials.insert(name.into(), Arc::new(m));
        }
        let same = same(&w);
        assert_eq!((same["a"], same["b"], same["c"]), ("a", "a", "c"));
    }

    #[test]
    fn a_joined_model_is_what_it_was_made_of() {
        let (a, b) = (
            model("a", 10.0, &[(2, "wall", 4), (2, "roof", 1)]),
            model("b", 10.0, &[(2, "brick", 2)]),
        );
        // Turned, twice as long, and mirrored.
        let turned = Affine3A::from_cols_array(&[
            0.0, 2.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 50.0, 60.0, 3.0,
        ]);
        let members = [all(&a, at(0.0, 0.0)), all(&b, turned)];
        let same = Same::from([("wall", "wall"), ("roof", "roof"), ("brick", "wall")]);
        let groups = groups(&members, &same);
        assert_eq!(groups.len(), 1);
        let models = groups[0].models("j", &members, &same);
        assert_eq!((models.len(), models[0].slots), (1, 2));
        let made = models[0].shape();
        assert_eq!(made.materials(), ["roof", "wall"]);
        assert_eq!(models[0].triangles, 7);
        // Mirrored triangles still face up: all of the surface counts, none against another.
        assert!(
            (area(&made) - (50.0 + 50.0 + 100.0)).abs() < 0.01,
            "{}",
            area(&made)
        );
        assert_eq!(
            (made.min, made.max),
            (Vec3::ZERO, Vec3::new(60.0, 80.0, 3.0))
        );
        assert!(
            made.vertices()
                .iter()
                .all(|v| unpack_normal(v.normal).z > 0.99)
        );
    }

    #[test]
    fn nothing_gets_simpler_or_disappears_sooner_than_it_did() {
        let detail = |side: f32, edge: f32| detail_at(side * 0.5f32.sqrt(), edge);
        let fine = |name: &str| {
            let levels = [
                (detail(100.0, 200.0), "grass", 900),
                (detail(100.0, 500.0), "grass", 300),
                (2, "grass", 100),
            ];
            model(name, 100.0, &levels)
        };
        let (a, b) = (fine("a"), fine("b"));
        let near = model("c", 100.0, &[(detail(100.0, 150.0), "grass", 50)]);
        let plain = model("d", 100.0, &[(2, "grass", 40)]);
        let members = [
            all(&a, at(0.0, 0.0)),
            all(&b, at(150.0, 0.0)),
            all(&near, at(0.0, 150.0)),
            all(&plain, at(150.0, 150.0)),
        ];
        let same = Same::from([("grass", "grass")]);
        let groups = groups(&members, &same);
        assert_eq!(
            groups.len(),
            1,
            "one material, and few triangles held twice"
        );
        let models = groups[0].models("j", &members, &same);
        let made = models[0].shape();
        let details: std::collections::BTreeSet<i32> =
            made.parts.iter().map(|p| p.detail).collect();
        assert_eq!(details.len(), 4, "{details:?}");
        let joined = all(&made, at(0.0, 0.0));
        for x in (-1500..1700).step_by(20) {
            let eye = Vec3::new(x as f32, x as f32 / 3.0, 2.0);
            let before: u32 = members.iter().map(|m| seen(m, eye)).sum();
            assert!(
                seen(&joined, eye) >= before,
                "from {eye}: {} of {before}",
                seen(&joined, eye)
            );
        }
        // And not all of it from anywhere.
        assert_eq!(seen(&joined, Vec3::new(9000.0, 0.0, 0.0)), 100 + 100 + 40);
    }

    #[test]
    fn a_large_group_is_divided_without_more_slots() {
        let names: Vec<String> = (0..12).map(|i| format!("m{i}")).collect();
        let levels: Vec<_> = names.iter().map(|n| (2, n.as_str(), 4000)).collect();
        let (a, b) = (model("a", 10.0, &levels), model("b", 10.0, &levels));
        let members = [all(&a, at(0.0, 0.0)), all(&b, at(20.0, 0.0))];
        let same: Same = names.iter().map(|n| (n.as_str(), n.as_str())).collect();
        let models = groups(&members, &same)[0].models("j", &members, &same);
        assert!(models.len() > 1);
        assert_eq!(models.iter().map(|m| m.slots).sum::<u64>(), 12);
        let triangles = |s: &Shape| s.triangles() as u64;
        let made: Vec<Shape> = models.iter().map(Joined::shape).collect();
        assert_eq!(made.iter().map(triangles).sum::<u64>(), 96_000);
        let prints: std::collections::HashSet<u64> = models.iter().map(Joined::print).collect();
        assert_eq!(prints.len(), models.len());
    }

    #[test]
    fn a_heavy_material_keeps_its_slot() {
        let s = model("a", 10.0, &[(2, "leaves", 5001), (2, "bark", 5000)]);
        assert!(is_heavy(&s, "leaves") && !is_heavy(&s, "bark"));
    }
}
