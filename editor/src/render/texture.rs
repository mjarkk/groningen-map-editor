//! Picture files, of which any size can be loaded.

use std::fs::{self, File};
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, Result, bail};
use memmap2::Mmap;

pub struct Loaded {
    pub view: wgpu::TextureView,
    pub bytes: u64,
}

pub struct TextureFile {
    map: Mmap,
    width: u32,
    height: u32,
    format: u32,
    levels: u32,
    /// Side of a block in texels, and its bytes.
    block: (u32, u32),
}

/// Always loaded whole. It saves next to nothing, and palettes with a few pixels for each colour would turn grey.
const SMALL: u32 = 256;

/// Red, green, blue and alpha with 8 bits each, as DDS files number it.
const RGBA8: u32 = 28;

fn dds_format(number: u32, color: bool) -> Result<wgpu::TextureFormat> {
    use wgpu::TextureFormat as F;
    let pick = |a, b| if color { a } else { b };
    Ok(match number {
        71 | 72 => pick(F::Bc1RgbaUnormSrgb, F::Bc1RgbaUnorm),
        77 | 78 => pick(F::Bc3RgbaUnormSrgb, F::Bc3RgbaUnorm),
        80 => F::Bc4RUnorm,
        83 => F::Bc5RgUnorm,
        98 | 99 => pick(F::Bc7RgbaUnormSrgb, F::Bc7RgbaUnorm),
        RGBA8 | 29 => pick(F::Rgba8UnormSrgb, F::Rgba8Unorm),
        other => bail!("DDS format {other} is not supported"),
    })
}

impl TextureFile {
    pub fn open(path: &Path) -> Result<Self> {
        let file = File::open(path)?;
        if path.extension().is_none_or(|e| e != "dds") {
            return Self::open(&unpacked(path)?);
        }
        // Sound: projects never rewrite a texture file in place, they replace it.
        let map = unsafe { Mmap::map(&file)? };
        let word = |at: usize| {
            map.get(at..at + 4)
                .map(|b| u32::from_le_bytes(b.try_into().unwrap()))
        };
        if map.get(..4) != Some(b"DDS ") || map.get(84..88) != Some(b"DX10") {
            bail!("only DDS files with a DX10 header can be read");
        }
        let (height, width) = (word(12).unwrap_or(0), word(16).unwrap_or(0));
        let levels = word(28).unwrap_or(1).max(1);
        let format = word(128).unwrap_or(0);
        let kind = dds_format(format, true)?;
        let block = kind.block_dimensions().0;
        if width == 0 || height == 0 {
            bail!("the picture is empty");
        }
        if !width.is_multiple_of(block) || !height.is_multiple_of(block) {
            bail!("{width} x {height} is not a multiple of {block}");
        }
        Ok(Self {
            width,
            height,
            format,
            levels,
            block: (block, kind.block_copy_size(None).unwrap_or(4)),
            map,
        })
    }

    fn level_bytes(&self, level: u32) -> u64 {
        let (block, bytes) = self.block;
        let side = |s: u32| (s >> level).max(1).div_ceil(block) as u64;
        side(self.width) * side(self.height) * bytes as u64
    }

    /// Without the `skip` largest versions.
    pub fn bytes(&self, skip: u32) -> u64 {
        (skip..self.levels).map(|l| self.level_bytes(l)).sum()
    }

    /// How many of the largest versions can be left out when `want` texels across suffice.
    pub fn skip(&self, want: f32) -> u32 {
        if self.width.max(self.height) <= SMALL {
            return 0;
        }
        let block = self.block.0;
        (1..self.levels)
            .take_while(|s| {
                let (w, h) = (self.width >> s, self.height >> s);
                w.max(h) as f32 >= want
                    && w.min(h) > 0
                    && w.is_multiple_of(block)
                    && h.is_multiple_of(block)
            })
            .last()
            .unwrap_or(0)
    }

