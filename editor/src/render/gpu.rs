use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow, bail};
use glam::{Mat4, Vec3};
use parking_lot::{Mutex, RwLock};
use rayon::prelude::*;
use wgpu::util::{BufferInitDescriptor, DeviceExt};

use super::card::Card;
use super::parts::{PartFacts, corners, is_short, ranges};
use super::scene::{Batch, FLAGS, Instance, Level, NONE, Scene};
use super::texture::{Loaded, TextureFile, upload};
use super::{Camera, Flat, Line, Mode, Picture, Stats, View};
use crate::model::{Material, Shape, Vertex, World};

const COLOR: wgpu::TextureFormat = wgpu::TextureFormat::Bgra8UnormSrgb;
const DEPTH: wgpu::TextureFormat = wgpu::TextureFormat::Depth32Float;
const SAMPLES: u32 = 4;
const SHADOW_SIZE: u32 = 2048;
/// Uploads go through memory of the card too, so they are finished in portions: small ones when there is little room, because each
/// of them takes a wait for the card.
const PORTIONS: std::ops::Range<u64> = 16 << 20..128 << 20;
/// For an agent they are smaller, because the person may have to wait for one.
const PORTION_AGENT: u64 = 32 << 20;
/// When the memory does not suffice, textures get up to so many times half their size.
const COARSEST: u32 = 5;
/// Width of pictures that may be a chart of single colours.
const CHART: f32 = 256.0;
/// So many parts are recorded in one piece.
const PIECE: usize = 1000;
/// And then models are drawn as simple as from so many times their distance.
const SIMPLEST: f32 = 1.0 / 8.0;

#[repr(C)]
#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
struct ViewData {
    clip: [f32; 16],
    right: [f32; 4],
    up: [f32; 4],
    forward: [f32; 4],
    eye: [f32; 4],
    sun: [f32; 4],
    shadow: [[f32; 16]; 2],
    size: [f32; 4],
}

/// One level of detail of a shape: from far away only the simplest one is on the card.
struct LoadedLevel {
    /// The points, then the indices of 32 bits, then those of 16.
    buffer: wgpu::Buffer,
    /// Where the indices of 32 and of 16 bits begin, and the end.
    long: u64,
    short: u64,
    end: u64,
    parts: Vec<LoadedPart>,
}

struct LoadedPart {
    material: u32,
    first_vertex: i32,
    first_index: u32,
    count: u32,
    short: bool,
}

struct LoadedTexture {
    view: wgpu::TextureView,
    /// So many of the largest versions were left out.
    skipped: u32,
}

struct LoadedMaterial {
    material: Arc<Material>,
    group: wgpu::BindGroup,
    /// Which of `Gpu::mesh`.
    pipeline: usize,
    textures: Vec<Arc<LoadedTexture>>,
}

/// Something on the card.
struct Kept<T> {
    what: T,
    bytes: u64,
    used: Instant,
    /// The last picture for the window that it was in.
    shown: u32,
}

/// Things of one sort on the card, by their numbers in the scene.
struct Table<T> {
    list: Vec<Option<Kept<T>>>,
    bytes: u64,
}

impl<T> Default for Table<T> {
    fn default() -> Self {
        Self { list: vec![], bytes: 0 }
    }
}

impl<T> Table<T> {
    fn get(&self, number: u32) -> Option<&Kept<T>> {
        self.list.get(number as usize)?.as_ref()
    }

    fn put(&mut self, number: u32, new: Kept<T>) {
        self.remove(number);
        let at = number as usize;
        if self.list.len() <= at {
            self.list.resize_with(at + 1, || None);
        }
        self.bytes += new.bytes;
        self.list[at] = Some(new);
    }

    fn remove(&mut self, number: u32) -> bool {
        let old = self.list.get_mut(number as usize).and_then(Option::take);
        self.bytes -= old.as_ref().map_or(0, |o| o.bytes);
        old.is_some()
    }

    /// Everything goes that was in no picture since then.
    fn remove_older(&mut self, since: Instant) {
        for number in 0..self.list.len() as u32 {
            if self.get(number).is_some_and(|k| k.used < since) {
                self.remove(number);
            }
        }
    }
}

/// What one picture needs, by number and each once.
struct Needs {
    /// Kind, and which of its levels.
    levels: Vec<(usize, usize)>,
    materials: Vec<u32>,
    /// Texels across beyond which nobody sees a difference, and whether it may be a chart of single colours.
    textures: Vec<(u32, f32, bool)>,
    /// Which of these are listed; for textures where, counted from one.
    has_level: Vec<bool>,
    has_material: Vec<bool>,
    texture_at: Vec<u32>,
}

impl Needs {
    fn of(scene: &Scene) -> Self {
        Self {
            levels: vec![],
            materials: vec![],
            textures: vec![],
            has_level: vec![false; scene.level_numbers()],
            has_material: vec![false; scene.surfaces.len()],
            texture_at: vec![0; scene.textures.len()],
        }
    }

    /// Lists what these batches need. The facts of their parts are known.
    fn add(&mut self, scene: &Scene, batches: &[Batch], camera: &Camera, height: f32) {
        // Metres that a pixel covers, one metre from the eye.
        let pixel = 2.0 * (camera.fov.to_radians() / 2.0).tan() / height;
        for b in batches {
            let level = &scene.kinds[b.kind].levels[b.level];
            if !std::mem::replace(&mut self.has_level[level.id as usize], true) {
                self.levels.push((b.kind, b.level));
            }
            let single = (b.count == 1).then(|| b.xf.inverse().transform_point3(camera.eye));
            for ((_, material), facts) in level.parts.iter().zip(level.facts.iter().flatten()) {
                let per_pixel = match camera.flat {
                    Some(h) => h / height,
                    None => {
                        let near = single.map_or(b.near, |local| facts.distance(&b.xf, local, camera.eye));
                        near.max(0.3) * pixel
                    }
                };
                if !std::mem::replace(&mut self.has_material[*material as usize], true) {
                    self.materials.push(*material);
                }
                let surface = &scene.surfaces[*material as usize];
                for (nth, texture) in surface.maps.iter().enumerate() {
                    if *texture == NONE {
                        continue;
                    }
                    let want = facts.metres / surface.repeats(nth) / per_pixel;
                    let at = &mut self.texture_at[*texture as usize];
                    if *at == 0 {
                        self.textures.push((*texture, 0.0, false));
                        *at = self.textures.len() as u32;
                    }
                    let known = &mut self.textures[*at as usize - 1];
                    (known.1, known.2) = (known.1.max(want), known.2 || facts.single);
                }
            }
        }
    }
}

struct Target {
    used: Instant,
    size: (u32, u32),
    color: wgpu::TextureView,
    depth: wgpu::TextureView,
    result: wgpu::Texture,
    readback: wgpu::Buffer,
}

