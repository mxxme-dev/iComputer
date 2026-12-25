//! Metal resource and descriptor snapshots for the software canvas pipeline.
//! Inline bytes are captured at encoding; buffer contents and texture planes are
//! read at execution, after prior blits in the same command buffer.
use super::{
    bitmap, canvas_merged, diffuse_2d, mesh, particles, sdf, sdf_merged, shadow, simple_lit,
    world_graph, ColorState, Stage,
};
use crate::metal::ui_probe::execute::{Detail, Trace};
use crate::metal::{
    render::UiPass, texture::Store, ui_geometry as geo, ui_shader as sh, Blit, FrameworkState,
    GuestMemory, StubOutcome,
};
use std::collections::HashMap;
use std::sync::Arc;
mod descriptors;
use descriptors::*;

#[derive(Clone, Debug, Default)]
pub(super) struct Catalog {
    props: Properties,
    psos: HashMap<u64, Pipeline>,
    enc: HashMap<u64, Encoder>,
}
#[derive(Clone, Debug)]
struct Pipeline {
    attrs: Vec<Attribute>,
    shader: geo::FragmentOp,
    merged_canvas: bool,
    color: ColorState,
    blend: geo::Blend,
    depth: u64,
    stencil: u64,
}
#[derive(Clone, Debug)]
enum Input {
    Bytes(Arc<[u8]>),
    Buffer(u64, u64),
}
impl Input {
    fn read(
        &self,
        buffers: &HashMap<u64, (u64, u64)>,
        mem: &GuestMemory,
        at: u64,
        n: usize,
    ) -> Option<Vec<u8>> {
        let end = at.checked_add(u64::try_from(n).ok()?)?;
        match self {
            Self::Bytes(b) => Some(
                b.get(usize::try_from(at).ok()?..usize::try_from(end).ok()?)?
                    .to_vec(),
            ),
            Self::Buffer(id, offset) => {
                let &(base, len) = buffers.get(id)?;
                if offset.checked_add(end)? > len {
                    return None;
                }
                mem.read_bytes(base.checked_add(*offset)?.checked_add(at)?, n)
                    .ok()
            }
        }
    }
}
#[derive(Clone, Debug, Default)]
struct Encoder {
    pass: Option<UiPass>,
    pipeline: u64,
    src: u64,
    src2: u64,
    src3: u64,
    src4: u64,
    src5: u64,
    sampler: u64,
    sampler2: u64,
    sampler3: u64,
    depth: u64,
    v: HashMap<u64, Input>,
    f: HashMap<u64, Input>,
    state: geo::Raster,
    reference: [u32; 2],
    fill: u64,
    depth_clip: u64,
    unsupported: bool,
}
impl Catalog {
    pub(super) fn begin(&mut self, enc: u64, pass: Option<UiPass>) {
        self.enc.insert(
            enc,
            Encoder {
                pass,
                ..Default::default()
            },
        );
    }
    pub(super) fn end(&mut self, enc: u64) {
        self.enc.remove(&enc);
    }
}
#[derive(Clone, Copy, Debug)]
struct Primitive {
    mode: u64,
    count: u64,
    start: u64,
    indices: Option<(u64, u64, u64)>,
    base: i64,
    instances: u64,
    base_instance: u64,
}
#[derive(Clone)]
pub(in crate::metal) struct Draw {
    pipeline: Pipeline,
    enc: Encoder,
    sampler: geo::Sampler,
    sampler2: Option<geo::Sampler>,
    sampler3: Option<geo::Sampler>,
    world_cookie_sampler: Option<geo::Sampler>,
    world_base_sampler: Option<geo::Sampler>,
    primitive: Primitive,
}
impl std::fmt::Debug for Draw {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CanvasDraw")
            .field("texture", &self.enc.src)
            .field("count", &self.primitive.count)
            .field("pass", &self.enc.pass)
            .finish()
    }
}
fn input_extent(b: &Input, buffers: &HashMap<u64, (u64, u64)>) -> Option<u64> {
    match b {
        Input::Bytes(v) => Some(v.len() as u64),
        Input::Buffer(id, at) => buffers.get(id)?.1.checked_sub(*at),
    }
}
fn attr_format(f: u64) -> Option<(usize, usize)> {
    Some(match f {
        28..=31 => (4, (f - 27) as usize),
        25..=27 => (2, (f - 23) as usize),
        9 | 42 => (1, 4),
        7 | 8 => (1, (f - 5) as usize),
        _ => return None,
    })
}
fn half(b: u16) -> f32 {
    let s = if b & 0x8000 == 0 { 1.0 } else { -1.0 };
    let e = ((b >> 10) & 31) as i32;
    let m = (b & 1023) as f32;
    match e {
        0 => s * m * 2.0f32.powi(-24),
        31 if m == 0. => s * f32::INFINITY,
        31 => f32::NAN,
        _ => s * (1. + m / 1024.) * 2.0f32.powi(e - 15),
    }
}
fn fetch(
    attr: Attribute,
    idx: u64,
    instance: u64,
    streams: &HashMap<u64, Input>,
    buffers: &HashMap<u64, (u64, u64)>,
    mem: &GuestMemory,
) -> Option<[f32; 4]> {
    let (bpp, n) = attr_format(attr.format)?;
    let element = match attr.step {
        0 => 0,
        2 if attr.rate > 0 => instance / attr.rate,
        1 if attr.rate == 1 => idx,
        _ => return None,
    };
    let at = element.checked_mul(attr.stride)?.checked_add(attr.offset)?;
    let bytes = streams.get(&attr.slot)?.read(buffers, mem, at, bpp * n)?;
    let mut out = [0., 0., 0., 1.];
    for (i, c) in bytes.chunks_exact(bpp).enumerate() {
        out[i] = match bpp {
            1 => c[0] as f32 / 255.,
            2 => half(u16::from_le_bytes(c.try_into().ok()?)),
            4 => f32::from_le_bytes(c.try_into().ok()?),
            _ => return None,
        };
    }
    if attr.format == 42 {
        out.swap(0, 2)
    }
    Some(out)
}
impl Draw {
    pub(in crate::metal) fn execute(
        &self,
        cmd: u64,
        store: &mut Store,
        buffers: &HashMap<u64, (u64, u64)>,
        mem: &GuestMemory,
    ) -> bool {
        let probe = crate::metal::ui_probe::take(6, 12);
        if probe {
            let pass = self.enc.pass;
            let ids = pass.map(|p| [p.color, p.depth, p.stencil]);
            let planes = ids.map(|ar| ar.map(|id| store.summary(id)));
            eprintln!("[ui-trace] execute geometry count={} mode={} indexed={} sampled={:?} pass_planes={planes:?} expected_format=[{},{},{}]",self.primitive.count,self.primitive.mode,self.primitive.indices.is_some(),store.summary(self.enc.src),self.pipeline.color.format,self.pipeline.depth,self.pipeline.stencil);
        }
        let trace = Trace::new(crate::metal::ui_probe::enabled());
        let ok = self.execute_checked(store, buffers, mem, &trace).is_some();
        if !ok {
            if let Some(fault) = trace.fault() {
                use std::hash::{Hash, Hasher};
                let expected = [
                    self.pipeline.color.format,
                    self.pipeline.depth,
                    self.pipeline.stencil,
                ];
                let mut k = std::collections::hash_map::DefaultHasher::new();
                std::mem::discriminant(&self.pipeline.shader).hash(&mut k);
                expected.hash(&mut k);
                if let Detail::UniformField {
                    slot, byte, field, ..
                } = fault.detail
                {
                    (slot, byte, field).hash(&mut k);
                }
                if crate::metal::ui_probe::failure("execute", fault.phase, k.finish()) {
                    let targets = self
                        .enc
                        .pass
                        .map(|p| [p.color, p.depth, p.stencil].map(|id| store.summary(id)));
                    let sources = [
                        self.enc.src,
                        self.enc.src2,
                        self.enc.src3,
                        self.enc.src4,
                        self.enc.src5,
                    ]
                    .map(|id| store.summary(id));
                    eprintln!("[metal:first-execute-error] cmd={cmd:#x} pso={:#x} shader={:?} phase={} detail={:?} expected_formats={expected:?} targets(w,h,fmt,backed)={targets:?} sources(w,h,fmt,backed)={sources:?} mode={} indexed={} count={} instances={}",self.enc.pipeline,self.pipeline.shader,fault.phase,fault.detail,self.primitive.mode,self.primitive.indices.is_some(),self.primitive.count,self.primitive.instances);
                }
            }
        }
        if probe {
            eprintln!("[ui-trace] execute result={ok}");
        }
        if !ok && std::env::var_os("WINEGLASS_METAL_TRACE").is_some() {
            static FAIL: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
            let n = FAIL
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed)
                .saturating_add(1);
            if n == 1 || n.is_power_of_two() {
                eprintln!("[metal] canvas resource/draw validation failed #{n}, texture={:?}, pass={:?}, count={}, vertex slots={:?}, fragment slots={:?}",store.summary(self.enc.src),self.enc.pass,self.primitive.count,self.enc.v.keys(),self.enc.f.keys());
            }
        }
        ok
    }
    pub(in crate::metal) fn gpu_pass(&self) -> Option<UiPass> {
        self.enc.pass
    }
    pub(in crate::metal) fn gpu_static_candidate(&self) -> bool {
        matches!(self.pipeline.shader, geo::FragmentOp::WorldColor { .. })
    }
    pub(in crate::metal) fn gpu_packet_skip_reason(&self) -> &'static str {
        match self.pipeline.shader {
            geo::FragmentOp::WorldColor { .. } => {
                if self.enc.state.cull > 2 || self.enc.state.winding > 1 {
                    "gpu-world-cull-state-invalid"
                } else if self.enc.state.depth_bias[0] != 0. || self.enc.state.depth_bias[1] != 0. {
                    "gpu-world-depth-bias"
                } else {
                    "gpu-world-packet-unrepresentable"
                }
            }
            geo::FragmentOp::WorldDiffuse(_)
            | geo::FragmentOp::WorldSimpleLit(_)
            | geo::FragmentOp::SimpleLit => "gpu-prefix-world-other-lighting",
            geo::FragmentOp::Shadow
            | geo::FragmentOp::ShadowLegacy
            | geo::FragmentOp::ShadowInstanced(_) => "gpu-prefix-shadow-caster",
            geo::FragmentOp::Canvas(_) => "gpu-prefix-canvas",
            geo::FragmentOp::Sdf(_)
            | geo::FragmentOp::Distance(_)
            | geo::FragmentOp::MergedSdf(_)
            | geo::FragmentOp::Underlay
            | geo::FragmentOp::TextCore
            | geo::FragmentOp::Bitmap(..) => "gpu-prefix-text",
            _ => "gpu-prefix-other-shader",
        }
    }
    pub(in crate::metal) fn capture_gpu(
        &self,
        store: &mut Store,
        buffers: &HashMap<u64, (u64, u64)>,
        mem: &GuestMemory,
        pass: UiPass,
        target: wineglass_graphics::metal_batch::BatchTarget,
    ) -> Option<crate::metal::gpu_batch::Candidate> {
        // The entire compatible prefix shares this encoder's immutable pass.
        // Explicitly refuse other programs without executing their CPU draw.
        if self.enc.pass != Some(pass) || !self.gpu_static_candidate() {
            return None;
        }
        let mut captured = None;
        let trace = Trace::new(crate::metal::ui_probe::enabled());
        let result =
            self.execute_checked_inner(store, buffers, mem, &trace, Some((&mut captured, target)));
        if let (None, Some(fault)) = (result, trace.fault()) {
            // GPU eligibility failures are not command errors: CPU fallback
            // still executes. Bounded shape/state-only diagnostics distinguish
            // a real missing binding from an unsupported packet format/state.
            use std::hash::{Hash, Hasher};
            let mut shape = std::collections::hash_map::DefaultHasher::new();
            std::mem::discriminant(&self.pipeline.shader).hash(&mut shape);
            self.pipeline.color.format.hash(&mut shape);
            self.pipeline.depth.hash(&mut shape);
            self.enc.state.cull.hash(&mut shape);
            self.enc.state.winding.hash(&mut shape);
            if crate::metal::ui_probe::failure("gpu-capture", fault.phase, shape.finish()) {
                let sources = [
                    self.enc.src,
                    self.enc.src2,
                    self.enc.src3,
                    self.enc.src4,
                    self.enc.src5,
                ]
                .map(|id| store.summary(id));
                eprintln!("[metal:gpu-capture-skip] shader={:?} phase={} detail={:?} color_depth_stencil=({},{},{}) cull={} winding={} depth_bias={:?} stencil_front={:?} stencil_back={:?} sources(w,h,fmt,backed)={sources:?}",
                    self.pipeline.shader, fault.phase, fault.detail,
                    self.pipeline.color.format, self.pipeline.depth, self.pipeline.stencil,
                    self.enc.state.cull,self.enc.state.winding,self.enc.state.depth_bias,
                    self.enc.state.front_stencil,self.enc.state.back_stencil);
            }
        }
        result?;
        captured
    }
    fn execute_checked(
        &self,
        store: &mut Store,
        buffers: &HashMap<u64, (u64, u64)>,
        mem: &GuestMemory,
        trace: &Trace,
    ) -> Option<()> {
        self.execute_checked_inner(store, buffers, mem, trace, None)
    }
    fn execute_checked_inner(
        &self,
        store: &mut Store,
        buffers: &HashMap<u64, (u64, u64)>,
        mem: &GuestMemory,
        trace: &Trace,
        capture: Option<(
            &mut Option<crate::metal::gpu_batch::Candidate>,
            wineglass_graphics::metal_batch::BatchTarget,
        )>,
    ) -> Option<()> {
        let pass = self.enc.pass?;
        trace.phase("attachment-format-mismatch");
        if store.format(pass.color).unwrap_or(0) != self.pipeline.color.format
            || store.format(pass.depth).unwrap_or(0) != self.pipeline.depth
            || store.format(pass.stencil).unwrap_or(0) != self.pipeline.stencil
        {
            return None;
        }
        trace.phase("shader-uniform-decode-or-stage-constraints");
        let read = |input: Option<&Input>, phase, slot, at, n| {
            let value = input.and_then(|b| b.read(buffers, mem, at, n));
            trace.observe(value, phase, || Detail::Read {
                slot: Some(slot),
                offset: at,
                bytes: n,
                available: input.and_then(|b| input_extent(b, buffers)),
            })
        };
        let vr = |slot, at, n| read(self.enc.v.get(&slot), "vertex-uniform", slot, at, n);
        let fr = |slot, at, n| read(self.enc.f.get(&slot), "fragment-uniform", slot, at, n);
        let vs = |slot, n| vr(slot, 0, n);
        // Uniform layouts and stage_in slots differ between canvas and splash.
        // Keep these as distinct compiled vertex/fragment programs; the sampler's
        // dynamic mip bias belongs to this draw, never to the shared descriptor.
        enum BoundVertex {
            ClearColor,
            Mesh(mesh::Transform),
            Diffuse2d(diffuse_2d::Transform),
            SimpleLit(simple_lit::Transform),
            Shadow(shadow::Transform),
            ShadowLegacy(shadow::LegacyTransform),
            ShadowInstanced(Vec<shadow::Transform>),
            WorldGraph(Vec<world_graph::Transform>),
            Particle(particles::Transform),
            Bitmap(bitmap::Transform),
            Sdf(sdf::Transform),
            Distance(sdf::DistanceTransform),
            MergedSdf(sdf_merged::Uniforms),
            Underlay(sdf::UnderlayTransform),
            TextCore(sdf::TextCoreTransform),
            Canvas(sh::VertexUniforms),
            MergedCanvas(canvas_merged::Uniforms),
            Splash(crate::metal::sprite_shader::SpriteUniforms),
        }
        let fs = self.pipeline.shader;
        let mut sampler = self.sampler;
        let mut world_material = None;
        let (vu, fu) = match fs {
            geo::FragmentOp::ClearColor => (
                BoundVertex::ClearColor,
                sh::FragUniforms {
                    add: [0.; 4],
                    clip: [0.; 4],
                    outline: [0.; 4],
                    lighting: None,
                    sdf: None,
                },
            ),
            geo::FragmentOp::WorldDiffuse(cookies) => {
                let vp = vs(0, 64)?;
                let draw = vs(1, 540)?;
                let shadow = vs(2, 64)?;
                let vertex =
                    world_graph::Transform::read_variant(&vp, &draw, &draw[432..], Some(&shadow))?;
                let globals = fr(0, 0, 140)?;
                let lights = self
                    .enc
                    .f
                    .get(&1)
                    .and_then(|b| b.read(buffers, mem, 0, 2048));
                let draw = fr(2, 0, 256)?;
                let shadows = fr(3, 0, 448)?;
                let cookie = if cookies { Some(fr(4, 0, 2768)?) } else { None };
                let mat = self
                    .enc
                    .f
                    .get(&if cookies { 5 } else { 4 })?
                    .read(buffers, mem, 0, 32)?;
                world_material = Some(world_graph::Material::read_diffuse(
                    &globals,
                    lights.as_deref(),
                    &draw,
                    &shadows,
                    cookie.as_deref(),
                    &mat,
                )?);
                (
                    BoundVertex::WorldGraph(vec![vertex]),
                    sh::FragUniforms {
                        add: [0.; 4],
                        clip: [0.; 4],
                        outline: [0.; 4],
                        lighting: None,
                        sdf: None,
                    },
                )
            }
            geo::FragmentOp::WorldSimpleLit(has_shadow) => {
                let vs_shadow = if has_shadow { Some(vs(3, 64)?) } else { None };
                let v = simple_lit::Transform::read_variant(
                    &vs(0, 64)?,
                    &vs(1, 544)?,
                    &vs(2, 16)?,
                    vs_shadow.as_deref(),
                )?;
                let globals = fr(0, 0, if has_shadow { 76 } else { 52 })?;
                let lights = self
                    .enc
                    .f
                    .get(&1)
                    .and_then(|b| b.read(buffers, mem, 0, 2048));
                let draw = fr(2, 0, 224)?;
                let mat = fr(3, 0, 88)?;
                let shadow = if has_shadow {
                    Some(fr(4, 0, 448)?)
                } else {
                    None
                };
                let cookie = fr(if has_shadow { 5 } else { 4 }, 0, 2768)?;
                world_material = Some(world_graph::Material::read_simple_variant(
                    &globals,
                    lights.as_deref(),
                    &draw,
                    shadow.as_deref(),
                    &cookie,
                    &mat,
                )?);
                (
                    BoundVertex::SimpleLit(v),
                    sh::FragUniforms {
                        add: [0.; 4],
                        clip: [0.; 4],
                        outline: [0.; 4],
                        lighting: None,
                        sdf: None,
                    },
                )
            }
            geo::FragmentOp::WorldColor {
                cookies,
                instance,
                shadow: has_shadow,
                color_mode,
            } => {
                let vp = vs(0, 64)?;
                let mut transforms = Vec::new();
                if let Some(base) = instance {
                    let info = vs(1, 8)?;
                    let shadows = if has_shadow { Some(vs(4, 64)?) } else { None };
                    let matrices = self.enc.v.get(&2)?;
                    let sh = self.enc.v.get(&3)?;
                    for local in 0..self.primitive.instances {
                        let idx = shadow::instance_offset(
                            &info,
                            self.primitive.base_instance,
                            local,
                            base,
                        )? / 128;
                        if idx > i32::MAX as u64 / 9 {
                            return None;
                        }
                        let md = matrices.read(buffers, mem, idx.checked_mul(144)?, 108)?;
                        let sh = sh.read(buffers, mem, idx.checked_mul(112)?, 108)?;
                        transforms.push(world_graph::Transform::read_variant(
                            &vp,
                            &md,
                            &sh,
                            shadows.as_deref(),
                        )?);
                    }
                } else {
                    let draw = vs(1, 540)?;
                    let shadows = if has_shadow { Some(vs(2, 64)?) } else { None };
                    transforms.push(world_graph::Transform::read_variant(
                        &vp,
                        &draw,
                        &draw[432..],
                        shadows.as_deref(),
                    )?);
                }
                let globals = fr(0, 0, if cookies { 140 } else { 124 })?;
                let lights = self
                    .enc
                    .f
                    .get(&1)
                    .and_then(|b| b.read(buffers, mem, 0, 2048));
                let draw = fr(2, 0, 256)?;
                let shadows = if has_shadow {
                    Some(fr(3, 0, 448)?)
                } else {
                    None
                };
                let slot = if has_shadow { 4 } else { 3 };
                let cookie = if cookies {
                    Some(fr(slot, 0, 2768)?)
                } else {
                    None
                };
                let mat = self.enc.f.get(&(slot + u64::from(cookies)))?.read(
                    buffers,
                    mem,
                    0,
                    color_mode.material_len(),
                )?;
                world_material = Some(world_graph::Material::read_mode(
                    &globals,
                    lights.as_deref(),
                    &draw,
                    shadows.as_deref(),
                    cookie.as_deref(),
                    &mat,
                    color_mode,
                )?);
                (
                    BoundVertex::WorldGraph(transforms),
                    sh::FragUniforms {
                        add: [0.; 4],
                        clip: [0.; 4],
                        outline: [0.; 4],
                        lighting: None,
                        sdf: None,
                    },
                )
            }
            geo::FragmentOp::ColorLerp => {
                // This pass generates a triangle from vertex IDs and uses integer texture reads.
                let pr = self.primitive;
                if pr.mode != 3 || pr.count != 3 || pr.start != 0 || pr.indices.is_some() {
                    return None;
                }
                let flip = f32::from_le_bytes(vr(0, 160, 4)?.as_slice().try_into().ok()?);
                let screen = fr(0, 0, 8)?;
                let mat = fr(1, 0, 20)?;
                let scalar = |b: &[u8]| f32::from_le_bytes(b.try_into().unwrap());
                let add = mesh::vector(&mat[..16])?;
                let clip = [
                    scalar(&mat[16..20]),
                    scalar(&screen[..4]),
                    scalar(&screen[4..8]),
                    0.,
                ];
                if !flip.is_finite()
                    || !clip.iter().chain(&add).all(|x| x.is_finite())
                    || clip[1] <= 0.
                    || clip[2] <= 0.
                {
                    return None;
                }
                let vertices = [[0., 0.], [2., 0.], [0., 2.]].map(|[u, v]| sh::Vertex {
                    pos: [2. * u - 1., 2. * v - 1., 1., 1.],
                    uv: [u, if flip < 0.5 { 1. - v } else { v }],
                    color: [1.; 4],
                    mask: [0.; 4],
                    uv2: [0.; 2],
                    extra: 0.,
                    aux: [0.; 6],
                    field: [0.; 4],
                });
                trace.phase("texture-binding-or-alias");
                return store.ui_draw(
                    self.enc.src,
                    None,
                    None,
                    pass,
                    sampler,
                    self.enc.state,
                    fs,
                    &sh::FragUniforms {
                        add,
                        clip,
                        outline: [0.; 4],
                        lighting: None,
                        sdf: None,
                    },
                    &vertices,
                    &[0, 1, 2],
                    trace,
                );
            }
            geo::FragmentOp::Mesh(layout, op) => {
                let (object, camera, offset) = layout.slots();
                let matrix = |slot, start| vr(slot, start, 64);
                let transform =
                    mesh::Transform::read(layout, &matrix(object, 0)?, &matrix(camera, offset)?)?;
                let add = if let Some(start) = op.offset() {
                    mesh::vector(&fr(0, start, 16)?)?
                } else {
                    [0.; 4]
                };
                (
                    BoundVertex::Mesh(transform),
                    sh::FragUniforms {
                        add,
                        clip: [0.; 4],
                        outline: [0.; 4],
                        lighting: None,
                        sdf: None,
                    },
                )
            }
            geo::FragmentOp::MergedSdf(f) => {
                let variant = if f.underlay {
                    sdf_merged::Variant::Underlay
                } else {
                    sdf_merged::Variant::FaceOutline
                };
                let v = sdf_merged::Uniforms::read(variant, &vs(0, variant.buffer_size())?)?;
                let (add, clip) = if f.buffer_size() != 0 {
                    f.raster_uniforms(&fr(0, 0, f.buffer_size())?)?
                } else {
                    f.raster_uniforms(&[])?
                };
                (
                    BoundVertex::MergedSdf(v),
                    sh::FragUniforms {
                        add,
                        clip,
                        outline: [0.; 4],
                        lighting: None,
                        sdf: None,
                    },
                )
            }
            geo::FragmentOp::TextCore => {
                let v = sdf::TextCoreTransform::read(&vs(0, 160)?, &vs(1, 64)?, &vs(2, 336)?)?;
                let g = fr(0, 0, 8)?;
                let soft = sdf::textcore_softness(&g)?;
                (
                    BoundVertex::TextCore(v),
                    sh::FragUniforms {
                        add: [soft, 0., 0., 0.],
                        clip: [0.; 4],
                        outline: [0.; 4],
                        lighting: None,
                        sdf: None,
                    },
                )
            }
            geo::FragmentOp::Underlay => {
                let v = sdf::UnderlayTransform::read(&vs(0, 192)?, &vs(2, 64)?, &vs(3, 336)?)?;
                let g = fr(0, 0, 96)?;
                let camera = fr(1, 0, 8)?;
                let material = sdf::Material::read_underlay(&g, &camera, v.color)?;
                (
                    BoundVertex::Underlay(v),
                    sh::FragUniforms {
                        add: [0.; 4],
                        clip: [0.; 4],
                        outline: [0.; 4],
                        lighting: None,
                        sdf: Some(material),
                    },
                )
            }
            geo::FragmentOp::Distance(clip) => {
                let v = sdf::DistanceTransform::read(
                    &vs(0, 200)?,
                    &vs(1, 104)?,
                    &vs(2, 128)?,
                    &vs(3, 336)?,
                )?;
                let g = fr(0, 0, if clip { 96 } else { 72 })?;
                let camera = fr(1, 0, 8)?;
                let material = sdf::Material::read_distance(&g, &camera, clip)?;
                (
                    BoundVertex::Distance(v),
                    sh::FragUniforms {
                        add: [0.; 4],
                        clip: [0.; 4],
                        outline: [0.; 4],
                        lighting: None,
                        sdf: Some(material),
                    },
                )
            }
            geo::FragmentOp::Sdf(clip) => {
                let v = sdf::Transform::checked(&vs(0, 160)?, &vs(2, 64)?, &vs(3, 336)?)
                    .inspect_err(|e| {
                        trace.uniform(
                            "sdf-vertex-uniform-content",
                            e.slot,
                            e.byte,
                            e.field,
                            e.rule,
                        )
                    })
                    .ok()?;
                let g = fr(0, 0, if clip { 124 } else { 84 })?;
                let camera = fr(1, 0, 8)?;
                let material = sdf::Material::checked(&g, &camera, clip)
                    .inspect_err(|e| {
                        trace.uniform(
                            "sdf-fragment-uniform-content",
                            e.slot,
                            e.byte,
                            e.field,
                            e.rule,
                        )
                    })
                    .ok()?;
                (
                    BoundVertex::Sdf(v),
                    sh::FragUniforms {
                        add: [0.; 4],
                        clip: [0.; 4],
                        outline: [0.; 4],
                        lighting: None,
                        sdf: Some(material),
                    },
                )
            }
            geo::FragmentOp::Bitmap(variant, clip) => {
                let v = bitmap::Transform::read(
                    variant,
                    &vs(
                        0,
                        if variant == bitmap::Variant::Regular {
                            80
                        } else {
                            64
                        },
                    )?,
                    &vs(1, 104)?,
                    &vs(2, 64)?,
                    &vs(3, 336)?,
                )?;
                let (add, outline, rect) = if variant == bitmap::Variant::Custom {
                    let b = fr(0, 0, if clip { 48 } else { 32 })?;
                    (
                        mesh::vector(&b)?,
                        mesh::vector(&b[16..])?,
                        if clip {
                            mesh::vector(&b[32..])?
                        } else {
                            [0.; 4]
                        },
                    )
                } else {
                    (
                        [0.; 4],
                        [0.; 4],
                        if clip {
                            mesh::vector(&fr(0, 0, 16)?)?
                        } else {
                            [0.; 4]
                        },
                    )
                };
                (
                    BoundVertex::Bitmap(v),
                    sh::FragUniforms {
                        add,
                        clip: rect,
                        outline,
                        lighting: None,
                        sdf: None,
                    },
                )
            }
            geo::FragmentOp::Particle(variant) => {
                let frame = vr(2, 272, 64)?;
                let v = particles::Transform::read(variant, &vs(0, 16)?, &vs(1, 64)?, &frame)?;
                // Legacy additive requires a real float4 tint. The mobile
                // shader has no fragment uniforms.
                let add = if variant == particles::Variant::Legacy {
                    mesh::vector(&fr(0, 0, 16)?)?
                } else {
                    [0.; 4]
                };
                (
                    BoundVertex::Particle(v),
                    sh::FragUniforms {
                        add,
                        clip: [0.; 4],
                        outline: [0.; 4],
                        lighting: None,
                        sdf: None,
                    },
                )
            }
            geo::FragmentOp::ShadowInstanced(has_base) => {
                if pass.color != 0
                    || !matches!(self.pipeline.depth, 250 | 252)
                    || self.pipeline.stencil != 0
                {
                    return None;
                }
                let glob = vs(0, 92)?;
                let info = vs(1, 8)?;
                let matrices = self.enc.v.get(&2)?;
                let mut transforms = Vec::new();
                for local in 0..self.primitive.instances {
                    let at = shadow::instance_offset(
                        &info,
                        self.primitive.base_instance,
                        local,
                        has_base,
                    )?;
                    transforms.push(shadow::Transform::read(
                        &glob,
                        &matrices.read(buffers, mem, at, 108)?,
                    )?);
                }
                (
                    BoundVertex::ShadowInstanced(transforms),
                    sh::FragUniforms {
                        add: [0.; 4],
                        clip: [0.; 4],
                        outline: [0.; 4],
                        lighting: None,
                        sdf: None,
                    },
                )
            }
            geo::FragmentOp::ShadowLegacy => {
                if pass.color != 0
                    || !matches!(self.pipeline.depth, 250 | 252)
                    || self.pipeline.stencil != 0
                {
                    return None;
                }
                let v = shadow::LegacyTransform::read(
                    &vs(0, 16)?,
                    &vs(1, 92)?,
                    &vs(2, 108)?,
                    &vs(3, 336)?,
                )?;
                (
                    BoundVertex::ShadowLegacy(v),
                    sh::FragUniforms {
                        add: [0.; 4],
                        clip: [0.; 4],
                        outline: [0.; 4],
                        lighting: None,
                        sdf: None,
                    },
                )
            }
            geo::FragmentOp::Shadow => {
                if pass.color != 0
                    || !matches!(self.pipeline.depth, 250 | 252)
                    || self.pipeline.stencil != 0
                {
                    return None;
                }
                let v = shadow::Transform::read(&vs(0, 92)?, &vs(1, 108)?)?;
                (
                    BoundVertex::Shadow(v),
                    sh::FragUniforms {
                        add: [0.; 4],
                        clip: [0.; 4],
                        outline: [0.; 4],
                        lighting: None,
                        sdf: None,
                    },
                )
            }
            geo::FragmentOp::SimpleLit => {
                let v = simple_lit::Transform::read(&vs(0, 64)?, &vs(1, 544)?, &vs(2, 16)?)?;
                let globals = fr(0, 0, 64)?;
                sampler.lod_bias += crate::metal::sprite_shader::bias(&globals)?;
                if !sampler.lod_bias.is_finite() {
                    return None;
                }
                let lighting = self
                    .enc
                    .f
                    .get(&1)
                    .and_then(|b| b.read(buffers, mem, 0, 2048));
                let draw = fr(2, 0, 224)?;
                let material = fr(3, 0, 88)?;
                let lighting =
                    simple_lit::Lighting::read(&globals, lighting.as_deref(), &draw, &material)?;
                (
                    BoundVertex::SimpleLit(v),
                    sh::FragUniforms {
                        add: [0.; 4],
                        clip: [0.; 4],
                        outline: [0.; 4],
                        lighting: Some(lighting),
                        sdf: None,
                    },
                )
            }
            geo::FragmentOp::Diffuse2d => {
                let v = diffuse_2d::Transform::read(&vs(0, 64)?, &vs(1, 64)?)?;
                sampler.lod_bias += crate::metal::sprite_shader::bias(&fr(0, 0, 8)?)?;
                if !sampler.lod_bias.is_finite() {
                    return None;
                }
                let add = mesh::vector(&fr(1, 16, 16)?)?;
                (
                    BoundVertex::Diffuse2d(v),
                    sh::FragUniforms {
                        add,
                        clip: [0.; 4],
                        outline: [0.; 4],
                        lighting: None,
                        sdf: None,
                    },
                )
            }
            geo::FragmentOp::Canvas(f) if self.pipeline.merged_canvas => (
                BoundVertex::MergedCanvas(canvas_merged::Uniforms::read(&vs(
                    0,
                    canvas_merged::BUFFER_SIZE,
                )?)?),
                canvas_merged::fragment_uniforms(&fr(0, 0, if f.mask { 32 } else { 8 })?, f.mask)?,
            ),
            geo::FragmentOp::Canvas(f) => (
                BoundVertex::Canvas(sh::VertexUniforms::read(
                    &vs(0, 56)?,
                    &vs(1, 112)?,
                    &vs(2, 64)?,
                    &vs(3, 336)?,
                )?),
                f.uniforms(&fr(0, 0, if f.mask { 32 } else { 16 })?)?,
            ),
            geo::FragmentOp::Splash => {
                let v = crate::metal::sprite_shader::SpriteUniforms::read(
                    &vs(0, 64)?,
                    &vs(1, 752)?,
                    &vs(2, 16)?,
                )?;
                sampler.lod_bias += crate::metal::sprite_shader::bias(&fr(0, 0, 8)?)?;
                if !sampler.lod_bias.is_finite() {
                    return None;
                }
                // The exact splash fragment does not read canvas uniforms.
                (
                    BoundVertex::Splash(v),
                    sh::FragUniforms {
                        add: [0.; 4],
                        clip: [0.; 4],
                        outline: [0.; 4],
                        lighting: None,
                        sdf: None,
                    },
                )
            }
        };
        let pr = self.primitive;
        if pr.count > 262144 || !matches!(pr.mode, 3 | 4) {
            return None;
        }
        trace.phase("index-type-offset-or-size");
        let raw = if let Some((id, off, t)) = pr.indices {
            let width = match t {
                0 => 2,
                1 => 4,
                _ => return None,
            };
            if off % width as u64 != 0 {
                return None;
            }
            Some((
                {
                    let bytes = (pr.count as usize).checked_mul(width)?;
                    let buf = Input::Buffer(id, off);
                    trace.observe(buf.read(buffers, mem, 0, bytes), "index-buffer", || {
                        Detail::Read {
                            slot: None,
                            offset: off,
                            bytes,
                            available: buffers.get(&id).map(|p| p.1),
                        }
                    })?
                },
                width,
            ))
        } else {
            None
        };
        let mut unique = HashMap::<u64, u32>::new();
        let mut vertices = Vec::new();
        let mut elements = Vec::new();
        let per = if pr.mode == 3 {
            pr.count / 3 * 3
        } else {
            pr.count
        };
        trace.phase("vertex-program-or-index-range");
        for local in 0..pr.instances {
            let instance = trace.observe(
                pr.base_instance.checked_add(local),
                "vertex-instance-overflow",
                || Detail::Vertex {
                    index: 0,
                    instance: pr.base_instance,
                    rule: "base-instance-plus-local-overflow",
                },
            )?;
            unique.clear();
            if local > 0 && pr.mode == 4 {
                elements.push(u32::MAX);
            }
            for i in 0..per as usize {
                let n = if let Some((data, w)) = &raw {
                    let b = &data[i * w..(i + 1) * w];
                    if *w == 2 {
                        u16::from_le_bytes(b.try_into().ok()?) as u64
                    } else {
                        u32::from_le_bytes(b.try_into().ok()?) as u64
                    }
                } else {
                    pr.start.checked_add(i as u64)?
                };
                // Indexed triangle strips can contain the fixed restart index.
                if let Some((_, w)) = &raw {
                    if pr.mode == 4
                        && n == if *w == 2 {
                            u16::MAX as u64
                        } else {
                            u32::MAX as u64
                        }
                    {
                        elements.push(u32::MAX);
                        continue;
                    }
                }
                let n = trace.observe(
                    n.checked_add_signed(pr.base),
                    "vertex-index-base-range",
                    || Detail::Index {
                        element: i,
                        index: n,
                        base: pr.base,
                    },
                )?;
                let index = if let Some(&v) = unique.get(&n) {
                    v
                } else {
                    let attrs = &self.pipeline.attrs;
                    let (a0, a1) = (attrs[0], attrs[1]);
                    let read = |attr: Attribute| {
                        let value = fetch(attr, n, instance, &self.enc.v, buffers, mem);
                        trace.observe(value, "vertex-attribute", || {
                            let bytes = attr_format(attr.format).map_or(0, |(b, c)| b * c);
                            let index = match attr.step {
                                0 => 0,
                                2 => instance.checked_div(attr.rate).unwrap_or(0),
                                _ => n,
                            };
                            Detail::Read {
                                slot: Some(attr.slot),
                                offset: index
                                    .saturating_mul(attr.stride)
                                    .saturating_add(attr.offset),
                                bytes,
                                available: self
                                    .enc
                                    .v
                                    .get(&attr.slot)
                                    .and_then(|b| input_extent(b, buffers)),
                            }
                        })
                    };
                    let vertex = match &vu {
                        BoundVertex::ClearColor => sh::Vertex {
                            pos: read(a0)?,
                            color: read(a1)?.map(sh::half),
                            uv: [0.; 2],
                            uv2: [0.; 2],
                            mask: [0.; 4],
                            aux: [0.; 6],
                            field: [0.; 4],
                            extra: 0.,
                        },
                        BoundVertex::Mesh(v) => v.shade(read(a0)?, read(a1)?),
                        BoundVertex::Diffuse2d(v) => v.shade(read(a0)?, read(a1)?),
                        BoundVertex::WorldGraph(v) => {
                            let tangent = read(attrs[2])?;
                            if !tangent.iter().all(|x| x.is_finite()) {
                                return None;
                            }
                            v.get(local as usize)?
                                .shade(read(a0)?, read(a1)?, read(attrs[3])?)?
                        }
                        BoundVertex::ShadowInstanced(v) => {
                            v.get(local as usize)?.shade(read(a0)?, read(a1)?)?
                        }
                        BoundVertex::ShadowLegacy(v) => v.shade(read(a0)?, read(a1)?)?,
                        BoundVertex::Shadow(v) => v.shade(read(a0)?, read(a1)?)?,
                        BoundVertex::Particle(v) => v.shade(read(a0)?, read(a1)?, read(attrs[2])?),
                        BoundVertex::TextCore(v) => {
                            v.shade(read(a0)?, read(a1)?, read(attrs[2])?, read(attrs[3])?)?
                        }
                        BoundVertex::Underlay(v) => {
                            v.shade(read(a0)?, read(a1)?, read(attrs[2])?, read(attrs[3])?)?
                        }
                        BoundVertex::MergedSdf(v) => {
                            let normal = read(a1)?;
                            let uv = read(attrs[3])?;
                            let style = read(attrs[4])?;
                            v.shade_raster_vertex(
                                read(a0)?,
                                [normal[0], normal[1], normal[2]],
                                read(attrs[2])?,
                                [uv[0], uv[1]],
                                [style[0], style[1]],
                            )?
                        }
                        BoundVertex::Distance(v) => v.shade(
                            read(a0)?,
                            read(a1)?,
                            read(attrs[2])?,
                            read(attrs[3])?,
                            read(attrs[4])?,
                        )?,
                        BoundVertex::Sdf(v) => {
                            v.shade(read(a0)?, read(a1)?, read(attrs[2])?, read(attrs[3])?)?
                        }
                        BoundVertex::Bitmap(v) => {
                            v.shade(read(a0)?, read(a1)?, read(attrs[2])?, read(attrs[3])?)?
                        }
                        BoundVertex::SimpleLit(v) => {
                            let pos = read(a0)?;
                            let normal = read(a1)?;
                            let uv = read(attrs[2])?;
                            trace.observe(
                                v.shade(pos, normal, uv),
                                "simple-lit-vertex-normal",
                                || Detail::Vertex {
                                    index: n,
                                    instance,
                                    rule: simple_lit::normal_failure_rule(normal),
                                },
                            )?
                        }
                        BoundVertex::MergedCanvas(v) => {
                            let uv = read(attrs[2])?;
                            v.shade(read(a0)?, read(a1)?, [uv[0], uv[1]])
                        }
                        BoundVertex::Canvas(v) => {
                            let uv = read(attrs[2])?;
                            v.shade(read(a0)?, read(a1)?, [uv[0], uv[1]])
                        }
                        BoundVertex::Splash(v) => {
                            let uv = read(a1)?;
                            v.shade(read(a0)?, read(attrs[2])?, [uv[0], uv[1]])
                        }
                    };
                    let v = u32::try_from(vertices.len()).ok()?;
                    vertices.push(vertex);
                    unique.insert(n, v);
                    v
                };
                elements.push(index);
            }
        }
        let triangles = if pr.mode == 3 {
            elements.truncate(elements.len() / 3 * 3);
            elements
        } else {
            let mut out = Vec::new();
            for run in elements.split(|&v| v == u32::MAX) {
                for (i, t) in run.windows(3).enumerate() {
                    if t[0] != t[1] && t[1] != t[2] && t[0] != t[2] {
                        if i % 2 == 0 {
                            out.extend_from_slice(t)
                        } else {
                            out.extend_from_slice(&[t[1], t[0], t[2]])
                        }
                    }
                }
            }
            out
        };
        if capture.is_none() && crate::metal::ui_probe::take(4, 8) {
            let inside = vertices
                .iter()
                .filter(|v| {
                    let [x, y, z, w] = v.pos;
                    w > 0. && x.abs() <= w && y.abs() <= w && z >= 0. && z <= w
                })
                .count();
            let alpha = vertices
                .iter()
                .fold([f32::INFINITY, f32::NEG_INFINITY], |a, v| {
                    [a[0].min(v.color[3]), a[1].max(v.color[3])]
                });
            eprintln!("[ui-trace] evaluated vertices={} vertices_in_clip={inside} alpha_minmax={alpha:?} triangles={} sampler={sampler:?} raster={:?}",vertices.len(),triangles.len()/3,self.enc.state);
        }
        trace.phase("texture-binding-or-alias");
        if let Some((captured, target)) = capture {
            trace.phase("gpu-cube-binding");
            let material = world_material.as_ref()?;
            if self.enc.src == 0 || [pass.color, pass.depth, pass.stencil].contains(&self.enc.src) {
                return None;
            }
            let generation = store.generation(self.enc.src)?;
            let (format, faces) = store.world_cube_mips(self.enc.src, self.sampler)?;
            let cube = geo::world_samples::Cube {
                format,
                faces: &faces,
            };
            trace.phase("gpu-shadow-binding");
            let shadow = if material.requires_shadow_map(&vertices) {
                let id = self.enc.src2;
                if id == 0 || [pass.color, pass.depth, pass.stencil].contains(&id) {
                    return None;
                }
                let map = store.world_depth_map(id)?;
                if !matches!(map.format, 252 | 260) {
                    return None;
                }
                let key = wineglass_graphics::metal_world_gpu::ShadowDepthKey {
                    texture_id: id,
                    generation: store.generation(id)?,
                    format: map.format,
                    size: [map.mip.width as u32, map.mip.height as u32],
                };
                Some((map, key))
            } else {
                None
            };
            let has_shadow = material.needs_shadow();
            let cookie_resource = |id: u64, sampler: geo::Sampler| -> Option<_> {
                if id == 0 || [pass.color, pass.depth, pass.stencil].contains(&id) {
                    return None;
                }
                let generation = store.generation(id)?;
                let (format, mips) = store.world_cookie_mips(id, sampler)?;
                if mips.len() != 1 {
                    return None;
                }
                Some((
                    crate::metal::gpu_batch::CookiePlane {
                        stamp: wineglass_graphics::metal_batch::SourceStamp { id, generation },
                        sampler,
                    },
                    format,
                    mips,
                ))
            };
            trace.phase("gpu-main-cookie-binding");
            let main_cookie = if material.needs_cookie() {
                Some(cookie_resource(
                    if has_shadow {
                        self.enc.src3
                    } else {
                        self.enc.src2
                    },
                    self.world_cookie_sampler?,
                )?)
            } else {
                None
            };
            trace.phase("gpu-atlas-cookie-binding");
            let atlas_cookie = if material.needs_atlas() {
                Some(cookie_resource(
                    if has_shadow {
                        self.enc.src4
                    } else {
                        self.enc.src3
                    },
                    geo::Sampler {
                        min: 1,
                        mag: 1,
                        ..Default::default()
                    },
                )?)
            } else {
                None
            };
            trace.phase("gpu-world-material-or-raster");
            let packet = material.gpu_world_packet(
                &vertices,
                &triangles,
                cube,
                self.sampler,
                shadow.map(|s| s.0),
                self.enc.state,
                fs,
                target.size.map(|v| v as usize),
                target.color,
                target.depth,
                if target.depth == 260 { 260 } else { 0 },
                main_cookie
                    .as_ref()
                    .map(|(key, f, mips)| (geo::Texture { format: *f, mips }, key.sampler)),
                atlas_cookie
                    .as_ref()
                    .map(|(_, f, mips)| geo::Texture { format: *f, mips }),
            )?;
            *captured = Some(crate::metal::gpu_batch::Candidate {
                cube: self.enc.src,
                generation,
                sampler: self.sampler,
                shadow: shadow.map(|s| s.1),
                packet,
                main_cookie: main_cookie.as_ref().map(|v| v.0),
                atlas_cookie: atlas_cookie.as_ref().map(|v| v.0),
            });
            return Some(());
        }
        if let Some(material) = world_material.as_ref() {
            return store.world_draw(
                self.enc.src,
                if material.needs_shadow() {
                    self.enc.src2
                } else {
                    0
                },
                if material.needs_shadow() {
                    self.enc.src3
                } else {
                    self.enc.src2
                },
                if material.needs_shadow() {
                    self.enc.src4
                } else {
                    self.enc.src3
                },
                self.sampler,
                self.world_cookie_sampler,
                if material.diffuse_map() {
                    if matches!(fs, geo::FragmentOp::WorldDiffuse(true)) {
                        self.enc.src5
                    } else {
                        self.enc.src3
                    }
                } else {
                    0
                },
                self.world_base_sampler,
                pass,
                self.enc.state,
                fs,
                &fu,
                material,
                &vertices,
                &triangles,
                trace,
            );
        }
        store.ui_draw(
            self.enc.src,
            self.sampler2.map(|s| (self.enc.src2, s)),
            self.sampler3.map(|s| (self.enc.src3, s)),
            pass,
            sampler,
            self.enc.state,
            fs,
            &fu,
            &vertices,
            &triangles,
            trace,
        )
    }
}
fn rejected_raster_state(e: &Encoder, depth_format: u64) -> Option<&'static str> {
    if e.unsupported {
        Some("unknown-encoder-setter-or-invalid-arguments")
    } else if let Err(why) = geo::validate_depth_bias(e.state.depth_bias, depth_format) {
        Some(why)
    } else if e.fill != 0 {
        Some("unmodeled-triangle-fill-mode")
    } else if e.depth_clip != 0 {
        Some("unmodeled-depth-clip-mode")
    } else if e.pass.is_none() {
        Some("unsupported-render-pass")
    } else {
        None
    }
}
fn rejected_primitive(p: &Primitive, instanced_shader: bool) -> Option<&'static str> {
    if !matches!(p.mode, 3 | 4) {
        Some("unsupported-primitive-topology")
    } else if p.instances == 0 || p.instances > 4096 {
        Some("instance-count-out-of-range")
    } else if p
        .count
        .checked_mul(p.instances)
        .map_or(true, |n| n > 262144)
    {
        Some("draw-vertex-index-budget")
    } else if p
        .base_instance
        .checked_add(p.instances - 1)
        .map_or(true, |n| n > u32::MAX as u64)
    {
        Some("base-instance-out-of-range")
    } else if !instanced_shader && (p.instances != 1 || p.base_instance != 0) {
        Some("shader-does-not-support-instancing")
    } else {
        None
    }
}
const EXT:&str="drawIndexedPrimitives:indexCount:indexType:indexBuffer:indexBufferOffset:instanceCount:baseVertex:baseInstance:";
pub(in crate::metal) fn extended(
    g: &mut FrameworkState,
    sel: &str,
    args: [u64; 8],
    sp: u64,
    mem: &GuestMemory,
) -> Option<StubOutcome> {
    if sel != EXT {
        return None;
    }
    let vals = mem
        .read_u64(sp)
        .ok()
        .zip(sp.checked_add(8).and_then(|a| mem.read_u64(a).ok()));
    send(g, sel, args, mem, vals)
}
pub(super) fn send(
    g: &mut FrameworkState,
    sel: &str,
    args: [u64; 8],
    mem: &GuestMemory,
    extra: Option<(u64, u64)>,
) -> Option<StubOutcome> {
    let [id, _, a, b, c, d, e, f] = args;
    let ret = |v| Some(StubOutcome::Return(v));
    if let Some(value) = descriptors::send(g, sel, args) {
        return ret(value);
    }
    let p = &mut g.metal.programs;
    if Some(id) == g.metal.device
        && matches!(
            sel,
            "newRenderPipelineStateWithDescriptor:error:"
                | "newRenderPipelineStateWithDescriptor:options:reflection:error:"
        )
    {
        let pd = p.descriptors.get(&a);
        let stages = pd.map(|x| x.functions.map(|id| p.functions.get(&id).map(|p| p.1)));
        let relevant = stages.is_some_and(|x| {
            x.into_iter()
                .flatten()
                .any(|stage| stage.ui_trace_bit() != 0)
        });
        let probe = relevant && crate::metal::ui_probe::take(1, 32);
        if probe {
            let prop = p.ui.props.pipe.get(&a).copied().unwrap_or_default();
            let colors = pd
                .and_then(|x| p.arrays.get(&x.colors))
                .map(|ar| ar.map(|id| p.attachments.get(&id).map(|s| s.format)));
            eprintln!("[ui-trace] PSO request desc={a:#x} stages={stages:?} color_formats={colors:?} desc_state={prop:?} attr_rows(format/offset/slot,step/rate/stride)={:?}",p.ui.props.probe_rows(prop.vd));
        }
        let d = pd?;
        let v = p.functions.get(&d.functions[0])?.1;
        let fs = p.functions.get(&d.functions[1])?.1;
        let shader = match (v, fs) {
            (Stage::WorldGraphDiffuseVertex, Stage::WorldGraphDiffuseFragment(cookies)) => {
                geo::FragmentOp::WorldDiffuse(cookies)
            }
            (Stage::WorldGraphDiffuseVertex, _) | (_, Stage::WorldGraphDiffuseFragment(_)) => {
                return ret(0)
            }
            (Stage::WorldGraphVertex, Stage::WorldGraphColor(cookies)) => {
                geo::FragmentOp::WorldColor {
                    cookies,
                    instance: None,
                    shadow: true,
                    color_mode: geo::GraphColorMode::Color,
                }
            }
            (Stage::WorldGraphInstancedVertex(Some(base)), Stage::WorldGraphColor(cookies)) => {
                geo::FragmentOp::WorldColor {
                    cookies,
                    instance: Some(base),
                    shadow: true,
                    color_mode: geo::GraphColorMode::Color,
                }
            }
            (
                Stage::WorldGraphVertex,
                Stage::WorldGraphSelfIllum {
                    shadow: true,
                    cookies,
                },
            ) => geo::FragmentOp::WorldColor {
                cookies,
                instance: None,
                shadow: true,
                color_mode: geo::GraphColorMode::SelfIllum,
            },
            (
                Stage::WorldGraphInstancedVertex(Some(base)),
                Stage::WorldGraphSelfIllum {
                    shadow: true,
                    cookies,
                },
            ) => geo::FragmentOp::WorldColor {
                cookies,
                instance: Some(base),
                shadow: true,
                color_mode: geo::GraphColorMode::SelfIllum,
            },
            (
                Stage::WorldGraphNoShadowVertex,
                Stage::WorldGraphSelfIllum {
                    shadow: false,
                    cookies,
                },
            ) => geo::FragmentOp::WorldColor {
                cookies,
                instance: None,
                shadow: false,
                color_mode: geo::GraphColorMode::SelfIllum,
            },
            (
                Stage::WorldGraphNoShadowInstancedVertex(Some(base)),
                Stage::WorldGraphSelfIllum {
                    shadow: false,
                    cookies,
                },
            ) => geo::FragmentOp::WorldColor {
                cookies,
                instance: Some(base),
                shadow: false,
                color_mode: geo::GraphColorMode::SelfIllum,
            },
            (Stage::WorldGraphNoShadowVertex, Stage::WorldGraphNoShadowColor(cookies)) => {
                geo::FragmentOp::WorldColor {
                    cookies,
                    instance: None,
                    shadow: false,
                    color_mode: geo::GraphColorMode::Color,
                }
            }
            (
                Stage::WorldGraphNoShadowInstancedVertex(Some(base)),
                Stage::WorldGraphNoShadowColor(cookies),
            ) => geo::FragmentOp::WorldColor {
                cookies,
                instance: Some(base),
                shadow: false,
                color_mode: geo::GraphColorMode::Color,
            },
            (
                Stage::WorldGraphVertex,
                Stage::WorldGraphLighting {
                    shadow: true,
                    cookies,
                    tinted_emission,
                },
            )
            | (
                Stage::WorldGraphNoShadowVertex,
                Stage::WorldGraphLighting {
                    shadow: false,
                    cookies,
                    tinted_emission,
                },
            ) => geo::FragmentOp::WorldColor {
                cookies,
                instance: None,
                shadow: matches!(v, Stage::WorldGraphVertex),
                color_mode: if tinted_emission {
                    geo::GraphColorMode::SelfIllumTint
                } else {
                    geo::GraphColorMode::Lighting
                },
            },
            (
                Stage::WorldGraphInstancedVertex(Some(base)),
                Stage::WorldGraphLighting {
                    shadow: true,
                    cookies,
                    tinted_emission,
                },
            )
            | (
                Stage::WorldGraphNoShadowInstancedVertex(Some(base)),
                Stage::WorldGraphLighting {
                    shadow: false,
                    cookies,
                    tinted_emission,
                },
            ) => geo::FragmentOp::WorldColor {
                cookies,
                instance: Some(base),
                shadow: matches!(v, Stage::WorldGraphInstancedVertex(_)),
                color_mode: if tinted_emission {
                    geo::GraphColorMode::SelfIllumTint
                } else {
                    geo::GraphColorMode::Lighting
                },
            },
            (Stage::WorldGraphNoShadowVertex | Stage::WorldGraphNoShadowInstancedVertex(_), _)
            | (
                _,
                Stage::WorldGraphSelfIllum { .. }
                | Stage::WorldGraphNoShadowColor(_)
                | Stage::WorldGraphLighting { .. },
            ) => return ret(0),
            (Stage::WorldGraphVertex | Stage::WorldGraphInstancedVertex(_), _)
            | (_, Stage::WorldGraphColor(_)) => return ret(0),
            (Stage::MergedSdfVertex(variant), Stage::MergedSdfFragment(f))
                if f.compatible(variant) =>
            {
                geo::FragmentOp::MergedSdf(f)
            }
            (Stage::MergedSdfVertex(_), _) | (_, Stage::MergedSdfFragment(_)) => return ret(0),
            (Stage::TextCoreVertex, Stage::TextCoreFragment) => geo::FragmentOp::TextCore,
            (Stage::TextCoreVertex, _) | (_, Stage::TextCoreFragment) => return ret(0),
            (Stage::UnderlayVertex, Stage::UnderlayFragment) => geo::FragmentOp::Underlay,
            (Stage::UnderlayVertex, _) | (_, Stage::UnderlayFragment) => return ret(0),
            (Stage::DistanceVertex, Stage::DistanceFragment(c)) => geo::FragmentOp::Distance(c),
            (Stage::DistanceVertex, _) | (_, Stage::DistanceFragment(_)) => return ret(0),
            (Stage::SdfVertex, Stage::SdfFragment(c)) => geo::FragmentOp::Sdf(c),
            (Stage::SdfVertex, _) | (_, Stage::SdfFragment(_)) => return ret(0),
            (Stage::BitmapVertex(v), Stage::BitmapFragment(f, c)) if v == f => {
                geo::FragmentOp::Bitmap(v, c)
            }
            (Stage::BitmapVertex(_), _) | (_, Stage::BitmapFragment(..)) => return ret(0),
            (Stage::ParticleVertex(v), Stage::ParticleFragment(f)) if v == f => {
                geo::FragmentOp::Particle(v)
            }
            (Stage::ParticleVertex(_), _) | (_, Stage::ParticleFragment(_)) => return ret(0),
            (
                Stage::ShadowVertex(shadow::Layout::GraphInstanced(Some(b))),
                Stage::ShadowFragment,
            ) => geo::FragmentOp::ShadowInstanced(b),
            (Stage::ShadowVertex(shadow::Layout::GraphInstanced(None)), _) => return ret(0),
            (Stage::ShadowVertex(shadow::Layout::Legacy), Stage::ShadowLegacyFragment) => {
                geo::FragmentOp::ShadowLegacy
            }
            (Stage::ShadowVertex(shadow::Layout::Legacy), _) | (_, Stage::ShadowLegacyFragment) => {
                return ret(0)
            }
            (Stage::ShadowVertex(_), Stage::ShadowFragment) => geo::FragmentOp::Shadow,
            (Stage::ShadowVertex(_), _) | (_, Stage::ShadowFragment) => return ret(0),
            (Stage::SimpleLitShadowVertex, Stage::SimpleLitShadowFragment) => {
                geo::FragmentOp::WorldSimpleLit(true)
            }
            (Stage::SimpleLitShadowVertex, _) | (_, Stage::SimpleLitShadowFragment) => {
                return ret(0)
            }
            (Stage::SimpleLitVertex, Stage::SimpleLitCookieFragment) => {
                geo::FragmentOp::WorldSimpleLit(false)
            }
            (_, Stage::SimpleLitCookieFragment) => return ret(0),
            (Stage::SimpleLitVertex, Stage::SimpleLitFragment) => geo::FragmentOp::SimpleLit,
            (Stage::SimpleLitVertex, _) | (_, Stage::SimpleLitFragment) => return ret(0),
            (Stage::Diffuse2dVertex, Stage::Diffuse2dFragment) => geo::FragmentOp::Diffuse2d,
            (Stage::Diffuse2dVertex, _) | (_, Stage::Diffuse2dFragment) => return ret(0),
            (Stage::LerpVertex, Stage::LerpFragment) => geo::FragmentOp::ColorLerp,
            (Stage::LerpVertex, _) | (_, Stage::LerpFragment) => return ret(0),
            (Stage::MeshVertex(layout), Stage::MeshFragment(op)) if layout.compatible(op) => {
                geo::FragmentOp::Mesh(layout, op)
            }
            (Stage::MeshVertex(_), _) | (_, Stage::MeshFragment(_)) => return ret(0),
            (Stage::ClearVertex, Stage::ClearFragment) => geo::FragmentOp::ClearColor,
            (Stage::ClearVertex, _) | (_, Stage::ClearFragment) => return ret(0),
            (Stage::UiVertex, Stage::UiFragment(f))
            | (Stage::MergedCanvasVertex, Stage::MergedCanvasFragment(f)) => {
                geo::FragmentOp::Canvas(f)
            }
            (Stage::SplashVertex, Stage::SplashFragment) => geo::FragmentOp::Splash,
            (Stage::UiVertex | Stage::MergedCanvasVertex | Stage::SplashVertex, _)
            | (_, Stage::UiFragment(_) | Stage::MergedCanvasFragment(_) | Stage::SplashFragment) => {
                return ret(0)
            }
            _ => return None,
        };
        let prop = p.ui.props.pipe.get(&a).copied().unwrap_or_default();
        let color_ids = if d.colors == 0 {
            &[0; 8]
        } else {
            p.arrays.get(&d.colors)?
        };
        let mut color = p
            .attachments
            .get(&color_ids[0])
            .copied()
            .unwrap_or_default();
        let depth_only = color.format == 0
            && !shader.textured()
            && matches!(prop.depth, 250 | 252)
            && prop.stencil == 0;
        if matches!(
            shader,
            geo::FragmentOp::Shadow
                | geo::FragmentOp::ShadowLegacy
                | geo::FragmentOp::ShadowInstanced(_)
        ) && !depth_only
        {
            return ret(0);
        }
        if depth_only {
            color.mask = 0;
            color.blend = false;
        }
        if (!depth_only && !matches!(color.format, 70 | 71 | 80 | 81 | 92))
            || color_ids[1..]
                .iter()
                .any(|id| p.attachments.get(id).is_some_and(|x| x.format != 0))
            || prop.samples != 1
            || prop.a2c
            || prop.a2one
            || !prop.raster
            || !matches!(prop.topology, 0 | 3)
            || prop.unsupported
            || (sel.contains("options:") && (b != 0 || c != 0))
        {
            if probe {
                let failures = [
                    (
                        !matches!(color.format, 70 | 71 | 80 | 81 | 92),
                        "color_format",
                    ),
                    (
                        color_ids[1..]
                            .iter()
                            .any(|id| p.attachments.get(id).is_some_and(|x| x.format != 0)),
                        "extra_color_targets",
                    ),
                    (prop.samples != 1, "sample_count"),
                    (prop.a2c, "alpha_to_coverage"),
                    (prop.a2one, "alpha_to_one"),
                    (!prop.raster, "rasterization_disabled"),
                    (!matches!(prop.topology, 0 | 3), "topology"),
                    (prop.unsupported, "unmodeled_descriptor_setter"),
                    (
                        sel.contains("options:") && (b != 0 || c != 0),
                        "reflection/options",
                    ),
                ]
                .into_iter()
                .filter_map(|(bad, reason)| bad.then_some(reason))
                .collect::<Vec<_>>();
                eprintln!("[ui-trace] PSO reject: {failures:?} color={color:?}");
            }
            return ret(0);
        }
        let Some(attrs) = (if matches!(shader, geo::FragmentOp::ColorLerp) {
            Some(Vec::new())
        } else if matches!(shader, geo::FragmentOp::ClearColor) {
            p.ui.props.attributes_selected(prop.vd, [0, 3])
        } else {
            p.ui.props.attributes(
                prop.vd,
                if matches!(
                    shader,
                    geo::FragmentOp::Distance(_) | geo::FragmentOp::MergedSdf(_)
                ) {
                    5
                } else if shader.two_textures()
                    || shader.world() && !matches!(shader, geo::FragmentOp::WorldSimpleLit(_))
                {
                    4
                } else if matches!(shader, geo::FragmentOp::Diffuse2d) || !shader.textured() {
                    2
                } else {
                    3
                },
            )
        }) else {
            if probe {
                eprintln!("[ui-trace] PSO reject: missing/incompatible attribute layout");
            }
            return ret(0);
        };
        let mut blend =
            p.ui.props
                .blends
                .get(&color_ids[0])
                .copied()
                .unwrap_or_default();
        blend.enabled = color.blend;
        let obj = g.objc.alloc_object("MTLRenderPipelineState");
        p.ui.psos.insert(
            obj,
            Pipeline {
                attrs,
                shader,
                merged_canvas: v == Stage::MergedCanvasVertex,
                color,
                blend,
                depth: prop.depth,
                stencil: prop.stencil,
            },
        );
        if probe {
            eprintln!(
                "[ui-trace] PSO accepted id={obj:#x} format={} attributes={:?} blend={blend:?}",
                color.format, p.ui.psos[&obj].attrs
            );
        }
        return ret(obj);
    }
    let enc = p.ui.enc.get_mut(&id)?;
    let mut observe = false;
    match sel {
        "setRenderPipelineState:" => {
            enc.pipeline = a;
            observe = true
        }
        "setVertexBytes:length:atIndex:" | "setFragmentBytes:length:atIndex:" => {
            let map = if sel.starts_with("setVertex") {
                &mut enc.v
            } else {
                &mut enc.f
            };
            map.remove(&c);
            if c < 31 && b > 0 && b <= 4096 {
                if let Ok(bytes) = mem.read_bytes(a, b as usize) {
                    map.insert(c, Input::Bytes(bytes.into()));
                }
            }
            observe = true
        }
        "setVertexBuffer:offset:atIndex:" | "setFragmentBuffer:offset:atIndex:" => {
            let map = if sel.starts_with("setVertex") {
                &mut enc.v
            } else {
                &mut enc.f
            };
            if c < 31 {
                map.remove(&c);
                if a != 0 {
                    map.insert(c, Input::Buffer(a, b));
                }
            }
            observe = true
        }
        "setVertexBufferOffset:atIndex:" | "setFragmentBufferOffset:atIndex:" => {
            let map = if sel.starts_with("setVertex") {
                &mut enc.v
            } else {
                &mut enc.f
            };
            match map.get_mut(&b) {
                Some(Input::Buffer(_, off)) => *off = a,
                _ => {
                    map.remove(&b);
                }
            }
            observe = true
        }
        "setVertexBuffers:offsets:withRange:" | "setFragmentBuffers:offsets:withRange:" => {
            let map = if sel.starts_with("setVertex") {
                &mut enc.v
            } else {
                &mut enc.f
            };
            if c <= 31 && d <= 31 - c {
                for i in 0..d {
                    map.remove(&(c + i));
                    let value = (|| {
                        let id = mem.read_u64(a.checked_add(i * 8)?).ok()?;
                        let off = mem.read_u64(b.checked_add(i * 8)?).ok()?;
                        (id != 0).then_some(Input::Buffer(id, off))
                    })();
                    if let Some(value) = value {
                        map.insert(c + i, value);
                    }
                }
            } else {
                enc.unsupported = true
            }
            observe = true
        }
        "setFragmentTexture:atIndex:" => {
            match b {
                0 => enc.src = a,
                1 => enc.src2 = a,
                2 => enc.src3 = a,
                3 => enc.src4 = a,
                4 => enc.src5 = a,
                _ => {}
            }
            observe = true
        }
        "setFragmentTextures:withRange:" => {
            for slot in 0..=4 {
                if slot >= b && slot - b < c {
                    let id = a
                        .checked_add((slot - b) * 8)
                        .and_then(|at| mem.read_u64(at).ok())
                        .unwrap_or(0);
                    if slot == 0 {
                        enc.src = id;
                    } else if slot == 1 {
                        enc.src2 = id;
                    } else if slot == 2 {
                        enc.src3 = id;
                    } else if slot == 3 {
                        enc.src4 = id;
                    } else {
                        enc.src5 = id;
                    }
                }
            }
            observe = true
        }
        "setFragmentSamplerState:atIndex:" => match b {
            0 => enc.sampler = a,
            1 => enc.sampler2 = a,
            2 => enc.sampler3 = a,
            _ => {}
        },
        "setFragmentSamplerStates:withRange:" => {
            for slot in 0..=2 {
                if slot >= b && slot - b < c {
                    let id = a
                        .checked_add((slot - b) * 8)
                        .and_then(|at| mem.read_u64(at).ok())
                        .unwrap_or(0);
                    if slot == 0 {
                        enc.sampler = id;
                    } else if slot == 1 {
                        enc.sampler2 = id;
                    } else {
                        enc.sampler3 = id;
                    }
                }
            }
        }
        "setDepthStencilState:" => enc.depth = a,
        "setStencilReferenceValue:" => enc.reference = [a as u32; 2],
        "setStencilFrontReferenceValue:backReferenceValue:" => enc.reference = [a as u32, b as u32],
        "setTriangleFillMode:" => enc.fill = a,
        "setCullMode:" => enc.state.cull = a,
        "setFrontFacingWinding:" => enc.state.winding = a,
        "setDepthClipMode:" => enc.depth_clip = a,
        "setViewport:" => {
            match mem.read_bytes(a, 48) {
                Ok(bytes) => {
                    enc.state.viewport = Some(std::array::from_fn(|i| {
                        f64::from_le_bytes(bytes[i * 8..i * 8 + 8].try_into().unwrap())
                    }))
                }
                Err(_) => enc.unsupported = true,
            }
            observe = true
        }
        "setScissorRect:" => {
            match mem.read_bytes(a, 32) {
                Ok(bytes) => {
                    enc.state.scissor = Some(std::array::from_fn(|i| {
                        u64::from_le_bytes(bytes[i * 8..i * 8 + 8].try_into().unwrap())
                    }))
                }
                Err(_) => enc.unsupported = true,
            }
            observe = true
        }
        s if s.starts_with("draw") => {
            if p.ui.psos.contains_key(&enc.pipeline) && crate::metal::ui_probe::take(3, 12) {
                eprintln!("[ui-trace] draw request selector={s} pso={:#x} bound_texture={:#x} sampler={:#x} modeled_sampler={} depth_state={:#x} pass={:?} vb_slots={:?} fb_slots={:?} unknown_state={} bias={:?} fill={} clip={}",enc.pipeline,enc.src,enc.sampler,p.ui.props.samplers.contains_key(&enc.sampler),enc.depth,enc.pass,enc.v.keys(),enc.f.keys(),enc.unsupported,enc.state.depth_bias,enc.fill,enc.depth_clip);
            }
            let pipeline = p.ui.psos.get(&enc.pipeline)?.clone();
            let mut reason = "draw-selector-or-extra-arguments";
            let make = (|| {
                if let Some(why) = rejected_raster_state(enc, pipeline.depth) {
                    reason = why;
                    return None;
                }
                let pr=match s{
                    "drawPrimitives:vertexStart:vertexCount:"=>Primitive{mode:a,start:b,count:c,indices:None,base:0,instances:1,base_instance:0},
                    "drawPrimitives:vertexStart:vertexCount:instanceCount:"=>Primitive{mode:a,start:b,count:c,indices:None,base:0,instances:d,base_instance:0},
                    "drawPrimitives:vertexStart:vertexCount:instanceCount:baseInstance:"=>Primitive{mode:a,start:b,count:c,indices:None,base:0,instances:d,base_instance:e},
                    "drawIndexedPrimitives:indexCount:indexType:indexBuffer:indexBufferOffset:"=>Primitive{mode:a,start:0,count:b,indices:Some((d,e,c)),base:0,instances:1,base_instance:0},
                    "drawIndexedPrimitives:indexCount:indexType:indexBuffer:indexBufferOffset:instanceCount:"=>Primitive{mode:a,start:0,count:b,indices:Some((d,e,c)),base:0,instances:f,base_instance:0},
                    EXT=>{let(base,instance)=extra?;Primitive{mode:a,start:0,count:b,indices:Some((d,e,c)),base:base as i64,instances:f,base_instance:instance}}
                    _=>return None,
                };
                if let Some(why) = rejected_primitive(
                    &pr,
                    matches!(
                        pipeline.shader,
                        geo::FragmentOp::ShadowInstanced(_)
                            | geo::FragmentOp::WorldColor {
                                instance: Some(_),
                                ..
                            }
                    ),
                ) {
                    reason = why;
                    return None;
                }
                reason = "primary-sampler-missing-or-unsupported";
                let sampler = if pipeline.shader.textured()
                    && !matches!(pipeline.shader, geo::FragmentOp::ColorLerp)
                {
                    p.ui.props
                        .samplers
                        .get(&if pipeline.shader.three_textures() {
                            enc.sampler3
                        } else {
                            enc.sampler
                        })?
                        .valid()?
                } else {
                    geo::Sampler::default()
                };
                reason = "second-sampler-missing-or-unsupported";
                let sampler2 = if pipeline.shader.two_textures() {
                    if enc.src2 == 0 {
                        reason = "second-source-texture-missing";
                        return None;
                    }
                    Some(
                        p.ui.props
                            .samplers
                            .get(&if pipeline.shader.three_textures() {
                                enc.sampler
                            } else {
                                enc.sampler2
                            })?
                            .valid()?,
                    )
                } else {
                    None
                };
                reason = "third-sampler-missing-or-unsupported";
                let sampler3 = if pipeline.shader.three_textures() {
                    if enc.src3 == 0 {
                        reason = "third-source-texture-missing";
                        return None;
                    }
                    Some(p.ui.props.samplers.get(&enc.sampler2)?.valid()?)
                } else {
                    None
                };
                let world_cookie_sampler = if matches!(
                    pipeline.shader,
                    geo::FragmentOp::WorldColor { cookies: true, .. }
                        | geo::FragmentOp::WorldSimpleLit(_)
                        | geo::FragmentOp::WorldDiffuse(true)
                ) {
                    p.ui.props
                        .samplers
                        .get(&enc.sampler2)
                        .and_then(|s| s.valid())
                } else {
                    None
                };
                let world_base_sampler =
                    if let geo::FragmentOp::WorldDiffuse(cookies) = pipeline.shader {
                        p.ui.props
                            .samplers
                            .get(&if cookies { enc.sampler3 } else { enc.sampler2 })
                            .and_then(|s| s.valid())
                    } else {
                        None
                    };
                reason = "unknown-depth-stencil-state";
                let depth = if enc.depth == 0 {
                    Depth::default()
                } else {
                    *p.ui.props.depths.get(&enc.depth)?
                };
                let mut bind = enc.clone();
                bind.state.depth_compare = depth.compare;
                bind.state.depth_write = depth.write;
                bind.state.front_stencil = depth.front;
                bind.state.back_stencil = depth.back;
                bind.state.front_stencil.reference = bind.reference[0];
                bind.state.back_stencil.reference = bind.reference[1];
                bind.state.write_mask = pipeline.color.mask;
                bind.state.blend = pipeline.blend;
                Some(Draw {
                    pipeline,
                    enc: bind,
                    sampler,
                    sampler2,
                    sampler3,
                    world_cookie_sampler,
                    world_base_sampler,
                    primitive: pr,
                })
            })();
            let cmd_id = *g.metal.encoders.get(&id)?;
            let cmd = g.metal.commands.get_mut(&cmd_id)?;
            let previous = cmd.status;
            if let Some(draw) = make.filter(|_| cmd.can_encode()) {
                if crate::metal::gpu_batch::enabled() {
                    cmd.work.push(Blit::GpuCanvas(id, draw));
                } else {
                    cmd.work.push(Blit::Canvas(draw));
                }
            } else {
                if previous > 1 {
                    reason = "draw-on-closed-command";
                }
                let first = cmd.fail(reason);
                if first {
                    let ps = &p.ui.psos[&enc.pipeline];
                    let shape = ps.color.format | (ps.depth << 16) | (ps.stencil << 32);
                    if crate::metal::ui_probe::failure("draw", reason, shape) {
                        let targets = enc.pass.map(|p| {
                            [p.color, p.depth, p.stencil].map(|t| (t, g.metal.textures.summary(t)))
                        });
                        eprintln!("[metal:first-draw-error] cmd={cmd_id:#x} enc={id:#x} previous_status={previous} reason={reason} selector={sel} pso={:#x} shader={:?} pso_color_depth_stencil={:?} actual_targets(id,width_height_format_has_pixels)={targets:?} state(unknown,bias,fill,clip)={:?} args(a,b,c,d,e,f)={:?} extra(baseVertex,baseInstance)={extra:?} depth_state={:#x} textures={:?} samplers={:?}",
                            enc.pipeline, ps.shader, (ps.color.format, ps.depth, ps.stencil),
                            (enc.unsupported, enc.state.depth_bias, enc.fill, enc.depth_clip), [a,b,c,d,e,f],
                            enc.depth, [enc.src,enc.src2,enc.src3], [enc.sampler,enc.sampler2,enc.sampler3]);
                    }
                }
                eprintln!("[metal] unsupported canvas draw state: {sel}")
            }
        }
        // Never unknowingly render an unmodeled resource, viewport array, tile, or sample state.
        s if s.starts_with("set") && s != "setLabel:" => {
            if crate::metal::ui_probe::take(7, 12) {
                eprintln!("[ui-trace] unmodeled encoder setter: {s}");
            }
            enc.unsupported = true;
            return None;
        }
        _ => return None,
    }
    // Only fall through when the legacy fullscreen handler also owns this
    // selector/slot. UI streams and uniforms at other indices are handled here.
    let shared = match sel {
        "setVertexBytes:length:atIndex:" => c == 0 && b >= 16,
        "setFragmentBytes:length:atIndex:" => c == 0 && b >= 4,
        "setVertexBuffer:offset:atIndex:" | "setFragmentBuffer:offset:atIndex:" => c == 0,
        "setVertexBufferOffset:atIndex:" | "setFragmentBufferOffset:atIndex:" => b == 0,
        _ => true,
    };
    if observe && shared {
        None
    } else {
        ret(0)
    }
}
pub(in crate::metal) fn fp(
    g: &mut FrameworkState,
    sel: &str,
    args: [u64; 8],
    fp: [u64; 8],
) -> Option<StubOutcome> {
    let id = args[0];
    let one = |i: usize| f32::from_bits(fp[i] as u32);
    if g.objc.object_class(id) == Some("MTLSamplerDescriptor")
        && matches!(sel, "setLodMinClamp:" | "setLodMaxClamp:")
    {
        let s = g
            .metal
            .programs
            .ui
            .props
            .sampler_desc
            .entry(id)
            .or_default();
        if sel == "setLodMinClamp:" {
            s.value.lod_min = one(0)
        } else {
            s.value.lod_max = one(0)
        }
    } else {
        let enc = g.metal.programs.ui.enc.get_mut(&id)?;
        match sel {
            "setDepthBias:slopeScale:clamp:" => enc.state.depth_bias = std::array::from_fn(one),
            "setBlendColorRed:green:blue:alpha:" => {
                enc.state.blend_color = std::array::from_fn(one)
            }
            _ => return None,
        }
    }
    Some(StubOutcome::Return(0))
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod reject_tests {
    use super::*;
    #[test]
    fn depth_bias_encoder_snapshots_dynamic_fp_arguments_and_checks_attachment() {
        let mut g = FrameworkState::new();
        let enc = g.objc.alloc_object("MTLRenderCommandEncoder");
        g.metal.programs.ui.begin(
            enc,
            Some(UiPass {
                depth: 19,
                ..Default::default()
            }),
        );
        let mut args = [0; 8];
        args[0] = enc;
        let mut fp_args = [0; 8];
        fp_args[0] = (-1.0f32).to_bits() as u64;
        fp_args[1] = (-2.5f32).to_bits() as u64;
        assert!(fp(&mut g, "setDepthBias:slopeScale:clamp:", args, fp_args).is_some());
        let saved = g.metal.programs.ui.enc[&enc].clone();
        assert_eq!(rejected_raster_state(&saved, 252), None);
        assert_eq!(
            rejected_raster_state(&saved, 70),
            Some("depth-bias-needs-supported-depth-target")
        );
        assert!(fp(&mut g, "setDepthBias:slopeScale:clamp:", args, [0; 8]).is_some());
        assert_eq!(saved.state.depth_bias, [-1., -2.5, 0.]);
        assert_eq!(g.metal.programs.ui.enc[&enc].state.depth_bias, [0.; 3]);
        let mut e = Encoder::default();
        assert_eq!(
            rejected_raster_state(&e, 0),
            Some("unsupported-render-pass")
        );
        e.state.depth_bias = [0., f32::NAN, 0.];
        assert_eq!(
            rejected_raster_state(&e, 252),
            Some("non-finite-depth-bias")
        );
    }
    #[test]
    fn instance_rejection_is_distinct_from_topology_and_budget() {
        let mut p = Primitive {
            mode: 3,
            start: 0,
            count: 3,
            indices: None,
            base: 0,
            instances: 2,
            base_instance: 0,
        };
        assert_eq!(
            rejected_primitive(&p, false),
            Some("shader-does-not-support-instancing")
        );
        assert_eq!(rejected_primitive(&p, true), None);
        p.count = u64::MAX;
        assert_eq!(
            rejected_primitive(&p, true),
            Some("draw-vertex-index-budget")
        );
        p.mode = 0;
        assert_eq!(
            rejected_primitive(&p, true),
            Some("unsupported-primitive-topology")
        );
    }
}
