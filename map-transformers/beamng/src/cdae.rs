//! The compiled model format of the game, version 31: https://documentation.beamng.com/modding/file_formats/cdae/
//! Writing it directly saves the game the conversion from COLLADA, which takes minutes for a city and freezes it while driving.
//!
//! Triangles are clockwise seen from outside and the V of a texture runs down, both the reverse of COLLADA and of the editor.

use std::collections::BTreeMap;

use anyhow::{Context, Result, bail};
use glam::{Vec2, Vec3};

/// The game draws with 16 bit indices.
pub const MOST_VERTICES: usize = 65_000;

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Vertex {
    pub pos: Vec3,
    pub normal: Vec3,
    /// As in the editor: V runs up.
    pub uv: Vec2,
}

/// Triangles of one material, counterclockwise seen from outside.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Surface {
    pub material: usize,
    pub vertices: Vec<Vertex>,
    pub indices: Vec<u32>,
}

/// What is drawn while the model covers at least `size` pixels; -1 is what cars hit.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Level {
    pub size: i32,
    pub surfaces: Vec<Surface>,
}

/// A model: its materials by name, and its levels, the most detailed first. A level without surfaces draws nothing.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Model {
    pub materials: Vec<String>,
    pub levels: Vec<Level>,
}

const INFO: &str = "\r\n\r\n\r\nWelcome! This is a binary file :D\r\nPlease read the docs at https://go.beamng.com/shapeMessagepackFileformat\r\n\r\n\r\n";
const VERSION: u32 = 31 | 124 << 16;
const INDEXED: u32 = 0x2000_0000;

#[derive(Default)]
struct Out(Vec<u8>);

impl Out {
    fn int(&mut self, v: i64) {
        match v {
            0..=127 => self.0.push(v as u8),
            -32..=-1 => self.0.push(v as i8 as u8),
            128.. => {
                self.0.push(0xce);
                self.0.extend((v as u32).to_be_bytes());
            }
            _ => {
                self.0.push(0xd2);
                self.0.extend((v as i32).to_be_bytes());
            }
        }
    }
    /// The game writes a whole number as such, also where it holds a fraction elsewhere.
    fn float(&mut self, v: f32) {
        if v.fract() == 0.0 && v.abs() < 1e9 {
            return self.int(v as i64);
        }
        self.0.push(0xca);
        self.0.extend(v.to_be_bytes());
    }
    fn floats(&mut self, v: &[f32]) {
        self.0.push(0x90 | v.len() as u8);
        v.iter().for_each(|f| self.float(*f));
    }
    fn text(&mut self, s: &str) {
        match s.len() {
            n @ 0..=31 => self.0.push(0xa0 | n as u8),
            n @ 32..=255 => self.0.extend([0xd9, n as u8]),
            n => {
                self.0.push(0xda);
                self.0.extend((n as u16).to_be_bytes());
            }
        }
        self.0.extend(s.as_bytes());
    }
    /// How many, the size of one, and all of them as bytes.
    fn vector<T: bytemuck::NoUninit>(&mut self, size: usize, v: &[T]) {
        let bytes: &[u8] = bytemuck::cast_slice(v);
        debug_assert_eq!(bytes.len() % size, 0);
        self.int((bytes.len() / size) as i64);
        self.int(size as i64);
        self.0.push(0xc6);
        self.0.extend((bytes.len() as u32).to_be_bytes());
        self.0.extend(bytes);
    }
}

struct Around {
    min: Vec3,
    max: Vec3,
}

impl Around {
    fn of(points: impl Iterator<Item = Vec3>) -> Self {
        let none = Self { min: Vec3::MAX, max: Vec3::MIN };
        let all = points.fold(none, |a, p| Self { min: a.min.min(p), max: a.max.max(p) });
        match all.min.x <= all.max.x {
            true => all,
            false => Self { min: Vec3::ZERO, max: Vec3::ZERO },
        }
    }
    fn middle(&self) -> Vec3 {
        (self.min + self.max) / 2.0
    }
    fn write(&self, out: &mut Out) {
        out.floats(&[self.min.to_array(), self.max.to_array()].concat());
    }
}

