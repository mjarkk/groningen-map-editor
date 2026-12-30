use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow, bail};
use glam::{Mat4, Vec2, Vec3, Vec4};
use parking_lot::{Mutex, RwLock};
use rayon::prelude::*;
use wgpu::util::{BufferInitDescriptor, DeviceExt};

use super::card::Card;
use super::scene::{Batch, Instance, Scene};
use super::texture::{Loaded, TextureFile, upload};
use super::{Camera, Flat, Line, Mode, Picture, Stats, View};
use crate::model::{Fnv, Material, Part, Shape, Vertex, World};

const COLOR: wgpu::TextureFormat = wgpu::TextureFormat::Bgra8UnormSrgb;
const DEPTH: wgpu::TextureFormat = wgpu::TextureFormat::Depth32Float;
const SAMPLES: u32 = 4;
const SHADOW_SIZE: u32 = 2048;
/// Uploads go through memory of the card too, so they are finished in portions: small ones when there is little room, because each
/// of them takes a wait for the card.
const PORTIONS: std::ops::Range<u64> = 16 << 20..128 << 20;
/// When the memory does not suffice, textures get up to so many times half their size.
const COARSEST: u32 = 5;
/// Width of pictures that may be a chart of single colours.
const CHART: f32 = 256.0;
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
    /// See `content`. Keeping the shape itself would keep every version that was ever edited in memory.
    content: u64,
    /// The points, then the indices of 32 bits, then those of 16.
    buffer: wgpu::Buffer,
    /// Where the indices of 32 and of 16 bits begin.
    long: u64,
    short: u64,
    parts: Vec<LoadedPart>,
    bytes: u64,
    used: Instant,
}

struct LoadedPart {
    material: String,
    first_vertex: i32,
    first_index: u32,
    count: u32,
    short: bool,
}

/// What decides how large the textures of a part must be.
struct PartFacts {
    min: Vec3,
    max: Vec3,
    /// Metres that one repeat of the texture covers.
    metres: f32,
    /// Has triangles that take one colour from the picture.
    single: bool,
}

struct LoadedTexture {
    view: wgpu::TextureView,
    bytes: u64,
    /// So many of the largest versions were left out.
    skipped: u32,
    used: Mutex<Instant>,
}

struct LoadedMaterial {
    material: Arc<Material>,
    group: wgpu::BindGroup,
    /// 0 to 3: +1 for two-sided, +2 for translucent.
    pipeline: usize,
    textures: Vec<Arc<LoadedTexture>>,
}

type LevelKey = (Arc<str>, i32);
/// Path in the level, and whether it holds colours.
type TextureKey = (Arc<str>, bool);

/// What one picture needs.
#[derive(Default)]
struct Needs {
    levels: HashMap<LevelKey, Arc<Shape>>,
    /// Texels across beyond which nobody sees a difference, and whether it may be a chart of single colours.
    textures: HashMap<TextureKey, (f32, bool)>,
    materials: HashMap<String, (Arc<Material>, Maps)>,
}

/// The textures of a material in the order of the shader, as far as they are in the project.
type Maps = [Option<TextureKey>; 9];
/// What the shader calls them.
const FLAGS: [i32; 9] = [1, 2, 4, 8, 32, 64, 128, 256, 512];
const DETAILS: std::ops::Range<usize> = 4..7;