pub struct Gpu {
    device: wgpu::Device,
    queue: wgpu::Queue,
    view_layout: wgpu::BindGroupLayout,
    material_layout: wgpu::BindGroupLayout,
    shadow_layout: wgpu::BindGroupLayout,
    /// +1 for two-sided, +2 for translucent. The last two are the first two for surfaces with holes: the card has to look at the
    /// picture before it knows whether something is there, so it cannot leave out what is hidden.
    mesh: [wgpu::RenderPipeline; 6],
    /// For surfaces with holes, and for all others.
    shadow: [wgpu::RenderPipeline; 2],
    sky: wgpu::RenderPipeline,
    water: wgpu::RenderPipeline,
    /// Behind things, and on top of everything.
    line: [wgpu::RenderPipeline; 2],
    flat: [wgpu::RenderPipeline; 2],
    smooth: wgpu::Sampler,
    compare: wgpu::Sampler,
    shadow_map: wgpu::TextureView,
    shadow_layers: [wgpu::TextureView; 2],
    white: Arc<LoadedTexture>,
    missing: Arc<LoadedTexture>,
    levels: Table<LoadedLevel>,
    textures: Table<Arc<LoadedTexture>>,
    materials: Vec<Option<LoadedMaterial>>,
    /// By the numbers of the textures: None before the first look, and in it None for files that cannot be read.
    files: Vec<Option<Option<Arc<TextureFile>>>>,
    /// Own threads: those that everything shares can be busy for a second with work of an agent.
    workers: rayon::ThreadPool,
    /// How many pictures the window got, and when it got the last one.
    shown: (u32, Instant),
    /// For agents and for the window: their sizes differ, and their pictures take turns.
    targets: [Option<Target>; 2],
    scene: Scene,
    scene_of: Option<(usize, PathBuf)>,
    trouble: Arc<Mutex<Option<String>>>,
    lost: Arc<AtomicBool>,
    /// How many milliseconds each part of the work for the last picture took.
    #[cfg(test)]
    times: Mutex<Vec<(&'static str, f32)>>,
    #[cfg(test)]
    last: Mutex<Option<Instant>>,
    /// Stops before the card draws.
    #[cfg(test)]
    dry: bool,
}

macro_rules! phase {
    ($me:ident, $name:expr) => {
        #[cfg(test)]
        {
            let now = Instant::now();
            if let Some(last) = $me.last.lock().replace(now) {
                $me.times.lock().push(($name, (now - last).as_secs_f32() * 1000.0));
            }
        }
    };
}

fn sun() -> Vec3 {
    Vec3::new(-0.55, -0.60, 0.95).normalize()
}

const VERTEX: wgpu::VertexBufferLayout = wgpu::VertexBufferLayout {
    array_stride: size_of::<Vertex>() as u64,
    step_mode: wgpu::VertexStepMode::Vertex,
    attributes: &wgpu::vertex_attr_array![0 => Float32x3, 1 => Snorm16x2, 2 => Float32x2],
};
const INSTANCE: wgpu::VertexBufferLayout = wgpu::VertexBufferLayout {
    array_stride: size_of::<Instance>() as u64,
    step_mode: wgpu::VertexStepMode::Instance,
    attributes: &wgpu::vertex_attr_array![3 => Float32x4, 4 => Float32x4, 5 => Float32x4, 6 => Float32x4],
};
const LINE: wgpu::VertexBufferLayout = wgpu::VertexBufferLayout {
    array_stride: size_of::<Line>() as u64,
    step_mode: wgpu::VertexStepMode::Instance,
    attributes: &wgpu::vertex_attr_array![0 => Float32x3, 1 => Float32x3, 2 => Float32x4, 3 => Float32],
};
const FLAT: wgpu::VertexBufferLayout = wgpu::VertexBufferLayout {
    array_stride: size_of::<Flat>() as u64,
    step_mode: wgpu::VertexStepMode::Vertex,
    attributes: &wgpu::vertex_attr_array![0 => Float32x3, 1 => Float32x4],
};

/// Part of what one pass draws.
struct Piece<'a> {
    /// Of a shadow map, not of the picture.
    shadow: bool,
    pipeline: &'a wgpu::RenderPipeline,
    batches: &'a [Batch],
    /// Where the instances of these batches begin.
    base: u32,
    /// Numbers of a batch and a part.
    list: &'a [(u32, u32)],
    /// Without them only where something is.
    materials: bool,
}

/// For whom a picture is, and what is left for it.
pub struct Turn<'a> {
    pub for_window: bool,
    /// How many bytes of the card this program may have, and how many it has.
    pub memory: &'a dyn Fn() -> (u64, u64),
    /// Whether to stop loading for now, because somebody else goes first.
    pub hurry: &'a dyn Fn() -> bool,
}

struct Recipe<'a> {
    vertex: &'a str,
    fragment: &'a str,
    buffers: &'a [Option<wgpu::VertexBufferLayout<'a>>],
    cull: bool,
    blend: bool,
    depth: wgpu::CompareFunction,
    write: bool,
    shadow: bool,
    /// Has holes where its picture is transparent.
    holes: bool,
}