fn radius(points: impl Iterator<Item = Vec3>, middle: Vec3) -> f32 {
    points.map(|p| p.distance_squared(middle)).fold(0.0, f32::max).sqrt()
}

/// Per vertex the direction in which U grows, and which side the third axis is on.
fn tangents(vertices: &[Vertex], indices: &[u32]) -> Vec<[f32; 4]> {
    let mut along = vec![(Vec3::ZERO, Vec3::ZERO); vertices.len()];
    for t in indices.chunks_exact(3) {
        let [a, b, c] = [0, 1, 2].map(|i| &vertices[t[i] as usize]);
        let (e, f) = (b.pos - a.pos, c.pos - a.pos);
        let (d, g) = (b.uv - a.uv, c.uv - a.uv);
        let det = d.x * g.y - g.x * d.y;
        if det.abs() < 1e-12 {
            continue;
        }
        // V down, as it is written.
        let u = (e * g.y - f * d.y) / det;
        let v = -(f * d.x - e * g.x) / det;
        for i in t {
            let s = &mut along[*i as usize];
            s.0 += u.normalize_or_zero();
            s.1 += v.normalize_or_zero();
        }
    }
    let each = vertices.iter().zip(along).map(|(v, (u, down))| {
        let n = v.normal;
        let flat = (u - n * n.dot(u)).normalize_or_zero();
        if flat == Vec3::ZERO {
            let any = n.any_orthonormal_vector();
            return [any.x, any.y, any.z, 1.0];
        }
        let side = if n.cross(flat).dot(down) < 0.0 { -1.0 } else { 1.0 };
        [flat.x, flat.y, flat.z, side]
    });
    each.collect()
}

/// Surfaces of one level as meshes that 16 bit indices can count. Each is an object of the model.
fn meshes(level: &Level) -> Vec<Vec<Surface>> {
    let mut out: Vec<Vec<Surface>> = vec![];
    let mut room = 0;
    for s in level.surfaces.iter().filter(|s| !s.indices.is_empty()) {
        if s.vertices.len() <= MOST_VERTICES {
            if s.vertices.len() > room {
                out.push(vec![]);
                room = MOST_VERTICES;
            }
            room -= s.vertices.len();
            out.last_mut().expect("pushed").push(s.clone());
            continue;
        }
        room = 0;
        let mut new = vec![u32::MAX; s.vertices.len()];
        let mut own = Surface { material: s.material, ..Default::default() };
        let mut used: Vec<u32> = vec![];
        for t in s.indices.chunks_exact(3) {
            if own.vertices.len() + 3 > MOST_VERTICES {
                out.push(vec![std::mem::replace(&mut own, Surface { material: s.material, ..Default::default() })]);
                used.drain(..).for_each(|i| new[i as usize] = u32::MAX);
            }
            for &i in t {
                let n = &mut new[i as usize];
                if *n == u32::MAX {
                    *n = own.vertices.len() as u32;
                    own.vertices.push(s.vertices[i as usize]);
                    used.push(i);
                }
                own.indices.push(*n);
            }
        }
        out.push(vec![own]);
    }
    out
}

/// One mesh with several materials, and nothing for an empty one.
fn mesh(out: &mut Out, surfaces: Option<&Vec<Surface>>) {
    let Some(surfaces) = surfaces else {
        return out.int(4);
    };
    let count = surfaces.iter().map(|s| s.vertices.len()).sum();
    let (mut pos, mut uv, mut normal, mut tangent) =
        (Vec::with_capacity(count), Vec::with_capacity(count), Vec::with_capacity(count), Vec::with_capacity(count));
    let (mut indices, mut draws): (Vec<u32>, Vec<u32>) = (vec![], vec![]);
    for s in surfaces {
        let first = pos.len() as u32;
        draws.extend([indices.len() as u32, s.indices.len() as u32, s.material as u32 | INDEXED]);
        // Clockwise.
        indices.extend(s.indices.chunks_exact(3).flat_map(|t| [t[2] + first, t[1] + first, t[0] + first]));
        for v in &s.vertices {
            pos.push(v.pos.to_array());
            uv.push([v.uv.x, 1.0 - v.uv.y]);
            normal.push(v.normal.to_array());
        }
        tangent.extend(tangents(&s.vertices, &s.indices));
    }
    let points = || pos.iter().map(|p| Vec3::from(*p));
    let around = Around::of(points());
    out.int(0);
    out.int(1);
    out.int(1);
    out.int(-1);
    around.write(out);
    out.floats(&around.middle().to_array());
    out.float(radius(points(), around.middle()));
    out.vector(12, &pos);
    out.vector(8, &uv);
    out.vector::<u8>(8, &[]);
    out.vector::<u8>(4, &[]);
    out.vector(12, &normal);
    out.vector::<u8>(1, &[]);
    out.vector(12, &draws);
    out.vector(4, &indices);
    out.vector(16, &tangent);
    out.int(pos.len() as i64);
    out.int(0);
}