    pub fn load(
        &self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        color: bool,
        skip: u32,
    ) -> Result<Loaded> {
        let (width, height) = (self.width >> skip, self.height >> skip);
        let mut at = 148;
        let mut data = vec![];
        for i in 0..self.levels {
            let size = self.level_bytes(i) as usize;
            let level = self.map.get(at..at + size);
            data.push(level.context("the file is cut short")?);
            at += size;
        }
        let format = dds_format(self.format, color)?;
        let data = &data[skip as usize..];
        Ok(upload(device, queue, [width, height], format, data))
    }
}

/// Unpacking a PNG takes a hundred times as long as reading a DDS, and textures are read again and again in other sizes. So the
/// unpacked picture with its smaller versions stays in the cache folder of the user.
fn unpacked(path: &Path) -> Result<PathBuf> {
    let known = fs::metadata(path)?;
    let mut name = std::hash::DefaultHasher::new();
    (path, known.len(), known.modified()?).hash(&mut name);
    let home = || match std::env::var_os("LOCALAPPDATA").filter(|_| cfg!(windows)) {
        Some(d) => Some(PathBuf::from(d).join("Temp")),
        None => std::env::home_dir().map(|h| h.join(".cache")),
    };
    let cache = std::env::var_os("XDG_CACHE_HOME").map(PathBuf::from);
    let cache = cache.or_else(home).unwrap_or_else(std::env::temp_dir);
    let folder = cache.join("groningen-map-editor");
    let file = folder.join(format!("{:016x}.dds", name.finish()));
    if file.is_file() {
        return Ok(file);
    }
    let mut levels = vec![image::open(path)?.to_rgba8()];
    while let Some(last) = levels.last().filter(|l| l.width() > 1 || l.height() > 1) {
        let (w, h) = ((last.width() / 2).max(1), (last.height() / 2).max(1));
        let half = image::imageops::FilterType::Triangle;
        levels.push(image::imageops::resize(last, w, h, half));
    }
    let mut data = vec![0; 148];
    let mut word = |at: usize, v: u32| data[at..at + 4].copy_from_slice(&v.to_le_bytes());
    word(12, levels[0].height());
    word(16, levels[0].width());
    word(28, levels.len() as u32);
    word(128, RGBA8);
    data[..4].copy_from_slice(b"DDS ");
    data[84..88].copy_from_slice(b"DX10");
    levels.iter().for_each(|l| data.extend_from_slice(l));
    fs::create_dir_all(&folder)?;
    // Of pictures that changed or went.
    const OLD: Duration = Duration::from_secs(60 * 24 * 3600);
    for f in fs::read_dir(&folder)?.flatten() {
        let age = f.metadata().and_then(|m| m.modified()).map(|m| m.elapsed());
        if matches!(age, Ok(Ok(age)) if age > OLD) {
            fs::remove_file(f.path()).ok();
        }
    }
    let temp = file.with_extension(std::process::id().to_string());
    fs::write(&temp, data)?;
    fs::rename(&temp, &file)?;
    Ok(file)
}

pub fn upload(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    [width, height]: [u32; 2],
    format: wgpu::TextureFormat,
    levels: &[&[u8]],
) -> Loaded {
    let size = |width, height| wgpu::Extent3d {
        width,
        height,
        depth_or_array_layers: 1,
    };
    let texture = device.create_texture(&wgpu::TextureDescriptor {
        label: None,
        size: size(width, height),
        mip_level_count: levels.len() as u32,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format,
        usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
        view_formats: &[],
        texture_binding_view_dimension: None,
    });
    let (block, bytes) = (
        format.block_dimensions().0,
        format.block_copy_size(None).unwrap_or(4),
    );
    for (i, data) in levels.iter().enumerate() {
        let w = (width >> i).max(1).next_multiple_of(block);
        let h = (height >> i).max(1).next_multiple_of(block);
        queue.write_texture(
            wgpu::TexelCopyTextureInfo {
                mip_level: i as u32,
                ..texture.as_image_copy()
            },
            data,
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(w / block * bytes),
                rows_per_image: None,
            },
            size(w, h),
        );
    }
    Loaded {
        view: texture.create_view(&Default::default()),
        bytes: levels.iter().map(|l| l.len() as u64).sum(),
    }
}