impl Gpu {
    pub fn new(card: &Card) -> Result<Self> {
        let adapter = &card.adapter;
        let (device, queue) =
            pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
                label: None,
                required_features: wgpu::Features::TEXTURE_COMPRESSION_BC,
                required_limits: adapter.limits(),
                // Small blocks: the driver gets a block back only when nothing in it is used any more.
                memory_hints: wgpu::MemoryHints::Manual {
                    suballocated_device_memory_block_size: 2 << 20..4 << 20,
                },
                ..Default::default()
            }))?;
        // Without a handler an error ends the thread, and with it all pictures.
        let trouble: Arc<Mutex<Option<String>>> = Default::default();
        let first = trouble.clone();
        device.on_uncaptured_error(Arc::new(move |e: wgpu::Error| {
            let text = match &e {
                wgpu::Error::OutOfMemory { .. } => "the video memory is full".to_owned(),
                e => e.to_string(),
            };
            first.lock().get_or_insert(text);
        }));
        let lost = Arc::new(AtomicBool::new(false));
        let gone = lost.clone();
        device.set_device_lost_callback(move |reason, text| {
            if reason != wgpu::DeviceLostReason::Destroyed {
                eprintln!("the graphics card stopped: {text}");
                gone.store(true, Ordering::Release);
            }
        });
        let module = device.create_shader_module(wgpu::include_wgsl!("shader.wgsl"));

        let stages = wgpu::ShaderStages::VERTEX_FRAGMENT;
        let uniform = |binding| wgpu::BindGroupLayoutEntry {
            binding,
            visibility: stages,
            ty: wgpu::BindingType::Buffer {
                ty: wgpu::BufferBindingType::Uniform,
                has_dynamic_offset: false,
                min_binding_size: None,
            },
            count: None,
        };
        let sampler = |binding, kind| wgpu::BindGroupLayoutEntry {
            binding,
            visibility: stages,
            ty: wgpu::BindingType::Sampler(kind),
            count: None,
        };
        let texture = |binding, sample_type, view_dimension| wgpu::BindGroupLayoutEntry {
            binding,
            visibility: stages,
            ty: wgpu::BindingType::Texture {
                sample_type,
                view_dimension,
                multisampled: false,
            },
            count: None,
        };
        let layout = |entries: &[wgpu::BindGroupLayoutEntry]| {
            device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
                label: None,
                entries,
            })
        };
        let filtering = wgpu::SamplerBindingType::Filtering;
        let view_layout = layout(&[
            uniform(0),
            sampler(1, filtering),
            sampler(2, wgpu::SamplerBindingType::Comparison),
            texture(
                3,
                wgpu::TextureSampleType::Depth,
                wgpu::TextureViewDimension::D2Array,
            ),
        ]);
        let shadow_layout = layout(&[uniform(0), sampler(1, filtering)]);
        let picture = wgpu::TextureSampleType::Float { filterable: true };
        let d2 = wgpu::TextureViewDimension::D2;
        let maps: Vec<_> = (1..=9).map(|i| texture(i, picture, d2)).collect();
        let material_layout = layout(&[vec![uniform(0)], maps].concat());

        let pipeline = |r: Recipe| {
            let first = if r.shadow {
                &shadow_layout
            } else {
                &view_layout
            };
            let groups = [Some(first), Some(&material_layout)];
            let solid = r.shadow && !r.holes;
            let textured = !solid && (r.shadow || r.vertex == "mesh_vertex");
            let holes = [("HOLES", if r.holes { 1.0 } else { 0.0 })];
            let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                label: Some(r.vertex),
                bind_group_layouts: if textured { &groups } else { &groups[..1] },
                immediate_size: 0,
            });
            let target = [Some(wgpu::ColorTargetState {
                format: COLOR,
                blend: r.blend.then_some(wgpu::BlendState::ALPHA_BLENDING),
                write_mask: wgpu::ColorWrites::ALL,
            })];
            device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some(r.fragment),
                layout: Some(&layout),
                vertex: wgpu::VertexState {
                    module: &module,
                    entry_point: Some(r.vertex),
                    compilation_options: Default::default(),
                    buffers: r.buffers,
                },
                primitive: wgpu::PrimitiveState {
                    cull_mode: r.cull.then_some(wgpu::Face::Back),
                    ..Default::default()
                },
                depth_stencil: Some(wgpu::DepthStencilState {
                    format: DEPTH,
                    depth_write_enabled: Some(r.write),
                    depth_compare: Some(r.depth),
                    stencil: Default::default(),
                    bias: match r.shadow {
                        true => wgpu::DepthBiasState {
                            constant: 2,
                            slope_scale: 2.0,
                            clamp: 0.0,
                        },
                        false => Default::default(),
                    },
                }),
                multisample: wgpu::MultisampleState {
                    count: if r.shadow { 1 } else { SAMPLES },
                    ..Default::default()
                },
                fragment: (!solid).then_some(wgpu::FragmentState {
                    module: &module,
                    entry_point: Some(r.fragment),
                    compilation_options: wgpu::PipelineCompilationOptions {
                        constants: if textured { &holes } else { &[] },
                        ..Default::default()
                    },
                    targets: if r.shadow { &[] } else { &target },
                }),
                multiview_mask: None,
                cache: None,
            })
        };
        let meshes = [Some(VERTEX), Some(INSTANCE)];
        let nearer = wgpu::CompareFunction::GreaterEqual;
        let always = wgpu::CompareFunction::Always;
        let mesh = [0, 1, 2, 3, 4, 5].map(|k| {
            pipeline(Recipe {
                vertex: "mesh_vertex",
                fragment: "mesh_fragment",
                buffers: &meshes,
                cull: k & 1 == 0,
                blend: k & 2 != 0,
                depth: nearer,
                write: k & 2 == 0,
                shadow: false,
                holes: k > 1,
            })
        });
        let shadow = [true, false].map(|holes| {
            pipeline(Recipe {
                vertex: "shadow_vertex",
                fragment: "shadow_fragment",
                buffers: &meshes,
                cull: false,
                blend: false,
                depth: wgpu::CompareFunction::LessEqual,
                write: true,
                shadow: true,
                holes,
            })
        });
        let overlay = |vertex, fragment, buffer, depth, blend| {
            pipeline(Recipe {
                vertex,
                fragment,
                buffers: &[Some(buffer)],
                cull: false,
                blend,
                depth,
                write: false,
                shadow: false,
                holes: false,
            })
        };
        let sky = pipeline(Recipe {
            vertex: "sky_vertex",
            fragment: "sky_fragment",
            buffers: &[],
            cull: false,
            blend: false,
            depth: always,
            write: false,
            shadow: false,
            holes: false,
        });
        let water = overlay("water_vertex", "water_fragment", FLAT, nearer, true);
        let line = [nearer, always].map(|d| overlay("line_vertex", "line_fragment", LINE, d, true));
        let flat = [nearer, always].map(|d| overlay("flat_vertex", "line_fragment", FLAT, d, true));

        let smooth = device.create_sampler(&wgpu::SamplerDescriptor {
            address_mode_u: wgpu::AddressMode::Repeat,
            address_mode_v: wgpu::AddressMode::Repeat,
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            mipmap_filter: wgpu::MipmapFilterMode::Linear,
            anisotropy_clamp: 8,
            ..Default::default()
        });
        let compare = device.create_sampler(&wgpu::SamplerDescriptor {
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            compare: Some(wgpu::CompareFunction::LessEqual),
            ..Default::default()
        });
        let shadows = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("shadows"),
            size: wgpu::Extent3d {
                width: SHADOW_SIZE,
                height: SHADOW_SIZE,
                depth_or_array_layers: 2,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: DEPTH,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING,
            view_formats: &[],
            texture_binding_view_dimension: None,
        });
        let shadow_layers = [0, 1].map(|i| {
            shadows.create_view(&wgpu::TextureViewDescriptor {
                dimension: Some(wgpu::TextureViewDimension::D2),
                base_array_layer: i,
                array_layer_count: Some(1),
                ..Default::default()
            })
        });
        let shadow_map = shadows.create_view(&wgpu::TextureViewDescriptor {
            dimension: Some(wgpu::TextureViewDimension::D2Array),
            ..Default::default()
        });
        let single = |c: [u8; 4]| {
            let format = wgpu::TextureFormat::Rgba8UnormSrgb;
            Arc::new(LoadedTexture { view: upload(&device, &queue, [1, 1], format, &[&c]).view, skipped: 0 })
        };
        let (white, missing) = (single([255; 4]), single([255, 0, 255, 255]));
        let threads = std::thread::available_parallelism().map_or(4, |n| n.get().div_ceil(2));
        let workers = rayon::ThreadPoolBuilder::new()
            .num_threads(threads.clamp(3, 8))
            .thread_name(|i| format!("renderer {i}"))
            .build()?;
        Ok(Self {
            view_layout,
            material_layout,
            shadow_layout,
            mesh,
            shadow,
            sky,
            water,
            line,
            flat,
            smooth,
            compare,
            shadow_map,
            shadow_layers,
            white,
            missing,
            levels: Table::default(),
            textures: Table::default(),
            materials: vec![],
            files: vec![],
            workers,
            shown: (0, Instant::now()),
            targets: [None, None],
            scene: Scene::default(),
            scene_of: None,
            trouble,
            lost,
            device,
            queue,
            #[cfg(test)]
            times: Default::default(),
            #[cfg(test)]
            last: Default::default(),
            #[cfg(test)]
            dry: false,
        })
    }

    /// Frees everything that belongs to the project shown last.
    pub fn forget(&mut self) {
        self.files.clear();
        self.scene = Scene::default();
        self.scene_of = None;
        self.unload();
    }

    /// Gives back the memory of the card; the next picture loads what it needs.
    pub fn unload(&mut self) {
        self.levels = Table::default();
        self.materials.clear();
        self.textures = Table::default();
        self.targets = [None, None];
        self.wait().ok();
    }

    pub fn is_lost(&self) -> bool {
        self.lost.load(Ordering::Acquire)
    }

    /// Down to so many bytes, longest out of sight first. What the last picture shows stays.
    pub fn shrink(&mut self, room: u64) {
        let levels = self.levels.list.iter().flatten().map(|l| (l.used, l.bytes));
        let textures = self.textures.list.iter().flatten().map(|t| (t.used, t.bytes));
        let all: Vec<_> = levels.chain(textures).collect();
        let Some(last) = all.iter().map(|a| a.0).max() else {
            return;
        };
        let needed = all.iter().filter(|a| a.0 == last).map(|a| a.1).sum();
        self.make_room(last, room, needed, needed);
    }

    /// Everything goes that was in no picture since then.
    pub fn unload_older(&mut self, since: Instant) {
        if self.targets[0].as_ref().is_some_and(|t| t.used.elapsed() > Duration::from_secs(5)) {
            self.targets[0] = None;
        }
        self.levels.remove_older(since);
        self.textures.remove_older(since);
        self.drop_materials();
        self.device.poll(wgpu::PollType::Poll).ok();
    }

    /// A material keeps its textures on the card, so it goes together with the first of them.
    fn drop_materials(&mut self) {
        for (m, surface) in self.materials.iter_mut().zip(&self.scene.surfaces) {
            let kept = |m: &LoadedMaterial| {
                let now = surface.maps.iter().map(|t| self.textures.get(*t).map_or(&self.white, |t| &t.what));
                m.textures.iter().zip(now).all(|(a, b)| Arc::ptr_eq(a, b))
            };
            if !m.as_ref().is_some_and(kept) {
                *m = None;
            }
        }
    }

    pub fn loaded_bytes(&self) -> u64 {
        self.levels.bytes + self.textures.bytes
    }

    fn open_files(&mut self, dir: &Path, needs: &Needs) {
        self.files.resize(self.scene.textures.len(), None);
        let new = needs.textures.iter().map(|t| t.0 as usize);
        let new: Vec<_> = new.filter(|t| self.files[*t].is_none()).collect();
        if new.is_empty() {
            return;
        }
        let names = &self.scene.textures;
        let open = |t: usize| {
            let local = &*names[t].0;
            let file = TextureFile::open(&dir.join("level").join(local))
                .map_err(|e| eprintln!("texture {local}: {e:#}"))
                .ok()
                .map(Arc::new);
            (t, file)
        };
        let new: Vec<_> = self.workers.install(|| new.into_par_iter().map(open).collect());
        for (t, file) in new {
            self.files[t] = Some(file);
        }
    }

    /// Reads the meshes of what is in sight for the first time from the disk, which goes much faster with many at once. False when it
    /// stopped because of `Turn::hurry`.
    fn look_at_parts(&mut self, batches: &[&[Batch]], turn: &Turn) -> bool {
        const AT_ONCE: usize = 500;
        let all = batches.iter().flat_map(|b| b.iter()).map(|b| (b.kind, b.level));
        let mut new: Vec<_> = all.filter(|(k, l)| self.scene.kinds[*k].levels[*l].facts.is_none()).collect();
        new.sort_unstable();
        new.dedup();
        for new in new.chunks(AT_ONCE) {
            let kinds = &self.scene.kinds;
            let look = |(kind, level): &(usize, usize)| {
                let shape = &kinds[*kind].shape;
                let parts = kinds[*kind].levels[*level].parts.par_iter();
                let facts = parts.map(|(i, _)| PartFacts::of(shape, &shape.parts[*i as usize]));
                (*kind, *level, facts.collect())
            };
            let new: Vec<_> = self.workers.install(|| new.par_iter().map(look).collect());
            for (kind, level, facts) in new {
                self.scene.kinds[kind].levels[level].facts = Some(facts);
            }
            if (turn.hurry)() {
                return false;
            }
        }
        true
    }

    /// Makes room for this picture and loads what is not there yet. `room`: bytes for meshes and textures.
    /// Gives how many times the textures are half as large as they should be, or None when it stopped because of `Turn::hurry`: what was
    /// loaded until then is there the next time.
    fn load(&mut self, dir: &Path, needs: &Needs, room: u64, turn: &Turn) -> Result<Option<u32>> {
        let now = Instant::now();
        let shown = turn.for_window.then_some(self.shown.0);
        let level_of = |scene: &Scene, (kind, level): (usize, usize)| -> (u32, u64) {
            let l = &scene.kinds[kind].levels[level];
            (l.id, l.bytes)
        };
        let meshes: u64 = needs.levels.iter().map(|l| level_of(&self.scene, *l).1).sum();
        self.open_files(dir, needs);
        let files: Vec<_> = needs.textures.iter().map(|t| self.files[t.0 as usize].clone().flatten()).collect();
        // First with the larger versions that happen to be loaded, then as small as nobody sees, then smaller still.
        let sizes = |coarser: Option<u32>| -> (u64, Vec<u32>) {
            let mut total = meshes;
            let mut skips = vec![];
            for ((number, want, chart), file) in needs.textures.iter().zip(&files) {
                let mut skip = 0;
                if let Some(file) = file {
                    let halved = coarser.unwrap_or(0);
                    // Smaller versions of a colour chart run its colours together.
                    let least = if *chart { CHART } else { 0.0 };
                    skip = file.skip((want / (1 << halved) as f32).max(least));
                    if let (None, Some(t)) = (coarser, self.textures.get(*number)) {
                        skip = skip.min(t.what.skipped);
                    }
                    total += file.bytes(skip);
                }
                skips.push(skip);
            }
            (total, skips)
        };
        let mut tries = std::iter::once(None).chain((0..=COARSEST).map(Some));
        let fitting = tries.find_map(|c| Some((c, sizes(c))).filter(|(_, s)| s.0 <= room));
        let Some((coarser, (total, skips))) = fitting else {
            bail!(
                "this picture needs {} MB of video memory and there are {} for it; look at a smaller area, or close another program",
                sizes(Some(COARSEST)).0 >> 20,
                room >> 20
            );
        };

        let new = shown.unwrap_or(0);
        // Of what this picture needs, what is there already.
        let mut mine = 0;
        let mut meshes = vec![];
        for level in &needs.levels {
            let (number, bytes) = level_of(&self.scene, *level);
            match self.levels.list.get_mut(number as usize).and_then(Option::as_mut) {
                Some(l) => {
                    (l.used, l.shown) = (now, shown.unwrap_or(l.shown));
                    mine += l.bytes;
                }
                None => meshes.push((*level, bytes)),
            }
        }
        let mut textures = vec![];
        let mut replaced = false;
        for (((number, ..), file), skip) in needs.textures.iter().zip(files).zip(skips) {
            match self.textures.list.get_mut(*number as usize).and_then(Option::as_mut) {
                Some(t) if file.is_none() || t.what.skipped == skip => {
                    (t.used, t.shown) = (now, shown.unwrap_or(t.shown));
                    mine += t.bytes;
                    continue;
                }
                Some(_) => replaced |= self.textures.remove(*number),
                None => {}
            }
            match file {
                Some(file) => textures.push((*number, file, skip)),
                None => self.textures.put(*number, Kept { what: self.missing.clone(), bytes: 0, used: now, shown: new }),
            }
        }
        if replaced {
            self.drop_materials();
        }
        self.make_room(now, room, total, mine);
        if meshes.is_empty() && textures.is_empty() {
            return Ok(Some(coarser.unwrap_or(0)));
        }

        let kept = self.loaded_bytes();
        let mut before = None;
        let spare = room.saturating_sub(kept.max(total));
        let most = if turn.for_window { PORTIONS.end } else { PORTION_AGENT };
        let portion = (spare / 4).clamp(PORTIONS.start, most);
        for list in portions(meshes, portion, |m| m.1) {
            let load = |((kind, level), bytes): ((usize, usize), u64)| {
                let kind = &self.scene.kinds[kind];
                let level = &kind.levels[level];
                let what = LoadedLevel::new(&self.device, &self.queue, &kind.shape, level);
                (level.id, Kept { what, bytes, used: now, shown: new })
            };
            let loaded: Vec<_> = self.workers.install(|| list.into_par_iter().map(load).collect());
            loaded.into_iter().for_each(|(number, l)| self.levels.put(number, l));
            self.hand_over(&mut before)?;
            if (turn.hurry)() {
                return Ok(None);
            }
        }
        for list in portions(textures, portion, |(_, f, skip)| f.bytes(*skip)) {
            let load = |(number, file, skip): (u32, Arc<TextureFile>, u32)| {
                let color = self.scene.textures[number as usize].1;
                (number, skip, file.load(&self.device, &self.queue, color, skip))
            };
            let loaded: Vec<_> = self.workers.install(|| list.into_par_iter().map(load).collect());
            for (number, skipped, done) in loaded {
                let (what, bytes) = match done {
                    Ok(Loaded { view, bytes }) => (Arc::new(LoadedTexture { view, skipped }), bytes),
                    Err(e) => {
                        eprintln!("texture {}: {e:#}", self.scene.textures[number as usize].0);
                        self.files[number as usize] = Some(None);
                        (self.missing.clone(), 0)
                    }
                };
                self.textures.put(number, Kept { what, bytes, used: now, shown: new });
            }
            self.hand_over(&mut before)?;
            if (turn.hurry)() {
                return Ok(None);
            }
        }
        Ok(Some(coarser.unwrap_or(0)))
    }

    /// What was longest out of sight goes first, and what the window shows last: agents look all over the map meanwhile. What this picture
    /// uses, marked with `now`, stays; `mine` bytes of the `needed` ones are there already.
    fn make_room(&mut self, now: Instant, room: u64, needed: u64, mine: u64) {
        let mut total = needed + self.loaded_bytes().saturating_sub(mine);
        if total <= room {
            return;
        }
        let window = (self.shown.1.elapsed() < Duration::from_secs(60)).then_some(self.shown.0);
        let mut old: Vec<(bool, Instant, u64, bool, u32)> = vec![];
        for (number, l) in self.levels.list.iter().enumerate() {
            old.extend(l.as_ref().map(|l| (Some(l.shown) == window, l.used, l.bytes, true, number as u32)));
        }
        for (number, t) in self.textures.list.iter().enumerate() {
            old.extend(t.as_ref().map(|t| (Some(t.shown) == window, t.used, t.bytes, false, number as u32)));
        }
        old.retain(|o| o.1 != now);
        old.sort_unstable_by_key(|o| (o.0, o.1));
        for (_, _, bytes, level, number) in old {
            if total <= room {
                break;
            }
            total -= bytes;
            match level {
                true => self.levels.remove(number),
                false => self.textures.remove(number),
            };
        }
        self.drop_materials();
        self.device.poll(wgpu::PollType::Poll).ok();
    }

    /// Gives the card what was uploaded and waits for the portion before it, whose copies are free then. Meanwhile the next one
    /// can be read.
    fn hand_over(&self, before: &mut Option<wgpu::SubmissionIndex>) -> Result<()> {
        let own = self.queue.submit([]);
        match std::mem::replace(before, own) {
            Some(portion) => self.wait_for(Some(portion)),
            None => Ok(()),
        }
    }

    fn wait(&self) -> Result<()> {
        self.wait_for(None)
    }

    /// None: until everything is done.
    fn wait_for(&self, submission_index: Option<wgpu::SubmissionIndex>) -> Result<()> {
        let wait = wgpu::PollType::Wait {
            submission_index,
            // Tests draw the whole city on a processor that others use too.
            timeout: Some(Duration::from_secs(if cfg!(test) { 200 } else { 20 })),
        };
        if let Err(e) = self.device.poll(wait) {
            self.lost.store(true, Ordering::Release);
            bail!("the graphics card does not answer: {e}");
        }
        Ok(())
    }

    fn load_material(&mut self, number: u32) {
        let surface = &self.scene.surfaces[number as usize];
        let material = &surface.material;
        let loaded = surface.maps.map(|t| self.textures.get(t).map(|t| &t.what));
        let textures = loaded.map(|t| t.unwrap_or(&self.white));
        let same = |m: &LoadedMaterial| {
            let mut both = m.textures.iter().zip(textures);
            Arc::ptr_eq(&m.material, material) && both.all(|(a, b)| Arc::ptr_eq(a, b))
        };
        if self.materials.len() < self.scene.surfaces.len() {
            self.materials.resize_with(self.scene.surfaces.len(), || None);
        }
        if self.materials[number as usize].as_ref().is_some_and(same) {
            return;
        }
        let mut flags: i32 = loaded.iter().zip(FLAGS).filter(|(t, _)| t.is_some()).map(|(_, f)| f).sum();
        if material.emissive {
            flags |= 16;
        }
        if material.mirrors_sky {
            flags |= 1024;
        }
        let mut data = [0f32; 16];
        data[..4].copy_from_slice(&material.color);
        data[4] = material.roughness;
        data[5] = material.metallic;
        data[6] = material.alpha_ref.unwrap_or(-1.0);
        data[7] = flags as f32;
        data[8..11].copy_from_slice(&material.detail_strength);
        data[12..14].copy_from_slice(&material.detail_scale);
        data[14..].copy_from_slice(&material.coat);
        let buffer = self.device.create_buffer_init(&BufferInitDescriptor {
            label: None,
            contents: bytemuck::cast_slice(&data),
            usage: wgpu::BufferUsages::UNIFORM,
        });
        let mut entries = vec![wgpu::BindGroupEntry {
            binding: 0,
            resource: buffer.as_entire_binding(),
        }];
        for (i, t) in textures.iter().enumerate() {
            entries.push(wgpu::BindGroupEntry {
                binding: i as u32 + 1,
                resource: wgpu::BindingResource::TextureView(&t.view),
            });
        }
        let group = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: None,
            layout: &self.material_layout,
            entries: &entries,
        });
        let pipeline = match (material.translucent, material.alpha_ref) {
            (false, Some(_)) => 4 + material.two_sided as usize,
            (translucent, _) => material.two_sided as usize + 2 * translucent as usize,
        };
        let textures = textures.map(Arc::clone).to_vec();
        let new = LoadedMaterial { material: material.clone(), group, pipeline, textures };
        self.materials[number as usize] = Some(new);
    }

    fn target(&mut self, width: u32, height: u32, for_window: bool) {
        let now = Instant::now();
        if let Some(t) = self.targets[for_window as usize].as_mut().filter(|t| t.size == (width, height)) {
            t.used = now;
            return;
        }
        let size = wgpu::Extent3d {
            width,
            height,
            depth_or_array_layers: 1,
        };
        let texture = |format, sample_count, usage| {
            self.device.create_texture(&wgpu::TextureDescriptor {
                label: None,
                size,
                mip_level_count: 1,
                sample_count,
                dimension: wgpu::TextureDimension::D2,
                format,
                usage,
                view_formats: &[],
                texture_binding_view_dimension: None,
            })
        };
        let draw = wgpu::TextureUsages::RENDER_ATTACHMENT;
        self.targets[for_window as usize] = Some(Target {
            used: now,
            size: (width, height),
            color: texture(COLOR, SAMPLES, draw).create_view(&Default::default()),
            depth: texture(DEPTH, SAMPLES, draw).create_view(&Default::default()),
            result: texture(COLOR, 1, draw | wgpu::TextureUsages::COPY_SRC),
            readback: self.device.create_buffer(&wgpu::BufferDescriptor {
                label: None,
                size: ((width * 4).next_multiple_of(256) * height) as u64,
                usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
                mapped_at_creation: false,
            }),
        });
    }

    fn view_group(&self, data: &ViewData, shadow: bool) -> wgpu::BindGroup {
        let buffer = self.device.create_buffer_init(&BufferInitDescriptor {
            label: None,
            contents: bytemuck::bytes_of(data),
            usage: wgpu::BufferUsages::UNIFORM,
        });
        let entries = [
            wgpu::BindGroupEntry {
                binding: 0,
                resource: buffer.as_entire_binding(),
            },
            wgpu::BindGroupEntry {
                binding: 1,
                resource: wgpu::BindingResource::Sampler(&self.smooth),
            },
            wgpu::BindGroupEntry {
                binding: 2,
                resource: wgpu::BindingResource::Sampler(&self.compare),
            },
            wgpu::BindGroupEntry {
                binding: 3,
                resource: wgpu::BindingResource::TextureView(&self.shadow_map),
            },
        ];
        self.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: None,
            layout: if shadow {
                &self.shadow_layout
            } else {
                &self.view_layout
            },
            entries: if shadow { &entries[..2] } else { &entries },
        })
    }

    /// Records a piece of a pass. The checks for that take most of the time of a picture, and pieces can be recorded all at once.
    fn record(&self, piece: &Piece, view: &wgpu::BindGroup, instances: &wgpu::Buffer) -> (wgpu::RenderBundle, Stats) {
        let color = [Some(COLOR)];
        let mut to = self.device.create_render_bundle_encoder(&wgpu::RenderBundleEncoderDescriptor {
            label: None,
            color_formats: if piece.shadow { &[] } else { &color },
            depth_stencil: Some(wgpu::RenderBundleDepthStencil {
                format: DEPTH,
                depth_read_only: false,
                stencil_read_only: true,
            }),
            sample_count: if piece.shadow { 1 } else { SAMPLES },
            multiview: None,
        });
        to.set_pipeline(piece.pipeline);
        to.set_bind_group(0, view, &[]);
        to.set_vertex_buffer(1, instances.slice(..));
        let mut stats = Stats::default();
        self.parts(&mut to, piece, &mut stats);
        (to.finish(&Default::default()), stats)
    }

    fn parts<'a>(&'a self, to: &mut wgpu::RenderBundleEncoder<'a>, piece: &Piece, stats: &mut Stats) {
        /// Of `count` indices: the same meshes, one after another.
        struct Run<'a> {
            batch: u32,
            loaded: &'a LoadedLevel,
            part: &'a LoadedPart,
            count: u32,
        }
        let (mut level, mut index, mut material) = (None, None, None);
        let mut draw = |r: Run<'a>| {
            let me: *const LoadedLevel = r.loaded;
            if level.replace(me) != Some(me) {
                to.set_vertex_buffer(0, r.loaded.buffer.slice(..r.loaded.long));
                index = None;
            }
            if index.replace(r.part.short) != Some(r.part.short) {
                let (range, format) = match r.part.short {
                    true => (r.loaded.short..r.loaded.end, wgpu::IndexFormat::Uint16),
                    false => (r.loaded.long..r.loaded.short, wgpu::IndexFormat::Uint32),
                };
                to.set_index_buffer(r.loaded.buffer.slice(range), format);
            }
            if piece.materials && material.replace(r.part.material) != Some(r.part.material) {
                let Some(m) = &self.materials[r.part.material as usize] else { return };
                to.set_bind_group(1, &m.group, &[]);
            }
            let b = &piece.batches[r.batch as usize];
            let first = piece.base + b.first;
            to.draw_indexed(
                r.part.first_index..r.part.first_index + r.count,
                r.part.first_vertex,
                first..first + b.count,
            );
            stats.draws += 1;
            stats.triangles += (r.count / 3) as u64 * b.count as u64;
        };
        let mut run: Option<Run> = None;
        for (batch, part) in piece.list {
            let b = &piece.batches[*batch as usize];
            let number = self.scene.kinds[b.kind].levels[b.level].id;
            let Some(loaded) = self.levels.get(number).map(|l| &l.what) else { continue };
            let part = &loaded.parts[*part as usize];
            if let Some(r) = run.as_mut().filter(|r| {
                r.batch == *batch
                    && (!piece.materials || r.part.material == part.material)
                    && (r.part.short, r.part.first_vertex) == (part.short, part.first_vertex)
                    && r.part.first_index + r.count == part.first_index
            }) {
                r.count += part.count;
                continue;
            }
            let new = Run { batch: *batch, loaded, part, count: part.count };
            if let Some(whole) = run.replace(new) {
                draw(whole);
            }
        }
        if let Some(whole) = run {
            draw(whole);
        }
    }

    /// The parts of these batches for each of `Gpu::mesh`.
    fn sorted(&self, batches: &[Batch]) -> [Vec<(u32, u32)>; 6] {
        let mut lists: [Vec<(u32, u32)>; 6] = Default::default();
        for (i, b) in batches.iter().enumerate() {
            let number = self.scene.kinds[b.kind].levels[b.level].id;
            let Some(loaded) = self.levels.get(number) else { continue };
            for (k, part) in loaded.what.parts.iter().enumerate().filter(|(_, p)| p.count > 0) {
                if let Some(m) = &self.materials[part.material as usize] {
                    lists[m.pipeline].push((i as u32, k as u32));
                }
            }
        }
        lists
    }

    /// The parts of these batches that keep the sun out: those with holes, and the others.
    fn sorted_for_sun(&self, batches: &[Batch]) -> [Vec<(u32, u32)>; 2] {
        let (mut holes, mut solid) = (vec![], vec![]);
        for (batch, part) in self.sorted(batches).into_iter().flatten() {
            let b = &batches[batch as usize];
            let material = self.scene.kinds[b.kind].levels[b.level].parts[part as usize].1;
            match self.scene.surfaces[material as usize].material.alpha_ref {
                Some(_) => holes.push((batch, part)),
                None => solid.push((batch, part)),
            }
        }
        // Neighbours in a mesh again, so that they are drawn as one.
        solid.sort_unstable();
        [holes, solid]
    }

    /// The world as it is now. The window does not wait for those who work on it: it gets the world of before, and asks again.
    fn follow(&mut self, world: &Arc<RwLock<World>>, dir: &Path, for_window: bool) {
        const PATIENCE: Duration = Duration::from_millis(4);
        let me = (Arc::as_ptr(world) as usize, dir.to_owned());
        let known = self.scene_of.as_ref() == Some(&me);
        if !known {
            self.forget();
        }
        let world = match for_window && known {
            true => world.try_read_for(PATIENCE),
            false => Some(world.read()),
        };
        let Some(world) = world else { return };
        self.scene.follow(&world);
        self.scene_of = Some(me);
        drop(world);
        for number in self.scene.take_gone() {
            self.levels.remove(number);
        }
    }

    /// None when it stopped because of `Turn::hurry`; what was loaded until then is there the next time.
    pub fn draw(&mut self, world: &Arc<RwLock<World>>, dir: &Path, view: &View, turn: &Turn) -> Result<Option<Picture>> {
        if view.width == 0 || view.height == 0 || view.width > 4096 || view.height > 4096 {
            bail!("a picture must be between 1 and 4096 pixels wide and high");
        }
        #[cfg(test)]
        {
            *self.last.lock() = Some(Instant::now());
        }
        self.trouble.lock().take();
        self.follow(world, dir, turn.for_window);
        if turn.for_window {
            self.shown = (self.shown.0.wrapping_add(1).max(1), Instant::now());
        }

        phase!(self, "follow");
        let camera = &view.camera;
        let aspect = view.width as f32 / view.height as f32;
        let clip = camera.clip(aspect);
        let shadows = view.mode != Mode::Collision;
        let cascades = [0, 1].map(|i| cascade(camera, aspect, i));
        self.target(view.width, view.height, turn.for_window);
        // The driver also counts the pictures themselves, the program's own tables and holes between the pieces.
        let (allowed, ours) = (turn.memory)();
        let mut other = ours.saturating_sub(self.loaded_bytes());
        if other > allowed / 2 && self.levels.bytes > 0 {
            self.unload();
            self.target(view.width, view.height, turn.for_window);
            other = (turn.memory)().1;
        }
        let room = allowed.saturating_sub(other);
        let height = view.height as f32;
        phase!(self, "target+memory");
        let mut detail = 1.0;
        let (instances, main, layers, materials, coarser) = loop {
            let scene = &self.scene;
            let layer = |i: usize| shadows.then(|| scene.visible(&cascades[i], view, 6.0, detail));
            let ((mut instances, main), (first, second)) = self.workers.join(
                || scene.visible(&clip, view, 0.0, detail),
                || rayon::join(|| layer(0), || layer(1)),
            );
            let mut layers = vec![];
            for (more, batches) in first.into_iter().chain(second) {
                layers.push((instances.len() as u32, batches));
                instances.extend(more);
            }
            phase!(self, "visible");
            let all: Vec<&[Batch]> = std::iter::once(&main).chain(layers.iter().map(|l| &l.1)).map(|b| &b[..]).collect();
            if !self.look_at_parts(&all, turn) {
                return Ok(None);
            }
            let mut needs = Needs::of(&self.scene);
            all.iter().for_each(|b| needs.add(&self.scene, b, camera, height));
            phase!(self, "needs");
            match self.load(dir, &needs, room, turn) {
                Ok(Some(coarser)) => break (instances, main, layers, needs.materials, coarser),
                Ok(None) => return Ok(None),
                // A picture with simpler models is better than none.
                Err(_) if detail > SIMPLEST => detail /= 2.0,
                Err(e) => return Err(e),
            }
        };
        phase!(self, "load");
        for number in materials {
            self.load_material(number);
        }

        phase!(self, "materials");
        let (right, up, forward) = camera.axes();
        let tan = (camera.fov.to_radians() / 2.0).tan();
        let (sx, sy) = if camera.flat.is_some() {
            (0.0, 0.0)
        } else {
            (tan * aspect, tan)
        };
        let mode = if view.mode == Mode::Clay { 1.0 } else { 0.0 };
        let data = ViewData {
            clip: clip.to_cols_array(),
            right: (right * sx).extend(0.0).into(),
            up: (up * sy).extend(0.0).into(),
            forward: forward.extend(0.0).into(),
            eye: camera
                .eye
                .extend(if camera.flat.is_some() { 0.0 } else { 1.0 })
                .into(),
            sun: sun().extend(0.0).into(),
            shadow: cascades.map(|c| c.to_cols_array()),
            size: [
                view.width as f32,
                view.height as f32,
                mode,
                shadows as u32 as f32,
            ],
        };
        let group = self.view_group(&data, false);
        let shadow_groups = cascades.map(|c| {
            self.view_group(
                &ViewData {
                    clip: c.to_cols_array(),
                    ..data
                },
                true,
            )
        });
        let vertex_buffer = |contents: &[u8]| {
            (!contents.is_empty()).then(|| {
                self.device.create_buffer_init(&BufferInitDescriptor {
                    label: None,
                    contents,
                    usage: wgpu::BufferUsages::VERTEX,
                })
            })
        };
        let instance_buffer = vertex_buffer(bytemuck::cast_slice(&instances));
        let lines = vertex_buffer(bytemuck::cast_slice(&view.lines));
        let flats = vertex_buffer(bytemuck::cast_slice(&view.flats));
        let mut surface: Vec<Flat> = vec![];
        for w in self.scene.water.values() {
            for i in [0, 1, 2, 0, 2, 3] {
                surface.push(Flat {
                    pos: w.corners[i].into(),
                    color: w.color,
                });
            }
        }
        let water = vertex_buffer(bytemuck::cast_slice(&surface));

        phase!(self, "buffers");
        let mut stats = Stats {
            coarser,
            simpler: detail < 1.0,
            ..Default::default()
        };
        let target = self.targets[turn.for_window as usize].as_ref().context("no target")?;
        let result = target.result.create_view(&Default::default());
        let row = (view.width * 4).next_multiple_of(256);
        let me = &*self;
        let (lists, (first, second)) = me.workers.join(
            || me.sorted(&main),
            || {
                let sun = |i: usize| layers.get(i).map(|(_, b)| me.sorted_for_sun(b)).unwrap_or_default();
                rayon::join(|| sun(0), || sun(1))
            },
        );
        phase!(self, "sort");
        // For each of the passes the pieces in their order: two shadow maps, and the picture before and after the water.
        let mut pieces: Vec<(usize, Piece)> = vec![];
        for (i, ((base, batches), lists)) in layers.iter().zip([&first, &second]).enumerate() {
            for (k, list) in lists.iter().enumerate() {
                let piece = |list| Piece { shadow: true, pipeline: &me.shadow[k], batches, base: *base, list, materials: k == 0 };
                pieces.extend(list.chunks(PIECE).map(|l| (i, piece(l))));
            }
        }
        for (pass, k) in [(2, 0), (2, 4), (2, 1), (2, 5), (3, 2), (3, 3)] {
            let piece = |list| Piece { shadow: false, pipeline: &me.mesh[k], batches: &main, base: 0, list, materials: true };
            pieces.extend(lists[k].chunks(PIECE).map(|l| (pass, piece(l))));
        }
        let views = [&shadow_groups[0], &shadow_groups[1], &group, &group];
        let mut recorded: [Vec<wgpu::RenderBundle>; 4] = Default::default();
        if let Some(instances) = &instance_buffer {
            let record = |(pass, piece): &(usize, Piece)| me.record(piece, views[*pass], instances);
            let all: Vec<_> = me.workers.install(|| pieces.par_iter().map(record).collect());
            for ((pass, _), (bundle, own)) in pieces.iter().zip(all) {
                recorded[*pass].push(bundle);
                if *pass > 1 {
                    stats.draws += own.draws;
                    stats.triangles += own.triangles;
                }
            }
        }
        phase!(self, "record");
        let shadow = |i: usize| {
            let mut encoder = me.device.create_command_encoder(&Default::default());
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("shadow"),
                color_attachments: &[],
                depth_stencil_attachment: Some(depth(&me.shadow_layers[i], 1.0, wgpu::StoreOp::Store)),
                ..Default::default()
            });
            pass.execute_bundles(&recorded[i]);
            drop(pass);
            encoder.finish()
        };
        let picture = || {
            let mut encoder = me.device.create_command_encoder(&Default::default());
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("picture"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &target.color,
                    depth_slice: None,
                    resolve_target: Some(&result),
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color::BLACK),
                        store: wgpu::StoreOp::Discard,
                    },
                })],
                depth_stencil_attachment: Some(depth(&target.depth, 0.0, wgpu::StoreOp::Discard)),
                ..Default::default()
            });
            pass.set_bind_group(0, &group, &[]);
            pass.set_pipeline(&me.sky);
            pass.draw(0..3, 0..1);
            pass.execute_bundles(&recorded[2]);
            if let Some(b) = water.as_ref().filter(|_| view.mode != Mode::Collision) {
                pass.set_bind_group(0, &group, &[]);
                pass.set_pipeline(&me.water);
                pass.set_vertex_buffer(0, b.slice(..));
                pass.draw(0..surface.len() as u32, 0..1);
            }
            pass.execute_bundles(&recorded[3]);
            // What was recorded leaves nothing set.
            pass.set_bind_group(0, &group, &[]);
            if let Some(b) = &flats {
                pass.set_pipeline(&me.flat[view.on_top as usize]);
                pass.set_vertex_buffer(0, b.slice(..));
                pass.draw(0..view.flats.len() as u32, 0..1);
            }
            if let Some(b) = &lines {
                pass.set_pipeline(&me.line[view.on_top as usize]);
                pass.set_vertex_buffer(0, b.slice(..));
                pass.draw(0..6, 0..view.lines.len() as u32);
            }
            drop(pass);
            encoder.copy_texture_to_buffer(
                target.result.as_image_copy(),
                wgpu::TexelCopyBufferInfo {
                    buffer: &target.readback,
                    layout: wgpu::TexelCopyBufferLayout {
                        offset: 0,
                        bytes_per_row: Some(row),
                        rows_per_image: None,
                    },
                },
                wgpu::Extent3d {
                    width: view.width,
                    height: view.height,
                    depth_or_array_layers: 1,
                },
            );
            encoder.finish()
        };
        let of_sun = |i: usize| (i < layers.len()).then(|| shadow(i));
        let (last, (first, second)) = me.workers.join(picture, || rayon::join(|| of_sun(0), || of_sun(1)));
        let work = first.into_iter().chain(second).chain([last]);
        #[cfg(test)]
        if self.dry {
            drop(work.collect::<Vec<_>>());
            phase!(self, "encode");
            stats.objects = main.iter().map(|b| b.count as usize).sum();
            stats.loaded_mb = self.loaded_bytes() >> 20;
            return Ok(Some(Picture { width: view.width, height: view.height, pixels: vec![], stats, rev: self.scene.rev }));
        }
        phase!(self, "encode");
        self.queue.submit(work);
        phase!(self, "submit");
        target.readback.map_async(wgpu::MapMode::Read, .., |_| {});
        self.wait()?;
        phase!(self, "card");
        if let Some(e) = self.trouble.lock().take() {
            bail!("{e}");
        }
        let mut pixels = Vec::with_capacity((view.width * view.height * 4) as usize);
        {
            let mapped = target
                .readback
                .get_mapped_range(..)
                .map_err(|e| anyhow!("{e:?}"))?;
            for line in mapped.chunks_exact(row as usize) {
                pixels.extend_from_slice(&line[..view.width as usize * 4]);
            }
        }
        target.readback.unmap();

        phase!(self, "copy");
        stats.objects = main.iter().map(|b| b.count as usize).sum();
        stats.loaded_mb = self.loaded_bytes() >> 20;
        Ok(Some(Picture {
            width: view.width,
            height: view.height,
            pixels,
            stats,
            rev: self.scene.rev,
        }))
    }
}