impl Model {
    pub fn triangles(&self) -> usize {
        self.levels.iter().flat_map(|l| &l.surfaces).map(|s| s.indices.len() / 3).sum()
    }

    /// Laid out as the game does for a COLLADA file: base00 holds start01 and collision-1.
    pub fn write(&self) -> Vec<u8> {
        let mut names: Vec<String> = vec![];
        let mut name = |s: &str| -> i32 {
            let at = names.iter().position(|n| n == s).unwrap_or(names.len());
            if at == names.len() {
                names.push(s.to_owned());
            }
            at as i32
        };
        let drawn: Vec<(&Level, Vec<Vec<Surface>>)> =
            self.levels.iter().filter(|l| l.size >= 0).map(|l| (l, meshes(l))).collect();
        let hit: Vec<Vec<Surface>> = self.levels.iter().filter(|l| l.size < 0).flat_map(meshes).collect();
        let most = drawn.iter().map(|(_, m)| m.len()).max().unwrap_or(0).max(1);

        // Every object hangs from a node of its own. Name, parent, first object, first child, next sibling.
        let objects = most + usize::from(!hit.is_empty());
        let mut nodes: Vec<[i32; 5]> = vec![
            [name("base00"), -1, -1, 1, -1],
            [name("collision-1"), 0, -1, -1, 2],
            [name("start01"), 0, -1, 3, -1],
        ];
        // Name, meshes, first mesh, node, next sibling, decal.
        let mut list: Vec<[i32; 6]> = vec![];
        let mut all: Vec<Option<&Vec<Surface>>> = vec![];
        let mut object_names = vec![];
        for i in 0..objects {
            let own = if i < most { format!("part{i}_a") } else { "Colmesh".to_owned() };
            let node = if i < most { format!("part{i}_a2") } else { "Colmesh-1".to_owned() };
            let next = if i + 1 < objects { nodes.len() as i32 + 1 } else { -1 };
            let from = all.len() as i32;
            all.extend(drawn.iter().map(|(_, m)| m.get(i).filter(|_| i < most)));
            if i == most {
                all.extend(hit.iter().map(Some));
            }
            list.push([name(&own), all.len() as i32 - from, from, nodes.len() as i32, -1, -1]);
            nodes.push([name(&node), 2, i as i32, -1, next]);
            object_names.push(own);
        }

        let mut details: Vec<[u32; 13]> = vec![];
        let mut detail = |label: String, size: i32, m: &[Vec<Surface>]| {
            let triangles: usize = m.iter().flatten().map(|s| s.indices.len() / 3).sum();
            let none = (-1f32).to_bits();
            let n = details.len() as u32;
            details.push([name(&label) as u32, 0, n, (size as f32).to_bits(), none, none, triangles as u32, 0, 0, 0, 0, 0, 0]);
        };
        for (l, m) in &drawn {
            let kind = if m.is_empty() { "nulldetail" } else { "detail" };
            detail(format!("{kind}{}", l.size), l.size, m);
        }
        // Each mesh is a collision detail of its own, as the game makes of Colmesh-1, Colmesh-2...
        for (i, m) in hit.iter().enumerate() {
            let label = if i == 0 { "collision-1".to_owned() } else { format!("Collision-{}", i + 1) };
            detail(label, -(i as i32) - 1, std::slice::from_ref(m));
        }

        let points = || {
            let own = drawn.iter().flat_map(|(_, m)| m).chain(&hit).flatten();
            own.flat_map(|s| s.vertices.iter().map(|v| v.pos))
        };
        let around = Around::of(points());
        let middle = around.middle();
        let mut out = Out::default();
        let last = drawn.last().map_or(0, |(l, _)| l.size);
        out.int(i64::from(last));
        out.int(drawn.len() as i64 - 1);
        // Half the diagonal of the box: the game chooses the level of detail by it.
        out.float((around.max - middle).length());
        out.float((around.max - middle).length());
        out.floats(&middle.to_array());
        around.write(&mut out);
        let still = nodes.len();
        out.vector(20, &nodes);
        out.vector(24, &list);
        out.vector(4, &[0i32]);
        out.vector(4, &[0i32]);
        out.vector(4, &[still as i32]);
        out.vector(4, &[objects as i32]);
        out.vector(8, &vec![[0i16, 0, 0, 32767]; still]);
        out.vector(12, &vec![[0f32; 3]; still]);
        for size in [8, 12, 4, 12, 12, 8, 12, 8] {
            out.vector::<u8>(size, &[]);
        }
        out.vector(12, &vec![[1f32.to_bits(), 0, 0]; objects]);
        out.vector::<u8>(8, &[]);
        out.vector(52, &details);
        out.int(names.len() as i64);
        names.iter().for_each(|n| out.text(n));
        out.int(all.len() as i64);
        all.iter().for_each(|m| mesh(&mut out, *m));
        out.int(0);
        out.int(self.materials.len() as i64);
        for (i, m) in self.materials.iter().enumerate() {
            out.text(m);
            [3, i as i64, 0xffff_ffff, 0xffff_ffff].iter().for_each(|v| out.int(*v));
            out.float(1.0);
            out.float(1.0);
        }

        let mut head = Out(vec![0x84]);
        head.text("info");
        head.text(INFO);
        head.text("compression");
        head.0.push(0xc2);
        head.text("bodysize");
        head.int(out.0.len() as i64);
        head.text("objectNames");
        head.0.push(0xdc);
        head.0.extend((object_names.len() as u16).to_be_bytes());
        object_names.iter().for_each(|n| head.text(n));
        [&VERSION.to_le_bytes()[..], &(head.0.len() as u32).to_le_bytes(), &head.0, &out.0].concat()
    }
}