fn maps(world: &World, m: &Material) -> Maps {
    let color = |p| (p, true);
    let data = |p| (p, false);
    [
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
    // The game's own files are not in the project; those surfaces show their plain colour.
    .map(|(path, color)| Some((world.local_path(path.as_ref()?)?.into(), color)))
}

struct Target {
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
    mesh: [wgpu::RenderPipeline; 4],
    shadow: wgpu::RenderPipeline,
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
    levels: HashMap<LevelKey, LoadedLevel>,
    /// With their `content`.
    facts: HashMap<LevelKey, (u64, Vec<PartFacts>)>,
    textures: HashMap<TextureKey, Arc<LoadedTexture>>,
    /// None for files that cannot be read.
    files: HashMap<Arc<str>, Option<Arc<TextureFile>>>,
    materials: HashMap<String, LoadedMaterial>,
    target: Option<Target>,
    scene: Scene,
    scene_of: Option<(usize, PathBuf)>,
    trouble: Arc<Mutex<Option<String>>>,
    lost: Arc<AtomicBool>,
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

struct Recipe<'a> {
    vertex: &'a str,
    fragment: &'a str,
    buffers: &'a [Option<wgpu::VertexBufferLayout<'a>>],
    cull: bool,
    blend: bool,
    depth: wgpu::CompareFunction,
    write: bool,
    shadow: bool,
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
            let textured = r.shadow || r.vertex == "mesh_vertex";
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
                fragment: Some(wgpu::FragmentState {
                    module: &module,
                    entry_point: Some(r.fragment),
                    compilation_options: Default::default(),
                    targets: if r.shadow { &[] } else { &target },
                }),
                multiview_mask: None,
                cache: None,
            })
        };
        let meshes = [Some(VERTEX), Some(INSTANCE)];
        let nearer = wgpu::CompareFunction::GreaterEqual;
        let always = wgpu::CompareFunction::Always;
        let mesh = [0, 1, 2, 3].map(|k| {
            pipeline(Recipe {
                vertex: "mesh_vertex",
                fragment: "mesh_fragment",
                buffers: &meshes,
                cull: k & 1 == 0,
                blend: k & 2 != 0,
                depth: nearer,
                write: k & 2 == 0,
                shadow: false,
            })
        });
        let shadow = pipeline(Recipe {
            vertex: "shadow_vertex",
            fragment: "shadow_fragment",
            buffers: &meshes,
            cull: false,
            blend: false,
            depth: wgpu::CompareFunction::LessEqual,
            write: true,
            shadow: true,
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
            Arc::new(LoadedTexture::new(
                upload(&device, &queue, [1, 1], format, &[&c]),
                0,
                Instant::now(),
            ))
        };
        let (white, missing) = (single([255; 4]), single([255, 0, 255, 255]));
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
            levels: HashMap::new(),
            facts: HashMap::new(),
            textures: HashMap::new(),
            files: HashMap::new(),
            materials: HashMap::new(),
            target: None,
            scene: Scene::default(),
            scene_of: None,
            trouble,
            lost,
            device,
            queue,
        })
    }

    /// Frees everything that belongs to the project shown last.
    pub fn forget(&mut self) {
        self.facts.clear();
        self.files.clear();
        self.scene = Scene::default();
        self.scene_of = None;
        self.unload();
    }

    /// Gives back the memory of the card; the next picture loads what it needs.
    pub fn unload(&mut self) {
        self.levels.clear();
        self.materials.clear();
        self.textures.clear();
        self.target = None;
        self.wait().ok();
    }

    pub fn is_lost(&self) -> bool {
        self.lost.load(Ordering::Acquire)
    }

    /// Down to so many bytes, longest out of sight first. What the last picture shows stays.
    pub fn shrink(&mut self, room: u64) {
        let levels = self.levels.values().map(|l| (l.used, l.bytes));
        let textures = self.textures.values().map(|t| (*t.used.lock(), t.bytes));
        let all: Vec<_> = levels.chain(textures).collect();
        let Some(last) = all.iter().map(|a| a.0).max() else {
            return;
        };
        let needed = all.iter().filter(|a| a.0 == last).map(|a| a.1).sum();
        self.make_room(last, room, needed);
    }

    /// Everything goes that was in no picture since then.
    pub fn unload_older(&mut self, since: Instant) {
        self.levels.retain(|_, l| l.used >= since);
        self.textures.retain(|_, t| *t.used.lock() >= since);
        self.drop_materials();
        self.device.poll(wgpu::PollType::Poll).ok();
    }

    /// A material keeps its textures on the card, so it goes together with the first of them.
    fn drop_materials(&mut self) {
        let mut kept: HashSet<*const LoadedTexture> =
            self.textures.values().map(Arc::as_ptr).collect();
        kept.extend([Arc::as_ptr(&self.white), Arc::as_ptr(&self.missing)]);
        self.materials
            .retain(|_, m| m.textures.iter().all(|t| kept.contains(&Arc::as_ptr(t))));
    }

    pub fn loaded_bytes(&self) -> u64 {
        self.levels.values().map(|s| s.bytes).sum::<u64>()
            + self.textures.values().map(|t| t.bytes).sum::<u64>()
    }

    fn open_files(&mut self, dir: &Path, needs: &Needs) {
        let new: HashSet<&Arc<str>> = needs.textures.keys().map(|k| &k.0).collect();
        let new: Vec<_> = new
            .into_iter()
            .filter(|f| !self.files.contains_key(*f))
            .collect();
        let open = |local: &Arc<str>| {
            let file = TextureFile::open(&dir.join("level").join(&**local))
                .map_err(|e| eprintln!("texture {local}: {e:#}"))
                .ok()
                .map(Arc::new);
            (local.clone(), file)
        };
        let new: Vec<_> = new.into_par_iter().map(open).collect();
        self.files.extend(new);
    }

    /// Lists what these batches need, without loading anything.
    fn add_needs(
        &mut self,
        needs: &mut Needs,
        world: &World,
        (batches, instances): (&[Batch], &[Instance]),
        camera: &Camera,
        height: f32,
    ) {
        // Metres that a pixel covers, one metre from the eye.
        let pixel = 2.0 * (camera.fov.to_radians() / 2.0).tan() / height;
        // Reads the meshes from the disk for the first time, which goes much faster with many at once.
        let new: HashSet<(usize, usize)> = batches.iter().map(|b| (b.kind, b.level)).collect();
        let new: Vec<_> = new
            .into_iter()
            .filter_map(|(kind, level)| {
                let kind = &self.scene.kinds[kind];
                let (detail, parts) = &kind.levels[level];
                let key = (kind.shape.name.clone(), *detail);
                let known = self.facts.get(&key);
                known
                    .is_none_or(|f| f.0 != content(&kind.shape, *detail))
                    .then(|| (key, kind.shape.clone(), parts))
            })
            .collect();
        let new: Vec<_> = new
            .into_par_iter()
            .map(|(key, shape, parts)| {
                let facts = parts.par_iter();
                let facts = facts.map(|i| PartFacts::of(&shape, &shape.parts[*i]));
                let facts = facts.collect();
                let content = content(&shape, key.1);
                (key, (content, facts))
            })
            .collect();
        self.facts.extend(new);
        for b in batches {
            let kind = &self.scene.kinds[b.kind];
            let (detail, parts) = &kind.levels[b.level];
            let shape = &kind.shape;
            let key = (shape.name.clone(), *detail);
            let facts = &self.facts[&key].1;
            let single = (b.count == 1).then(|| {
                let [x, y, z] = instances[b.first as usize].rows.map(Vec4::from);
                Mat4::from_cols(x, y, z, Vec4::W).transpose()
            });
            for (&i, facts) in parts.iter().zip(facts) {
                let name = &shape.parts[i].material;
                let per_pixel = match camera.flat {
                    Some(h) => h / height,
                    None => {
                        let near = match &single {
                            Some(m) => facts.distance(m, camera.eye),
                            None => b.near,
                        };
                        near.max(0.3) * pixel
                    }
                };
                if !needs.materials.contains_key(name) {
                    let known = world.materials.get(&**name).cloned();
                    let material = known.unwrap_or_else(|| {
                        Arc::new(Material {
                            name: name.clone(),
                            color: [1.0, 0.0, 1.0, 1.0],
                            roughness: 1.0,
                            ..Default::default()
                        })
                    });
                    let maps = maps(world, &material);
                    needs.materials.insert(name.clone(), (material, maps));
                }
                let (material, maps) = &needs.materials[name];
                for (nth, key) in maps.iter().enumerate() {
                    let Some(key) = key else { continue };
                    let scale = material.detail_scale;
                    let repeats = match DETAILS.contains(&nth) {
                        true => scale[0].min(scale[1]).max(1.0),
                        false => 1.0,
                    };
                    let want = facts.metres / repeats / per_pixel;
                    let known = needs.textures.entry(key.clone()).or_insert((0.0, false));
                    *known = (known.0.max(want), known.1 || facts.single);
                }
            }
            needs.levels.entry(key).or_insert_with(|| shape.clone());
        }
    }

    /// Makes room for this picture and loads what is not there yet. `room`: bytes for meshes and textures.
    /// Gives how many times the textures are half as large as they should be.
    fn load(&mut self, dir: &Path, needs: Needs, room: u64) -> Result<u32> {
        let now = Instant::now();
        let meshes: u64 = needs.levels.iter().map(|(k, s)| level_bytes(s, k.1)).sum();
        self.open_files(dir, &needs);
        let mut files = vec![];
        for (key, (want, chart)) in needs.textures {
            let file = self.files.get(&key.0).cloned().flatten();
            files.push((key, want, chart, file));
        }
        // First with the larger versions that happen to be loaded, then as small as nobody sees, then smaller still.
        let sizes = |coarser: Option<u32>| -> (u64, Vec<u32>) {
            let mut total = meshes;
            let mut skips = vec![];
            for (key, want, chart, file) in &files {
                let mut skip = 0;
                if let Some(file) = file {
                    let halved = coarser.unwrap_or(0);
                    // Smaller versions of a colour chart run its colours together.
                    let least = if *chart { CHART } else { 0.0 };
                    skip = file.skip((want / (1 << halved) as f32).max(least));
                    if let (None, Some(t)) = (coarser, self.textures.get(key)) {
                        skip = skip.min(t.skipped);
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

        for (key, shape) in &needs.levels {
            if let Some(l) = self.levels.get_mut(key) {
                match l.content == content(shape, key.1) {
                    true => l.used = now,
                    false => drop(self.levels.remove(key)),
                }
            }
        }
        for ((key, .., file), skip) in files.iter().zip(&skips) {
            if let Some(t) = self.textures.get(key) {
                match file.is_none() || t.skipped == *skip {
                    true => *t.used.lock() = now,
                    false => drop(self.textures.remove(key)),
                }
            }
        }
        self.make_room(now, room, total);

        let kept = self.loaded_bytes();
        let mut before = None;
        let spare = room.saturating_sub(kept.max(total));
        let portion = (spare / 4).clamp(PORTIONS.start, PORTIONS.end);
        let mut meshes = needs.levels;
        meshes.retain(|k, _| !self.levels.contains_key(k));
        let meshes: Vec<(LevelKey, Arc<Shape>)> = meshes.into_iter().collect();
        for list in portions(meshes, portion, |(k, s)| level_bytes(s, k.1)) {
            let load = |(key, shape): (LevelKey, Arc<Shape>)| {
                let level = LoadedLevel::new(&self.device, &self.queue, shape, key.1, now);
                (key, level)
            };
            let loaded: Vec<_> = list.into_par_iter().map(load).collect();
            self.levels.extend(loaded);
            self.hand_over(&mut before)?;
        }
        let mut textures = vec![];
        for ((key, .., file), skip) in files.into_iter().zip(skips) {
            if self.textures.contains_key(&key) {
                continue;
            }
            match file {
                Some(file) => textures.push((key, file, skip)),
                None => drop(self.textures.insert(key, self.missing.clone())),
            }
        }
        for list in portions(textures, portion, |(_, f, skip)| f.bytes(*skip)) {
            let load = |(key, file, skip): (TextureKey, Arc<TextureFile>, u32)| {
                let done = file.load(&self.device, &self.queue, key.1, skip);
                (key, done.map(|t| LoadedTexture::new(t, skip, now)))
            };
            let loaded: Vec<_> = list.into_par_iter().map(load).collect();
            for (key, done) in loaded {
                let texture = done.map(Arc::new).unwrap_or_else(|e| {
                    eprintln!("texture {}: {e:#}", key.0);
                    self.files.insert(key.0.clone(), None);
                    self.missing.clone()
                });
                self.textures.insert(key, texture);
            }
            self.hand_over(&mut before)?;
        }
        self.drop_materials();
        Ok(coarser.unwrap_or(0))
    }

    /// What was longest out of sight goes first. What this picture uses, marked with `now`, stays.
    fn make_room(&mut self, now: Instant, room: u64, needed: u64) {
        enum Old {
            Level(LevelKey),
            Texture(TextureKey),
        }
        let mut old: Vec<(Instant, u64, Old)> = vec![];
        for (k, l) in &self.levels {
            old.push((l.used, l.bytes, Old::Level(k.clone())));
        }
        for (k, t) in &self.textures {
            old.push((*t.used.lock(), t.bytes, Old::Texture(k.clone())));
        }
        old.retain(|o| o.0 != now);
        old.sort_unstable_by_key(|o| o.0);
        let mut total = needed + old.iter().map(|o| o.1).sum::<u64>();
        for (_, bytes, what) in old {
            if total <= room {
                break;
            }
            total -= bytes;
            match what {
                Old::Level(k) => drop(self.levels.remove(&k)),
                Old::Texture(k) => drop(self.textures.remove(&k)),
            }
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
            timeout: Some(Duration::from_secs(20)),
        };
        if let Err(e) = self.device.poll(wait) {
            self.lost.store(true, Ordering::Release);
            bail!("the graphics card does not answer: {e}");
        }
        Ok(())
    }

    fn load_material(&mut self, name: &str, material: Arc<Material>, maps: &Maps) {
        let mut flags = 0;
        let mut textures = vec![];
        for (key, flag) in maps.iter().zip(FLAGS) {
            let loaded = key.as_ref().and_then(|k| self.textures.get(k));
            if loaded.is_some() {
                flags |= flag;
            }
            textures.push(loaded.unwrap_or(&self.white).clone());
        }
        let same = |m: &LoadedMaterial| {
            let mut both = m.textures.iter().zip(&textures);
            Arc::ptr_eq(&m.material, &material) && both.all(|(a, b)| Arc::ptr_eq(a, b))
        };
        if self.materials.get(name).is_some_and(same) {
            return;
        }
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
        let pipeline = material.two_sided as usize + 2 * material.translucent as usize;
        let loaded = LoadedMaterial {
            material,
            group,
            pipeline,
            textures,
        };
        self.materials.insert(name.to_owned(), loaded);
    }

    fn target(&mut self, width: u32, height: u32) {
        if self
            .target
            .as_ref()
            .is_some_and(|t| t.size == (width, height))
        {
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
        self.target = Some(Target {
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

    fn batches<'a>(
        &'a self,
        pass: &mut wgpu::RenderPass<'_>,
        batches: &'a [Batch],
        base: u32,
        pipelines: &'a [(Option<usize>, &'a wgpu::RenderPipeline)],
        stats: &mut Stats,
    ) {
        for (number, pipeline) in pipelines {
            pass.set_pipeline(pipeline);
            for b in batches {
                let kind = &self.scene.kinds[b.kind];
                let key = (kind.shape.name.clone(), kind.levels[b.level].0);
                let Some(loaded) = self.levels.get(&key) else {
                    continue;
                };
                let mut bound = None;
                for part in &loaded.parts {
                    let Some(material) = self.materials.get(&part.material) else {
                        continue;
                    };
                    if part.count == 0 || number.is_some_and(|n| n != material.pipeline) {
                        continue;
                    }
                    if bound.is_none() {
                        pass.set_vertex_buffer(0, loaded.buffer.slice(..loaded.long));
                    }
                    if bound != Some(part.short) {
                        let (range, format) = match part.short {
                            true => (loaded.short..loaded.bytes, wgpu::IndexFormat::Uint16),
                            false => (loaded.long..loaded.short, wgpu::IndexFormat::Uint32),
                        };
                        pass.set_index_buffer(loaded.buffer.slice(range), format);
                        bound = Some(part.short);
                    }
                    pass.set_bind_group(1, &material.group, &[]);
                    pass.draw_indexed(
                        part.first_index..part.first_index + part.count,
                        part.first_vertex,
                        base + b.first..base + b.first + b.count,
                    );
                    stats.draws += 1;
                    stats.triangles += (part.count / 3) as u64 * b.count as u64;
                }
            }
        }
    }

    /// `memory` tells how many bytes of the card this program may have, and how many it has.
    pub fn draw(
        &mut self,
        world: &Arc<RwLock<World>>,
        dir: &Path,
        view: &View,
        memory: &dyn Fn() -> (u64, u64),
    ) -> Result<Picture> {
        if view.width == 0 || view.height == 0 || view.width > 4096 || view.height > 4096 {
            bail!("a picture must be between 1 and 4096 pixels wide and high");
        }
        self.trouble.lock().take();
        let me = (Arc::as_ptr(world) as usize, dir.to_owned());
        if self.scene_of.as_ref() != Some(&me) {
            self.forget();
        }
        let world = world.read();
        if self.scene_of.is_none() || self.scene.rev != world.rev || self.scene.moved(&world) {
            self.scene.follow(&world);
            self.scene_of = Some(me);
        }

        let camera = &view.camera;
        let aspect = view.width as f32 / view.height as f32;
        let clip = camera.clip(aspect);
        let shadows = view.mode != Mode::Collision;
        let cascades = [0, 1].map(|i| cascade(camera, aspect, i));
        self.target(view.width, view.height);
        // The driver also counts the pictures themselves, the program's own tables and holes between the pieces.
        let (allowed, ours) = memory();
        let mut other = ours.saturating_sub(self.loaded_bytes());
        if other > allowed / 2 && !self.levels.is_empty() {
            self.unload();
            self.target(view.width, view.height);
            other = memory().1;
        }
        let room = allowed.saturating_sub(other);
        let height = view.height as f32;
        let mut detail = 1.0;
        let (instances, main, layers, materials, coarser) = loop {
            let (mut instances, main) = self.scene.visible(&clip, view, 0.0, detail);
            let mut layers = vec![];
            for c in cascades.iter().filter(|_| shadows) {
                let (more, batches) = self.scene.visible(c, view, 6.0, detail);
                layers.push((instances.len() as u32, batches));
                instances.extend(more);
            }
            let mut needs = Needs::default();
            self.add_needs(&mut needs, &world, (&main, &instances), camera, height);
            for (base, batches) in &layers {
                let own = &instances[*base as usize..];
                self.add_needs(&mut needs, &world, (batches, own), camera, height);
            }
            let materials = std::mem::take(&mut needs.materials);
            match self.load(dir, needs, room) {
                Ok(coarser) => break (instances, main, layers, materials, coarser),
                // A picture with simpler models is better than none.
                Err(_) if detail > SIMPLEST => detail /= 2.0,
                Err(e) => return Err(e),
            }
        };
        drop(world);
        for (name, (material, maps)) in materials {
            self.load_material(&name, material, &maps);
        }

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
        for w in &self.scene.water {
            for i in [0, 1, 2, 0, 2, 3] {
                surface.push(Flat {
                    pos: w.corners[i].into(),
                    color: w.color,
                });
            }
        }
        let water = vertex_buffer(bytemuck::cast_slice(&surface));

        let mut stats = Stats {
            coarser,
            simpler: detail < 1.0,
            ..Default::default()
        };
        let mut encoder = self.device.create_command_encoder(&Default::default());
        for (i, (base, batches)) in layers.iter().enumerate() {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("shadow"),
                color_attachments: &[],
                depth_stencil_attachment: Some(depth(
                    &self.shadow_layers[i],
                    1.0,
                    wgpu::StoreOp::Store,
                )),
                ..Default::default()
            });
            if let Some(b) = &instance_buffer {
                pass.set_bind_group(0, &shadow_groups[i], &[]);
                pass.set_vertex_buffer(1, b.slice(..));
                self.batches(
                    &mut pass,
                    batches,
                    *base,
                    &[(None, &self.shadow)],
                    &mut Stats::default(),
                );
            }
        }
        let target = self.target.as_ref().context("no target")?;
        let result = target.result.create_view(&Default::default());
        {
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
            pass.set_pipeline(&self.sky);
            pass.draw(0..3, 0..1);
            if let Some(b) = &instance_buffer {
                pass.set_vertex_buffer(1, b.slice(..));
                self.batches(
                    &mut pass,
                    &main,
                    0,
                    &[(Some(0), &self.mesh[0]), (Some(1), &self.mesh[1])],
                    &mut stats,
                );
            }
            if let Some(b) = water.as_ref().filter(|_| view.mode != Mode::Collision) {
                pass.set_pipeline(&self.water);
                pass.set_vertex_buffer(0, b.slice(..));
                pass.draw(0..surface.len() as u32, 0..1);
            }
            if let Some(b) = &instance_buffer {
                pass.set_vertex_buffer(1, b.slice(..));
                self.batches(
                    &mut pass,
                    &main,
                    0,
                    &[(Some(2), &self.mesh[2]), (Some(3), &self.mesh[3])],
                    &mut stats,
                );
            }
            if let Some(b) = &flats {
                pass.set_pipeline(&self.flat[view.on_top as usize]);
                pass.set_vertex_buffer(0, b.slice(..));
                pass.draw(0..view.flats.len() as u32, 0..1);
            }
            if let Some(b) = &lines {
                pass.set_pipeline(&self.line[view.on_top as usize]);
                pass.set_vertex_buffer(0, b.slice(..));
                pass.draw(0..6, 0..view.lines.len() as u32);
            }
        }
        let row = (view.width * 4).next_multiple_of(256);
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
        self.queue.submit([encoder.finish()]);
        target.readback.map_async(wgpu::MapMode::Read, .., |_| {});
        self.wait()?;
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

        stats.objects = main.iter().map(|b| b.count as usize).sum();
        stats.loaded_mb = self.loaded_bytes() >> 20;
        Ok(Picture {
            width: view.width,
            height: view.height,
            pixels,
            stats,
        })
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
    fn new(
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        shape: Arc<Shape>,
        detail: i32,
        now: Instant,
    ) -> Self {
        let parts: Vec<&Part> = shape.parts.iter().filter(|p| p.detail == detail).collect();
        // Copies must be a multiple of four bytes.
        let size = level_bytes(&shape, detail).next_multiple_of(4).max(4);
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
            short = write(bytemuck::cast_slice(corners(&shape, p)));
        }
        for p in parts.iter().filter(|p| is_short(p)) {
            let list: Vec<u16> = corners(&shape, p).iter().map(|i| *i as u16).collect();
            write(bytemuck::cast_slice(&list));
        }
        queue.write_buffer(&buffer, 0, &data);
        let (long, short) = (long as u64, short as u64);

        let mut first_index = [0, 0];
        let parts = parts.iter().map(|p| {
            let short = is_short(p);
            let part = LoadedPart {
                material: p.material.clone(),
                first_vertex: bases[&p.first_vertex],
                first_index: first_index[short as usize],
                count: p.index_count,
                short,
            };
            first_index[short as usize] += p.index_count;
            part
        });
        let parts = parts.collect();
        Self {
            content: content(&shape, detail),
            buffer,
            long,
            short,
            parts,
            bytes: size,
            used: now,
        }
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

impl LoadedTexture {
    fn new(t: Loaded, skipped: u32, now: Instant) -> Self {
        Self {
            view: t.view,
            bytes: t.bytes,
            skipped,
            used: Mutex::new(now),
        }
    }
}

/// Do 16 bits suffice for the indices?
fn is_short(p: &Part) -> bool {
    p.vertex_count <= 1 << 16
}

/// The points of these parts as first point and count. Parts of one node share them.
fn ranges(parts: &[&Part]) -> Vec<(u32, u32)> {
    let mut list: Vec<(u32, u32)> = vec![];
    for p in parts {
        let own = (p.first_vertex, p.vertex_count);
        if !list.contains(&own) {
            list.push(own);
        }
    }
    list
}

/// The same for another copy of the same level: a save gives every edited shape a new place.
fn content(shape: &Shape, detail: i32) -> u64 {
    let mut hash = Fnv(shape.hash);
    for p in shape.parts.iter().filter(|p| p.detail == detail) {
        hash.write(&p.first_index.to_le_bytes());
        hash.write(&p.index_count.to_le_bytes());
    }
    hash.0
}

fn level_bytes(shape: &Shape, detail: i32) -> u64 {
    let parts: Vec<&Part> = shape.parts.iter().filter(|p| p.detail == detail).collect();
    let points: u32 = ranges(&parts).iter().map(|r| r.1).sum();
    let indices = parts.iter().map(|p| {
        let index = if is_short(p) { 2 } else { 4 };
        p.index_count as u64 * index
    });
    points as u64 * size_of::<Vertex>() as u64 + indices.sum::<u64>()
}

fn points<'a>(shape: &'a Shape, p: &Part) -> &'a [Vertex] {
    let from = p.first_vertex as usize;
    &shape.vertices()[from..from + p.vertex_count as usize]
}

fn corners<'a>(shape: &'a Shape, p: &Part) -> &'a [u32] {
    let from = p.first_index as usize;
    &shape.indices()[from..from + p.index_count as usize]
}

