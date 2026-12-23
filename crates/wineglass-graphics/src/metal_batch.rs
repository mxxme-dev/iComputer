//! Ordered, isolated GPU render-pass islands. The CPU texture store remains
//! authoritative until a whole batch has completed and all requested aspects
//! have been read back. No in-place GPU mutation of a guest-owned CPU plane.
use crate::{
    metal_world_gpu::{
        CubeLevel, ShadowDepthKey, ShadowDepthUploadCache, WorldColorPacket, WorldColorPipeline,
    },
    resident_present::SharedPresentGpu,
};
use std::sync::{mpsc, Arc, OnceLock};
use std::time::{Duration, Instant};
mod depth_restore;
mod sampled_cache;
const MAX_DRAWS: usize = 256;
const MAX_TEXELS: u64 = 4 * 1024 * 1024;
const MAX_SOURCE_BYTES: usize = 32 * 1024 * 1024;
const MAX_VERTEX_BYTES: usize = 16 * 1024 * 1024;

pub fn enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        std::env::var_os("WINEGLASS_METAL_GPU_BATCH").as_deref() == Some(std::ffi::OsStr::new("1"))
    })
}
pub(crate) fn requested_features(adapter: &wgpu::Adapter) -> wgpu::Features {
    if !enabled() {
        return wgpu::Features::empty();
    }
    adapter.features()
        & (wgpu::Features::DEPTH32FLOAT_STENCIL8 | wgpu::Features::RG11B10UFLOAT_RENDERABLE)
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SourceStamp {
    pub id: u64,
    pub generation: u64,
}
pub struct BatchCube<'a> {
    pub stamp: SourceStamp,
    pub format: u64,
    pub levels: &'a [CubeLevel<'a>],
}
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct BatchTarget {
    pub size: [u32; 2],
    pub color: u64,
    pub depth: u64,
    pub clear_color: [u8; 4],
    pub clear_depth: f32,
    pub clear_stencil: Option<u8>,
}
/// A snapshot of real initialized CPU-owned color and depth subresources.
/// No data is invented for uninitialized planes or unsupported depth layouts.
#[derive(Clone, Copy)]
pub struct BatchLoad<'a> {
    pub color: &'a [u8],
    pub depth: &'a [u8],
    pub depth_key: ShadowDepthKey,
}
pub struct BatchShadow<'a> {
    pub key: ShadowDepthKey,
    pub bytes: &'a [u8],
}
pub struct BatchCookie<'a> {
    pub stamp: SourceStamp,
    pub format: u64,
    pub size: [u32; 2],
    pub bytes: &'a [u8],
}
pub struct BatchDraw<'a> {
    pub packet: &'a WorldColorPacket,
    pub cube: usize,
    pub shadow: Option<usize>,
    pub main_cookie: Option<usize>,
    pub atlas_cookie: Option<usize>,
}
#[derive(Debug)]
pub struct BatchOutput {
    /// Native format bytes; e.g., BGRA remains BGRA rather than RGBA.
    pub color: Vec<u8>,
    pub depth: Vec<u8>,
    pub stencil: Option<Vec<u8>>,
    pub elapsed_ms: f64,
    pub stats: BatchStats,
}
#[derive(Clone, Copy, Debug, Default)]
pub struct BatchStats {
    pub source_hits: usize,
    pub source_uploads: usize,
    pub source_upload_bytes: usize,
    pub source_ms: f64,
    pub prepare_ms: f64,
    pub render_readback_ms: f64,
}
impl BatchStats {
    fn hit(&mut self) {
        self.source_hits += 1;
    }
    fn upload(&mut self, bytes: usize) {
        self.source_uploads += 1;
        self.source_upload_bytes = self.source_upload_bytes.saturating_add(bytes);
    }
}