/// A value as it is in the file.
#[derive(Clone, Debug, PartialEq)]
enum Token {
    Number(f64),
    Text(String),
    Bytes(Vec<u8>),
    List(Vec<Token>),
    Fields(BTreeMap<String, Token>),
    Flag(bool),
}

struct In<'a>(&'a [u8]);

impl In<'_> {
    fn take<const N: usize>(&mut self) -> Result<[u8; N]> {
        let (own, rest) = self.0.split_first_chunk::<N>().context("the file ends too early")?;
        self.0 = rest;
        Ok(*own)
    }
    fn bytes(&mut self, n: usize) -> Result<Vec<u8>> {
        let own = self.0.get(..n).context("the file ends too early")?.to_vec();
        self.0 = &self.0[n..];
        Ok(own)
    }
    fn text(&mut self, n: usize) -> Result<Token> {
        Ok(Token::Text(String::from_utf8_lossy(&self.bytes(n)?).into_owned()))
    }
    fn list(&mut self, n: usize) -> Result<Token> {
        Ok(Token::List((0..n).map(|_| self.token()).collect::<Result<_>>()?))
    }
    fn token(&mut self) -> Result<Token> {
        let number = |v: f64| Ok(Token::Number(v));
        let [kind] = self.take()?;
        match kind {
            0..=0x7f => number(f64::from(kind)),
            0x80..=0x8f => {
                let mut fields = BTreeMap::new();
                for _ in 0..kind & 15 {
                    let Token::Text(k) = self.token()? else { bail!("a field has no name") };
                    fields.insert(k, self.token()?);
                }
                Ok(Token::Fields(fields))
            }
            0x90..=0x9f => self.list(usize::from(kind & 15)),
            0xa0..=0xbf => self.text(usize::from(kind & 31)),
            0xc2 | 0xc3 => Ok(Token::Flag(kind == 0xc3)),
            0xc4 => {
                let n = usize::from(self.take::<1>()?[0]);
                Ok(Token::Bytes(self.bytes(n)?))
            }
            0xc5 => {
                let n = usize::from(u16::from_be_bytes(self.take()?));
                Ok(Token::Bytes(self.bytes(n)?))
            }
            0xc6 => {
                let n = u32::from_be_bytes(self.take()?) as usize;
                Ok(Token::Bytes(self.bytes(n)?))
            }
            0xca => number(f64::from(f32::from_be_bytes(self.take()?))),
            0xcb => number(f64::from_be_bytes(self.take()?)),
            0xcc => number(f64::from(self.take::<1>()?[0])),
            0xcd => number(f64::from(u16::from_be_bytes(self.take()?))),
            0xce => number(f64::from(u32::from_be_bytes(self.take()?))),
            0xd0 => number(f64::from(i8::from_be_bytes(self.take()?))),
            0xd1 => number(f64::from(i16::from_be_bytes(self.take()?))),
            0xd2 => number(f64::from(i32::from_be_bytes(self.take()?))),
            0xd9 => {
                let n = usize::from(self.take::<1>()?[0]);
                self.text(n)
            }
            0xda => {
                let n = usize::from(u16::from_be_bytes(self.take()?));
                self.text(n)
            }
            0xdc => {
                let n = usize::from(u16::from_be_bytes(self.take()?));
                self.list(n)
            }
            0xe0.. => number(f64::from(kind as i8)),
            _ => bail!("unknown value {kind:#x}"),
        }
    }
    fn int(&mut self) -> Result<i64> {
        match self.token()? {
            Token::Number(n) => Ok(n as i64),
            t => bail!("a number was expected, not {t:?}"),
        }
    }
    fn vector<T: bytemuck::AnyBitPattern + bytemuck::NoUninit>(&mut self) -> Result<Vec<T>> {
        let (count, size) = (self.int()? as usize, self.int()? as usize);
        let Token::Bytes(b) = self.token()? else { bail!("bytes were expected") };
        if b.len() != count * size {
            bail!("{count} of {size} bytes are not {}", b.len());
        }
        Ok(bytemuck::pod_collect_to_vec(&b))
    }
}