impl PartFacts {
    fn of(shape: &Shape, part: &Part) -> Self {
        const LOOKED_AT: usize = 500;
        let points = points(shape, part);
        let used = corners(shape, part);
        let (min, max) = crate::model::bounds(used.iter().map(|i| points[*i as usize].pos.into()));
        let triangles = used.as_chunks::<3>().0;
        let (mut metres, mut single) = (vec![], false);
        for t in triangles
            .iter()
            .step_by((triangles.len() / LOOKED_AT).max(1))
        {
            let c = t.map(|i| &points[i as usize]);
            let p = c.map(|c| Vec3::from(c.pos));
            let uv = c.map(|c| Vec2::from(c.uv));
            let area = (p[1] - p[0]).cross(p[2] - p[0]).length();
            let on_picture = (uv[1] - uv[0]).perp_dot(uv[2] - uv[0]).abs();
            if on_picture > 1e-12 {
                metres.push((area / on_picture).sqrt());
            } else if area > 1e-8 {
                single = true;
            }
        }
        metres.sort_unstable_by(f32::total_cmp);
        // Nearly the largest, with some to spare; one odd triangle does not count.
        let metres = metres.get(metres.len() * 9 / 10).map_or(0.0, |m| m * 1.3);
        Self {
            min,
            max,
            metres,
            single,
        }
    }

    /// From a point in the world to the box around the part, with the part placed by `m`.
    fn distance(&self, m: &Mat4, eye: Vec3) -> f32 {
        let local = m.inverse().transform_point3(eye);
        let near = local.max(self.min).min(self.max);
        (m.transform_point3(near) - eye).length()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Draft, Object};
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
        let mut draw = |v: View, mb: u64| gpu.draw(&world, &dir, &v, &|| (mb << 20, 0));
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
        for t in gpu.textures.values().take(6) {
            *t.used.lock() -= Duration::from_secs(5);
        }
        gpu.shrink(0);
        let left = gpu.loaded_bytes();
        assert!(left > 0 && left < all, "{left} of {all}");
        std::fs::remove_dir_all(&dir).ok();
    }
}