fn color(f: u64, features: wgpu::Features, target: bool) -> Option<wgpu::TextureFormat> {
    use wgpu::TextureFormat::*;
    Some(match f {
        70 => Rgba8Unorm,
        71 => Rgba8UnormSrgb,
        80 => Bgra8Unorm,
        81 => Bgra8UnormSrgb,
        92 if !target || features.contains(wgpu::Features::RG11B10UFLOAT_RENDERABLE) => {
            Rg11b10Float
        }
        _ => return None,
    })
}
fn depth(f: u64, features: wgpu::Features) -> Option<wgpu::TextureFormat> {
    Some(match f {
        252 => wgpu::TextureFormat::Depth32Float,
        260 if features.contains(wgpu::Features::DEPTH32FLOAT_STENCIL8) => {
            wgpu::TextureFormat::Depth32FloatStencil8
        }
        _ => return None,
    })
}
fn srgb_decode(v: f64) -> f64 {
    if v <= 0.04045 {
        v / 12.92
    } else {
        ((v + 0.055) / 1.055).powf(2.4)
    }
}
fn clear_color(target: BatchTarget) -> wgpu::Color {
    let mut c = target.clear_color.map(|x| f64::from(x) / 255.);
    // The existing scalar clear stores supplied code values as raw bytes.
    // Native sRGB render attachments apply encode, so undo exactly once.
    if matches!(target.color, 71 | 81) {
        for v in &mut c[..3] {
            *v = srgb_decode(*v);
        }
    }
    wgpu::Color {
        r: c[0],
        g: c[1],
        b: c[2],
        a: c[3],
    }
}
pub struct BatchContext {
    device: Arc<wgpu::Device>,
    queue: Arc<wgpu::Queue>,
    world: WorldColorPipeline,
    shadow_upload: ShadowDepthUploadCache,
    sampled: sampled_cache::Cache,
    // None in live contexts: packed buffers are always used. Only the
    // isolated hardware oracle can compare the old per-packet allocation.
    fixture_single_draw_buffers: Option<bool>,
    depth_restore: std::collections::HashMap<wgpu::TextureFormat, depth_restore::Restore>,
}
impl BatchContext {
    /// Synthetic-only hardware fixture entry. It does not replace the live
    /// context with a private device and is never called by guest dispatch.
    #[doc(hidden)]
    pub fn hardware_fixture() -> Option<(Self, String)> {
        let instance = wgpu::Instance::new(wgpu::InstanceDescriptor {
            backends: wgpu::Backends::VULKAN,
            ..Default::default()
        });
        let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
            power_preference: wgpu::PowerPreference::HighPerformance,
            compatible_surface: None,
            force_fallback_adapter: false,
        }))?;
        let info = adapter.get_info();
        if info.backend != wgpu::Backend::Vulkan
            || !matches!(
                info.device_type,
                wgpu::DeviceType::DiscreteGpu | wgpu::DeviceType::IntegratedGpu
            )
        {
            return None;
        }
        let features = adapter.features()
            & (wgpu::Features::DEPTH32FLOAT_STENCIL8 | wgpu::Features::RG11B10UFLOAT_RENDERABLE);
        let (device, queue) = pollster::block_on(adapter.request_device(
            &wgpu::DeviceDescriptor {
                label: Some("isolated ordered Metal hardware fixture"),
                required_features: features,
                required_limits: wgpu::Limits::default(),
            },
            None,
        ))
        .ok()?;
        let mut context = Self::new(Arc::new(device), Arc::new(queue))?;
        context.fixture_single_draw_buffers = Some(false);
        Some((context, info.name))
    }
    pub fn from_presenter(p: &SharedPresentGpu) -> Option<Self> {
        let (device, queue) = p.metal_device_queue()?;
        Self::new(device, queue)
    }
    pub fn new(device: Arc<wgpu::Device>, queue: Arc<wgpu::Queue>) -> Option<Self> {
        let world = WorldColorPipeline::new(device.clone())?;
        let shadow_upload = ShadowDepthUploadCache::new(device.clone(), queue.clone());
        Some(Self {
            device,
            queue,
            world,
            shadow_upload,
            sampled: Default::default(),
            fixture_single_draw_buffers: None,
            depth_restore: Default::default(),
        })
    }
    #[doc(hidden)]
    pub fn fixture_force_single_draw_buffers(&mut self, value: bool) -> Option<()> {
        *self.fixture_single_draw_buffers.as_mut()? = value;
        Some(())
    }
    pub fn render(
        &mut self,
        target: BatchTarget,
        load: Option<BatchLoad<'_>>,
        sources: &[BatchCube<'_>],
        shadows: &[BatchShadow<'_>],
        cookies: &[BatchCookie<'_>],
        draws: &[BatchDraw<'_>],
    ) -> Result<BatchOutput, &'static str> {
        let started = Instant::now();
        let [w, h] = target.size;
        let lim = self.device.limits().max_texture_dimension_2d;
        let features = self.device.features();
        let cf = color(target.color, features, true).ok_or("gpu-color-format-feature")?;
        let df = depth(target.depth, features).ok_or("gpu-depth-format-feature")?;
        if w == 0
            || h == 0
            || w > lim
            || h > lim
            || u64::from(w) * u64::from(h) > MAX_TEXELS
            || !(0. ..=1.).contains(&target.clear_depth)
            || (target.depth == 260) != target.clear_stencil.is_some()
        {
            return Err("gpu-target-shape-clear");
        }
        if let Some(load) = load {
            let pixels = w as usize * h as usize;
            if load.depth_key.size != target.size
                || load.depth_key.format != target.depth
                || load.color.len() != pixels * 4
                || load.depth.len() != pixels * if target.depth == 260 { 8 } else { 4 }
            {
                return Err("gpu-loaded-target-shape");
            }
        }
        if draws.is_empty()
            || draws.len() > MAX_DRAWS
            || sources.is_empty()
            || sources.len() > MAX_DRAWS
            || shadows.len() > 16
            || cookies.len() > 32
        {
            return Err("gpu-batch-budget");
        }
        let mut vertex_bytes = 0usize;
        for draw in draws {
            let p = draw.packet;
            let source = sources.get(draw.cube).ok_or("gpu-cube-binding")?;
            let shadow = match draw.shadow {
                Some(i) => Some(shadows.get(i).ok_or("gpu-shadow-binding")?),
                None => None,
            };
            if p.raster.key.shadow != shadow.is_some()
                || p.shadow_format != shadow.map(|s| s.key.format)
            {
                return Err("gpu-shadow-format-or-binding");
            }
            for (index, spec) in [
                (draw.main_cookie, p.main_cookie),
                (draw.atlas_cookie, p.atlas_cookie),
            ] {
                match (index, spec) {
                    (None, None) => {}
                    (Some(i), Some(t)) => {
                        let source = cookies.get(i).ok_or("gpu-cookie-binding")?;
                        if source.format != t.format || source.size != t.size {
                            return Err("gpu-cookie-format-shape");
                        }
                    }
                    _ => return Err("gpu-cookie-binding"),
                }
            }
            if p.raster.size != target.size
                || p.raster.key.color != target.color
                || p.raster.key.depth != target.depth
                || p.cube_format != source.format
                || p.sampler.levels as usize != source.levels.len()
                || !self.world.supports(p)
            {
                return Err("gpu-packet-compatibility");
            }
            vertex_bytes = vertex_bytes
                .checked_add(
                    p.vertices
                        .len()
                        .checked_mul(std::mem::size_of::<crate::metal_world_gpu::WorldVertex>())
                        .ok_or("gpu-vertex-budget")?,
                )
                .and_then(|v| v.checked_add(p.indices.len().checked_mul(4)?))
                .ok_or("gpu-vertex-budget")?;
        }
        if vertex_bytes > MAX_VERTEX_BYTES {
            return Err("gpu-vertex-budget");
        }
        let mut source_bytes = 0usize;
        for src in sources {
            color(src.format, features, false).ok_or("gpu-cube-format")?;
            let edge = src.levels.first().ok_or("gpu-cube-mips")?.edge;
            if edge == 0
                || edge > lim
                || edge > 2048
                || src.levels.len() > edge.ilog2() as usize + 1
            {
                return Err("gpu-cube-shape");
            }
            for (i, l) in src.levels.iter().enumerate() {
                if l.edge != (edge >> i).max(1) {
                    return Err("gpu-cube-mip-size");
                }
                let n = l.edge as usize * l.edge as usize * 4;
                if l.faces.iter().any(|f| f.len() != n) {
                    return Err("gpu-cube-face-size");
                }
                source_bytes = source_bytes.checked_add(6 * n).ok_or("gpu-cube-budget")?;
            }
        }
        for src in cookies {
            let [w, h] = src.size;
            if !matches!(src.format, 70 | 71 | 80 | 81)
                || w == 0
                || h == 0
                || w > lim
                || h > lim
                || u64::from(w) * u64::from(h) > MAX_TEXELS
                || src.bytes.len() != w as usize * h as usize * 4
            {
                return Err("gpu-cookie-format-shape");
            }
            source_bytes = source_bytes
                .checked_add(src.bytes.len())
                .ok_or("gpu-cookie-budget")?;
        }
        if source_bytes > MAX_SOURCE_BYTES {
            return Err("gpu-cube-budget");
        }
        let device = self.device.clone();
        let queue = self.queue.clone();
        device.push_error_scope(wgpu::ErrorFilter::OutOfMemory);
        device.push_error_scope(wgpu::ErrorFilter::Validation);
        let result = (|| -> Result<BatchOutput, &'static str> {
            let mut stats = BatchStats::default();
            let source_start = Instant::now();
            let mut cubes = Vec::with_capacity(sources.len());
            for src in sources {
                let edge = src.levels[0].edge;
                let key = sampled_cache::Key {
                    stamp: src.stamp,
                    format: src.format,
                    size: [edge; 2],
                    layers: 6,
                    levels: src.levels.len() as u32,
                };
                if let Some(texture) = self.sampled.get(key) {
                    stats.hit();
                    cubes.push(texture);
                    continue;
                }
                let image = Arc::new(device.create_texture(&wgpu::TextureDescriptor {
                    label: Some("guest Metal sampled cube"),
                    size: wgpu::Extent3d {
                        width: edge,
                        height: edge,
                        depth_or_array_layers: 6,
                    },
                    mip_level_count: src.levels.len() as u32,
                    sample_count: 1,
                    dimension: wgpu::TextureDimension::D2,
                    format: color(src.format, features, false).unwrap(),
                    usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
                    view_formats: &[],
                }));
                for (i, l) in src.levels.iter().enumerate() {
                    for (face, data) in l.faces.iter().enumerate() {
                        queue.write_texture(
                            wgpu::ImageCopyTexture {
                                texture: &image,
                                mip_level: i as u32,
                                origin: wgpu::Origin3d {
                                    x: 0,
                                    y: 0,
                                    z: face as u32,
                                },
                                aspect: wgpu::TextureAspect::All,
                            },
                            data,
                            wgpu::ImageDataLayout {
                                offset: 0,
                                bytes_per_row: Some(4 * l.edge),
                                rows_per_image: Some(l.edge),
                            },
                            wgpu::Extent3d {
                                width: l.edge,
                                height: l.edge,
                                depth_or_array_layers: 1,
                            },
                        );
                    }
                }
                let bytes = src
                    .levels
                    .iter()
                    .map(|l| l.faces.iter().map(|f| f.len()).sum::<usize>())
                    .sum();
                stats.upload(bytes);
                self.sampled.insert(key, bytes, image.clone());
                cubes.push(image);
            }
            // Immutable mirror of the exact current CPU depth plane. Reuse
            // across islands only under the full process-unique generation.
            let mut gpu_shadows = Vec::with_capacity(shadows.len());
            for shadow in shadows {
                if let Some(texture) = self.shadow_upload.get(shadow.key) {
                    stats.hit();
                    gpu_shadows.push(texture);
                } else {
                    stats.upload(shadow.bytes.len());
                    gpu_shadows.push(
                        self.shadow_upload
                            .get_or_upload(shadow.key, shadow.bytes)
                            .ok_or("gpu-shadow-upload")?,
                    );
                }
            }
            let mut gpu_cookies = Vec::with_capacity(cookies.len());
            for src in cookies {
                let [w, h] = src.size;
                let extent = wgpu::Extent3d {
                    width: w,
                    height: h,
                    depth_or_array_layers: 1,
                };
                let key = sampled_cache::Key {
                    stamp: src.stamp,
                    format: src.format,
                    size: src.size,
                    layers: 1,
                    levels: 1,
                };
                if let Some(texture) = self.sampled.get(key) {
                    stats.hit();
                    gpu_cookies.push(texture);
                    continue;
                }
                let texture = Arc::new(device.create_texture(&wgpu::TextureDescriptor {
                    label: Some("actual Metal cookie level zero"),
                    size: extent,
                    mip_level_count: 1,
                    sample_count: 1,
                    dimension: wgpu::TextureDimension::D2,
                    format: color(src.format, features, false).unwrap(),
                    usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
                    view_formats: &[],
                }));
                queue.write_texture(
                    wgpu::ImageCopyTexture {
                        texture: &texture,
                        mip_level: 0,
                        origin: wgpu::Origin3d::ZERO,
                        aspect: wgpu::TextureAspect::All,
                    },
                    src.bytes,
                    wgpu::ImageDataLayout {
                        offset: 0,
                        bytes_per_row: Some(w * 4),
                        rows_per_image: Some(h),
                    },
                    extent,
                );
                stats.upload(src.bytes.len());
                self.sampled.insert(key, src.bytes.len(), texture.clone());
                gpu_cookies.push(texture);
            }
            stats.source_ms = source_start.elapsed().as_secs_f64() * 1000.;
            let prepare_start = Instant::now();
            let packed = if self.fixture_single_draw_buffers == Some(true) {
                None
            } else {
                Some(
                    self.world
                        .pack_draws(draws.iter().map(|d| d.packet))
                        .ok_or("gpu-packed-draw-buffers")?,
                )
            };
            let mut prepared = Vec::with_capacity(draws.len());
            for (index, draw) in draws.iter().enumerate() {
                let cube = &cubes[draw.cube];
                let shadow = draw.shadow.map(|i| gpu_shadows[i].as_ref());
                let main = draw.main_cookie.map(|i| gpu_cookies[i].as_ref());
                let atlas = draw.atlas_cookie.map(|i| gpu_cookies[i].as_ref());
                let result = if let Some(ref packed) = packed {
                    self.world
                        .prepare_packed_with_cookies(packed, index, cube, shadow, main, atlas)
                } else {
                    self.world
                        .prepare_with_cookies(draw.packet, cube, shadow, main, atlas)
                };
                prepared.push(result.ok_or("gpu-prepare-draw")?);
            }
            stats.prepare_ms = prepare_start.elapsed().as_secs_f64() * 1000.;
            let render_start = Instant::now();
            let extent = wgpu::Extent3d {
                width: w,
                height: h,
                depth_or_array_layers: 1,
            };
            let tex = |format, extra| {
                device.create_texture(&wgpu::TextureDescriptor {
                    label: Some("isolated Metal render target"),
                    size: extent,
                    mip_level_count: 1,
                    sample_count: 1,
                    dimension: wgpu::TextureDimension::D2,
                    format,
                    usage: wgpu::TextureUsages::RENDER_ATTACHMENT
                        | wgpu::TextureUsages::COPY_SRC
                        | extra,
                    view_formats: &[],
                })
            };
            let c = tex(
                cf,
                if load.is_some() {
                    wgpu::TextureUsages::COPY_DST
                } else {
                    wgpu::TextureUsages::empty()
                },
            );
            let d = tex(df, wgpu::TextureUsages::empty());
            let cv = c.create_view(&Default::default());
            let dv = d.create_view(&Default::default());
            let mut encoder = device.create_command_encoder(&Default::default());
            if let Some(initial) = load {
                // Raw normalized/sRGB/BGRA/HDR bits retain their actual format,
                // unlike uploading a CPU-converted RGBA screenshot.
                queue.write_texture(
                    wgpu::ImageCopyTexture {
                        texture: &c,
                        mip_level: 0,
                        origin: wgpu::Origin3d::ZERO,
                        aspect: wgpu::TextureAspect::All,
                    },
                    initial.color,
                    wgpu::ImageDataLayout {
                        offset: 0,
                        bytes_per_row: Some(w * 4),
                        rows_per_image: Some(h),
                    },
                    extent,
                );
                let restore = self
                    .depth_restore
                    .entry(df)
                    .or_insert_with(|| depth_restore::Restore::new(&device, df));
                restore
                    .record(&device, &queue, &mut encoder, target, &dv, initial)
                    .ok_or("gpu-loaded-depth-restore")?;
            }
            {
                let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                    label: Some("ordered Metal draw island"),
                    color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                        view: &cv,
                        resolve_target: None,
                        ops: wgpu::Operations {
                            load: if load.is_some() {
                                wgpu::LoadOp::Load
                            } else {
                                wgpu::LoadOp::Clear(clear_color(target))
                            },
                            store: wgpu::StoreOp::Store,
                        },
                    })],
                    depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                        view: &dv,
                        depth_ops: Some(wgpu::Operations {
                            load: if load.is_some() {
                                wgpu::LoadOp::Load
                            } else {
                                wgpu::LoadOp::Clear(target.clear_depth)
                            },
                            store: wgpu::StoreOp::Store,
                        }),
                        stencil_ops: target.clear_stencil.map(|v| wgpu::Operations {
                            load: if load.is_some() {
                                wgpu::LoadOp::Load
                            } else {
                                wgpu::LoadOp::Clear(u32::from(v))
                            },
                            store: wgpu::StoreOp::Store,
                        }),
                    }),
                    timestamp_writes: None,
                    occlusion_query_set: None,
                });
                for draw in &prepared {
                    draw.record(&mut pass);
                }
            }
            let cb = Readback::record(
                &device,
                &mut encoder,
                &c,
                wgpu::TextureAspect::All,
                extent,
                4,
            );
            let db = Readback::record(
                &device,
                &mut encoder,
                &d,
                wgpu::TextureAspect::DepthOnly,
                extent,
                4,
            );
            let sb = target.clear_stencil.map(|_| {
                Readback::record(
                    &device,
                    &mut encoder,
                    &d,
                    wgpu::TextureAspect::StencilOnly,
                    extent,
                    1,
                )
            });
            queue.submit([encoder.finish()]);
            let color = cb.read(&device).ok_or("gpu-color-readback")?;
            let depth = db.read(&device).ok_or("gpu-depth-readback")?;
            let stencil = match sb {
                Some(s) => Some(s.read(&device).ok_or("gpu-stencil-readback")?),
                None => None,
            };
            if depth
                .chunks_exact(4)
                .any(|p| !(0. ..=1.).contains(&f32::from_le_bytes(p.try_into().unwrap())))
            {
                return Err("gpu-depth-result");
            }
            if let (Some(s), Some(clear)) = (&stencil, target.clear_stencil) {
                if s.iter().any(|&v| v != clear) {
                    return Err("gpu-stencil-result");
                }
            }
            stats.render_readback_ms = render_start.elapsed().as_secs_f64() * 1000.;
            Ok(BatchOutput {
                color,
                depth,
                stencil,
                elapsed_ms: started.elapsed().as_secs_f64() * 1000.,
                stats,
            })
        })();
        let validation = pollster::block_on(device.pop_error_scope());
        let oom = pollster::block_on(device.pop_error_scope());
        // A newly inserted mirror isn't proven valid until the actual queue
        // completes and both native scopes succeed. On any failure forget all
        // source mirrors; CPU authoritative replay remains unchanged.
        if validation.is_some() || oom.is_some() || result.is_err() {
            self.shadow_upload.clear_batch();
            self.sampled.clear();
        }
        if validation.is_some() {
            Err("gpu-validation")
        } else if oom.is_some() {
            Err("gpu-allocation")
        } else {
            result
        }
    }
}
struct Readback {
    buffer: wgpu::Buffer,
    row: usize,
    stride: usize,
}
impl Readback {
    fn record(
        device: &wgpu::Device,
        encoder: &mut wgpu::CommandEncoder,
        texture: &wgpu::Texture,
        aspect: wgpu::TextureAspect,
        extent: wgpu::Extent3d,
        bpp: u32,
    ) -> Self {
        let row = extent.width * bpp;
        let stride =
            row.div_ceil(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT) * wgpu::COPY_BYTES_PER_ROW_ALIGNMENT;
        let buffer = device.create_buffer(&wgpu::BufferDescriptor {
            label: None,
            size: u64::from(stride) * u64::from(extent.height),
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });
        encoder.copy_texture_to_buffer(
            wgpu::ImageCopyTexture {
                texture,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect,
            },
            wgpu::ImageCopyBuffer {
                buffer: &buffer,
                layout: wgpu::ImageDataLayout {
                    offset: 0,
                    bytes_per_row: Some(stride),
                    rows_per_image: Some(extent.height),
                },
            },
            extent,
        );
        Self {
            buffer,
            row: row as usize,
            stride: stride as usize,
        }
    }
    fn read(self, device: &wgpu::Device) -> Option<Vec<u8>> {
        let slice = self.buffer.slice(..);
        let (tx, rx) = mpsc::channel();
        slice.map_async(wgpu::MapMode::Read, move |r| {
            let _ = tx.send(r);
        });
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            device.poll(wgpu::Maintain::Poll);
            match rx.try_recv() {
                Ok(Ok(())) => break,
                Err(mpsc::TryRecvError::Empty) if Instant::now() < deadline => {
                    std::thread::sleep(Duration::from_millis(1))
                }
                _ => return None,
            }
        }
        let data = slice.get_mapped_range();
        let out = data
            .chunks_exact(self.stride)
            .flat_map(|r| r[..self.row].iter().copied())
            .collect();
        drop(data);
        self.buffer.unmap();
        Some(out)
    }
}
#[cfg(test)]
mod tests {
    #[test]
    fn optional_formats_and_srgb_clear_dont_fake_depth_or_double_encode() {
        use super::*;
        assert!(depth(260, wgpu::Features::empty()).is_none());
        assert_eq!(
            depth(260, wgpu::Features::DEPTH32FLOAT_STENCIL8),
            Some(wgpu::TextureFormat::Depth32FloatStencil8)
        );
        assert!(depth(255, wgpu::Features::all()).is_none());
        assert!(color(92, wgpu::Features::empty(), true).is_none());
        let t = BatchTarget {
            size: [2, 2],
            color: 81,
            depth: 260,
            clear_color: [128, 64, 32, 192],
            clear_depth: 0.,
            clear_stencil: Some(9),
        };
        let c = clear_color(t);
        assert!((c.r - 0.21586).abs() < 0.0001);
        assert!((c.a - 192. / 255.).abs() < 1e-12);
    }
}