impl Model {
    /// Reads what [`Model::write`] or the game wrote, as far as it is about still models.
    pub fn read(file: &[u8]) -> Result<Self> {
        let mut head = In(file);
        if u32::from_le_bytes(head.take()?) & 0xffff != 31 {
            bail!("another version of the format");
        }
        let size = u32::from_le_bytes(head.take()?) as usize;
        let (mut about, mut body) = (In(&head.0[..size]), In(&head.0[size..]));
        let Token::Fields(about) = about.token()? else { bail!("no header") };
        if about.get("compression") != Some(&Token::Flag(false)) {
            bail!("compressed");
        }
        for _ in 0..6 {
            body.token()?;
        }
        let _nodes = body.vector::<[i32; 5]>()?;
        let objects = body.vector::<[i32; 6]>()?;
        for _ in 0..4 {
            body.vector::<i32>()?;
        }
        for _ in 0..12 {
            body.vector::<u8>()?;
        }
        let details = body.vector::<[u32; 13]>()?;
        let names = (0..body.int()?).map(|_| body.token()).collect::<Result<Vec<_>>>()?;
        let mut meshes: Vec<Vec<Surface>> = vec![];
        for _ in 0..body.int()? {
            if body.int()? == 4 {
                meshes.push(vec![]);
                continue;
            }
            for _ in 0..6 {
                body.token()?;
            }
            let pos = body.vector::<[f32; 3]>()?;
            let uv = body.vector::<[f32; 2]>()?;
            body.vector::<u8>()?;
            body.vector::<u8>()?;
            let normal = body.vector::<[f32; 3]>()?;
            body.vector::<u8>()?;
            let draws = body.vector::<[u32; 3]>()?;
            let indices = body.vector::<u32>()?;
            body.vector::<[f32; 4]>()?;
            body.int()?;
            body.int()?;
            let surface = |d: &[u32; 3]| -> Result<Surface> {
                let own = indices.get(d[0] as usize..(d[0] + d[1]) as usize).context("indices are missing")?;
                let (first, last) = (own.iter().min().copied().unwrap_or(0), own.iter().max().copied().unwrap_or(0));
                let vertices = (first..=last).map(|i| {
                    let i = i as usize;
                    let uv = uv.get(i).copied().unwrap_or_default();
                    Some(Vertex {
                        pos: (*pos.get(i)?).into(),
                        normal: (*normal.get(i)?).into(),
                        uv: Vec2::new(uv[0], 1.0 - uv[1]),
                    })
                });
                Ok(Surface {
                    material: (d[2] & 0x0fff_ffff) as usize,
                    vertices: vertices.collect::<Option<_>>().context("vertices are missing")?,
                    indices: own.chunks_exact(3).flat_map(|t| [t[2] - first, t[1] - first, t[0] - first]).collect(),
                })
            };
            meshes.push(draws.iter().map(surface).collect::<Result<_>>()?);
        }
        if body.int()? != 0 {
            bail!("it moves");
        }
        let mut materials = vec![];
        for _ in 0..body.int()? {
            let Token::Text(name) = body.token()? else { bail!("a material has no name") };
            materials.push(name);
            for _ in 0..6 {
                body.token()?;
            }
        }
        if !body.0.is_empty() {
            bail!("{} bytes too many", body.0.len());
        }
        let label = |i: u32| match names.get(i as usize) {
            Some(Token::Text(t)) => t.as_str(),
            _ => "",
        };
        let mut levels: Vec<Level> = vec![];
        for d in details.iter().filter(|d| !label(d[0]).starts_with("bb")) {
            let own = objects.iter().filter(|o| (d[2] as i32) < o[1]);
            let own = own.filter_map(|o| meshes.get(o[2] as usize + d[2] as usize));
            let own = own.flatten().cloned();
            let size = (f32::from_bits(d[3]) as i32).max(-1);
            match levels.last_mut().filter(|l| l.size == size) {
                Some(l) => l.surfaces.extend(own),
                None => levels.push(Level { size, surfaces: own.collect() }),
            }
        }
        Ok(Self { levels, materials })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn quad(material: usize, z: f32) -> Surface {
        let at = |x: f32, y: f32| Vertex { pos: Vec3::new(x, y, z), normal: Vec3::Z, uv: Vec2::new(x, y) };
        Surface { material, vertices: vec![at(0., 0.), at(1., 0.), at(1., 1.), at(0., 1.)], indices: vec![0, 1, 2, 0, 2, 3] }
    }

    #[test]
    fn what_is_written_can_be_read() {
        let m = Model {
            materials: vec!["a".into(), "b".into()],
            levels: vec![
                Level { size: 200, surfaces: vec![quad(0, 1.0), quad(1, 2.0)] },
                Level { size: 20, surfaces: vec![quad(1, 2.0)] },
                Level { size: 5, surfaces: vec![] },
                Level { size: -1, surfaces: vec![quad(0, 0.0)] },
            ],
        };
        assert_eq!(Model::read(&m.write()).unwrap(), m);
    }

    #[test]
    fn a_large_surface_is_cut_up() {
        let mut big = Surface::default();
        for i in 0..50_000u32 {
            let q = quad(0, i as f32);
            big.vertices.extend(q.vertices);
            big.indices.extend(q.indices.iter().map(|n| n + 4 * i));
        }
        let m = Model { materials: vec!["a".into()], levels: vec![Level { size: 2, surfaces: vec![big] }] };
        let back = Model::read(&m.write()).unwrap();
        assert_eq!(back.triangles(), 100_000);
        assert!(back.levels[0].surfaces.len() > 3);
        assert!(back.levels[0].surfaces.iter().all(|s| s.vertices.len() <= MOST_VERTICES));
    }

    #[test]
    fn tangents_point_where_u_grows() {
        let q = quad(0, 0.0);
        for t in tangents(&q.vertices, &q.indices) {
            // V runs down in the file: up x east = north, which is against V.
            assert_eq!(t, [1.0, 0.0, 0.0, -1.0]);
        }
    }
}