fn depth(
    view: &wgpu::TextureView,
    clear: f32,
    store: wgpu::StoreOp,
) -> wgpu::RenderPassDepthStencilAttachment<'_> {
    wgpu::RenderPassDepthStencilAttachment {
        view,
        depth_ops: Some(wgpu::Operations {
            load: wgpu::LoadOp::Clear(clear),
            store,
        }),
        stencil_ops: None,
    }
}

/// Sunlight view over the part of the world where one of the two shadow maps is used.
fn cascade(camera: &Camera, aspect: f32, number: usize) -> Mat4 {
    let (_, _, forward) = camera.axes();
    let (center, half) = match camera.flat {
        Some(h) => (camera.at, h * aspect.max(1.0) * [0.36, 0.75][number]),
        None => {
            let half = [28.0, 190.0][number];
            (camera.eye + forward * half * 0.75, half)
        }
    };
    let turn = Mat4::look_at_rh(sun() * 700.0, Vec3::ZERO, Vec3::Z);
    // Moves in whole texels, otherwise shadow edges crawl when the camera moves.
    let texel = half * 2.0 / SHADOW_SIZE as f32;
    let c = turn.transform_point3(center);
    let c = Vec3::new(
        (c.x / texel).round() * texel,
        (c.y / texel).round() * texel,
        c.z,
    );
    Mat4::orthographic_rh(
        c.x - half,
        c.x + half,
        c.y - half,
        c.y + half,
        -c.z - 700.0,
        -c.z + 700.0,
    ) * turn
}

impl LoadedLevel {
    fn new(device: &wgpu::Device, queue: &wgpu::Queue, shape: &Shape, level: &Level) -> Self {
        let parts: Vec<_> = level.parts.iter().map(|(i, _)| &shape.parts[*i as usize]).collect();
        // Copies must be a multiple of four bytes.
        let size = level.bytes.next_multiple_of(4).max(4);
        let usage = wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::INDEX;
        let buffer = device.create_buffer(&wgpu::BufferDescriptor {
            label: None,
            size,
            usage: usage | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let mut data = vec![0u8; size as usize];
        let mut at = 0;
        let mut bases: HashMap<u32, i32> = HashMap::new();
        let mut write = |bytes: &[u8]| {
            data[at..at + bytes.len()].copy_from_slice(bytes);
            at += bytes.len();
            at
        };
        let mut long = 0;
        for (first, count) in ranges(&parts) {
            bases.insert(first, (long / size_of::<Vertex>()) as i32);
            let own = &shape.vertices()[first as usize..(first + count) as usize];
            long = write(bytemuck::cast_slice(own));
        }
        let mut short = long;
        for p in parts.iter().filter(|p| !is_short(p)) {
            short = write(bytemuck::cast_slice(corners(shape, p)));
        }
        for p in parts.iter().filter(|p| is_short(p)) {
            let list: Vec<u16> = corners(shape, p).iter().map(|i| *i as u16).collect();
            write(bytemuck::cast_slice(&list));
        }
        queue.write_buffer(&buffer, 0, &data);

        let mut first_index = [0, 0];
        let parts = parts.iter().zip(&level.parts).map(|(p, (_, material))| {
            let short = is_short(p);
            let part = LoadedPart {
                material: *material,
                first_vertex: bases[&p.first_vertex],
                first_index: first_index[short as usize],
                count: p.index_count,
                short,
            };
            first_index[short as usize] += p.index_count;
            part
        });
        let parts = parts.collect();
        Self { buffer, long: long as u64, short: short as u64, end: size, parts }
    }
}

fn portions<T>(list: Vec<T>, most: u64, bytes: impl Fn(&T) -> u64) -> Vec<Vec<T>> {
    let mut out = vec![vec![]];
    let mut sum = 0;
    for item in list {
        let own = bytes(&item);
        if sum + own > most && sum > 0 {
            out.push(vec![]);
            sum = 0;
        }
        sum += own;
        out.last_mut().expect("starts with one").push(item);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Draft, Fnv, Object};
    use crate::render::Camera;

    /// Twelve walls next to each other, each with a texture of its own of 1024 x 1024, 5.6 MB with its smaller versions.
    fn world(dir: &Path) -> World {
        std::fs::create_dir_all(dir.join("level/art")).unwrap();
        let mut world = World {
            level: "l".into(),
            ..Default::default()
        };
        let mut draft = Draft::default();
        for i in 0..12u32 {
            let picture = image::RgbaImage::from_fn(1024, 1024, |x, y| {
                image::Rgba([(x ^ y) as u8, (i * 20) as u8, 90, 255])
            });
            picture
                .save(dir.join(format!("level/art/{i}.png")))
                .unwrap();
            let definition = serde_json::json!({"name": format!("m{i}"), "class": "Material", "version": 1.5,
                "Stages": [{"baseColorMap": format!("/levels/l/art/{i}.png")}, {}, {}, {}]});
            let name = format!("m{i}");
            let material = Material::parse(&name, &definition).unwrap();
            draft.materials.push((name.as_str().into(), Some(material)));
            let script =
                format!("mat('{name}') quad({{0,0,0}},{{2,0,0}},{{2,0,2}},{{0,0,2}},{{0,0,1,1}})");
            let shape = format!("wall{i}");
            let made = crate::build::run_script(
                shape.as_str().into(),
                &script,
                &serde_json::json!({}),
                Vec3::ZERO,
                None,
                &|_| true,
            );
            draft
                .shapes
                .push((shape.as_str().into(), Some(made.unwrap())));
            let op = serde_json::json!({"do": "add", "shape": shape, "pos": [i * 2, 0, 0]});
            world.commit("a", "", std::mem::take(&mut draft));
            crate::edit::edit(&mut world, "a", "", &[serde_json::from_value(op).unwrap()]).unwrap();
        }
        assert!(
            world
                .objects
                .values()
                .all(|o: &Arc<Object>| o.shape.is_some())
        );
        world
    }

    #[test]
    fn a_small_budget_gives_coarser_pictures_and_never_a_crash() {
        let Ok(card) = Card::find(crate::render::Role::Server) else {
            eprintln!("no graphics card, nothing was tested");
            return;
        };
        let dir = std::env::temp_dir().join(format!("agentic-budget-{}", std::process::id()));
        let world = Arc::new(RwLock::new(world(&dir)));
        let mut gpu = Gpu::new(&card).unwrap();
        let view = |x: f32, back: f32| View {
            camera: Camera {
                eye: Vec3::new(x, -back, 1.0),
                at: Vec3::new(x, 0.0, 1.0),
                fov: 60.0,
                flat: None,
            },
            width: 1600,
            height: 900,
            mode: Mode::Game,
            marked: vec![],
            lines: vec![],
            flats: vec![],
            on_top: false,
        };
        let mut draw = |v: View, mb: u64| {
            let turn = Turn { for_window: true, memory: &|| (mb << 20, 0), hurry: &|| false };
            gpu.draw(&world, &dir, &v, &turn).map(|p| p.expect("nobody hurries"))
        };
        // From far away no wall is wider than 50 pixels, so 64 to 128 texels suffice.
        let far = draw(view(12.0, 60.0), 500).unwrap();
        assert!(far.stats.loaded_mb <= 1, "{}", far.stats.loaded_mb);
        // Everything within two metres of the eye, with room and without.
        let near = draw(view(12.0, 6.0), 500).unwrap();
        assert!(near.stats.loaded_mb > 8, "{}", near.stats.loaded_mb);
        let tight = draw(view(12.0, 6.0), 4).unwrap();
        assert!(tight.stats.loaded_mb <= 4, "{}", tight.stats.loaded_mb);
        assert_eq!(tight.stats.draws, near.stats.draws);
        let differ = near.pixels.iter().zip(&tight.pixels);
        let differ =
            differ.map(|(a, b)| a.abs_diff(*b) as u64).sum::<u64>() / near.pixels.len() as u64;
        assert!(differ < 40, "{differ}");
        let e = draw(view(12.0, 6.0), 0).err().unwrap().to_string();
        assert!(e.contains("needs"), "{e}");
        assert_eq!(draw(view(12.0, 6.0), 500).unwrap().pixels, near.pixels);
        // Out of sight goes, the last picture stays.
        let all = gpu.loaded_bytes();
        gpu.shrink(all);
        assert_eq!(gpu.loaded_bytes(), all);
        for t in gpu.textures.list.iter_mut().flatten().take(6) {
            t.used -= Duration::from_secs(5);
        }
        gpu.shrink(0);
        let left = gpu.loaded_bytes();
        assert!(left > 0 && left < all, "{left} of {all}");
        std::fs::remove_dir_all(&dir).ok();
    }

    /// Not a test of anything: tells how long pictures of a real map take, and which part of the work takes it. GME_BENCH names
    /// the project folder, a copy of one: `GME_BENCH=... cargo test --release -p editor how_long -- --ignored --nocapture`.
    #[test]
    #[ignore = "measures, with a map of your own"]
    fn how_long_pictures_of_a_real_map_take() {
        let dir = PathBuf::from(std::env::var("GME_BENCH").unwrap());
        let (_, world) = crate::store::Project::open(&dir).unwrap();
        println!(
            "{} objects, {} with a shape, {} shapes, {} materials",
            world.objects.len(),
            world.objects.values().filter(|o| o.shape.is_some()).count(),
            world.shapes.len(),
            world.materials.len()
        );
        let labels = crate::labels::read(&world).unwrap();
        let at = std::env::var("GME_BENCH_AT").unwrap_or("Rademarkt".into());
        let middle = crate::labels::find(&labels, &at).unwrap().middle();
        println!("{at}: {middle}");
        let some = world.objects.values().find(|o| o.shape.is_some()).unwrap().clone();
        let world = Arc::new(RwLock::new(world));
        let card = Card::find(crate::render::Role::Server).unwrap();
        println!("{}", card.adapter.get_info().name);
        let mut gpu = Gpu::new(&card).unwrap();
        gpu.dry = std::env::var("GME_BENCH_DRAW").is_err();
        let number = |name: &str, or: u32| std::env::var(name).map_or(or, |v| v.parse().unwrap());
        let (width, height) = (number("GME_BENCH_WIDE", 1600), number("GME_BENCH_HIGH", 900));
        let frames = number("GME_BENCH_FRAMES", 40);
        let camera = |kind: &str, t: f32| {
            let (s, c) = (t * 0.5).sin_cos();
            let (eye, at) = match kind {
                "street" => (middle + Vec3::new(c * 25.0, s * 25.0, 1.8), middle + Vec3::new(-s * 60.0, c * 60.0, 6.0)),
                "roofs" => (middle + Vec3::new(c * 160.0, s * 160.0, 70.0), middle),
                _ => (middle + Vec3::new(c * 900.0, s * 900.0, 350.0), middle),
            };
            Camera { eye, at, fov: 60.0, flat: (kind == "map").then_some(1500.0 + t * 20.0) }
        };
        let only = std::env::var("GME_BENCH_SCENE").ok();
        let scenes = [("street", false), ("street", true), ("roofs", false), ("far", false), ("map", false)];
        for (kind, edits) in scenes.into_iter().filter(|(k, _)| only.as_ref().is_none_or(|o| o == k)) {
            let (mut sums, mut order): (HashMap<&str, Vec<f32>>, Vec<&str>) = Default::default();
            let mut hash = Fnv::default();
            let mut whole = vec![];
            let mut first = 0.0;
            let mut stats = Stats::default();
            let mut begun = Instant::now();
            for i in 0..=frames {
                // Loading is not counted, and a slow scene ends sooner.
                if i == 1 {
                    begun = Instant::now();
                } else if i > 5 && begun.elapsed() > Duration::from_secs(5) {
                    break;
                }
                if edits {
                    let mut o = Object::clone(&some);
                    o.name = i.to_string();
                    let draft = Draft { objects: vec![(o.id, Some(o))], ..Default::default() };
                    world.write().commit("a", "", draft);
                }
                let camera = match kind {
                    "map" => Camera::above(middle.x, middle.y, 0.0, 1500.0 + i as f32),
                    _ => camera(kind, i as f32 / frames.max(1) as f32),
                };
                let view = View {
                    camera, width, height, mode: Mode::Game,
                    marked: vec![], lines: vec![], flats: vec![], on_top: false,
                };
                gpu.times.lock().clear();
                let start = Instant::now();
                let memory = || (3000 << 20, card.memory().map_or(0, |m| m.ours));
                let turn = Turn { for_window: true, memory: &memory, hurry: &|| false };
                let picture = gpu.draw(&world, &dir, &view, &turn).unwrap().unwrap();
                let took = start.elapsed().as_secs_f32() * 1000.0;
                hash.write(&picture.pixels);
                if i == 0 {
                    (first, stats) = (took, picture.stats.clone());
                    let name = format!("{kind}.png");
                    if let Some(out) = std::env::var("GME_BENCH_PICTURES").ok().filter(|_| !gpu.dry) {
                        let mut p = picture.pixels.clone();
                        p.as_chunks_mut::<4>().0.iter_mut().for_each(|p| p.swap(0, 2));
                        image::RgbaImage::from_raw(width, height, p).unwrap().save(Path::new(&out).join(name)).unwrap();
                    }
                    continue;
                }
                whole.push(took);
                stats = picture.stats;
                for (name, ms) in &*gpu.times.lock() {
                    if !order.contains(name) {
                        order.push(name);
                    }
                    sums.entry(name).or_default().push(*ms);
                }
            }
            let middle = |v: &mut Vec<f32>| {
                v.sort_unstable_by(f32::total_cmp);
                (v[v.len() / 2], v[v.len() - 1 - v.len() / 20])
            };
            if whole.is_empty() {
                whole.push(first);
            }
            let (half, slow) = middle(&mut whole);
            println!(
                "\n{kind}{}: {half:.1} ms, slowest twentieth {slow:.1}, first {first:.0}; {} objects {} draws {:.1} M triangles {} MB, pictures {:016x}",
                if edits { " while others edit" } else { "" },
                stats.objects, stats.draws, stats.triangles as f32 / 1e6, stats.loaded_mb, hash.0
            );
            for name in order {
                let (half, slow) = middle(sums.get_mut(name).unwrap());
                println!("  {name:14} {half:7.2} {slow:7.2}");
            }
        }
    }
}
