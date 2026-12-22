//! Metal resource and descriptor snapshots for the software canvas pipeline.
//! Inline bytes are captured at encoding; buffer contents and texture planes are
//! read at execution, after prior blits in the same command buffer.
use super::{mesh, ColorState, Stage};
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
    sampler: u64,
    depth: u64,
    v: HashMap<u64, Input>,
    f: HashMap<u64, Input>,
    state: geo::Raster,
    reference: [u32; 2],
    bias: [f32; 3],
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
}
#[derive(Clone)]
pub(in crate::metal) struct Draw {
    pipeline: Pipeline,
    enc: Encoder,
    sampler: geo::Sampler,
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
    streams: &HashMap<u64, Input>,
    buffers: &HashMap<u64, (u64, u64)>,
    mem: &GuestMemory,
) -> Option<[f32; 4]> {
    let (bpp, n) = attr_format(attr.format)?;
    let element = match attr.step {
        0 | 2 => 0,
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
        let ok = self.execute_checked(store, buffers, mem).is_some();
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
    fn execute_checked(
        &self,
        store: &mut Store,
        buffers: &HashMap<u64, (u64, u64)>,
        mem: &GuestMemory,
    ) -> Option<()> {
        let pass = self.enc.pass?;
        if store.format(pass.color).unwrap_or(0) != self.pipeline.color.format
            || store.format(pass.depth).unwrap_or(0) != self.pipeline.depth
            || store.format(pass.stencil).unwrap_or(0) != self.pipeline.stencil
        {
            return None;
        }
        let vs = |slot, n| self.enc.v.get(&slot)?.read(buffers, mem, 0, n);
        // Uniform layouts and stage_in slots differ between canvas and splash.
        // Keep these as distinct compiled vertex/fragment programs; the sampler's
        // dynamic mip bias belongs to this draw, never to the shared descriptor.
        enum BoundVertex {
            Mesh(mesh::Transform),
            Canvas(sh::VertexUniforms),
            Splash(crate::metal::sprite_shader::SpriteUniforms),
        }
        let fs = self.pipeline.shader;
        let mut sampler = self.sampler;
        let f0 = self.enc.f.get(&0);
        let (vu, fu) = match fs {
            geo::FragmentOp::ColorLerp => {
                // This pass generates a triangle from vertex IDs and uses integer texture reads.
                let pr = self.primitive;
                if pr.mode != 3 || pr.count != 3 || pr.start != 0 || pr.indices.is_some() {
                    return None;
                }
                let flip = f32::from_le_bytes(
                    self.enc
                        .v
                        .get(&0)?
                        .read(buffers, mem, 160, 4)?
                        .as_slice()
                        .try_into()
                        .ok()?,
                );
                let screen = f0?.read(buffers, mem, 0, 8)?;
                let mat = self.enc.f.get(&1)?.read(buffers, mem, 0, 20)?;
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
                });
                return store.ui_draw(
                    self.enc.src,
                    pass,
                    sampler,
                    self.enc.state,
                    fs,
                    &sh::FragUniforms { add, clip },
                    &vertices,
                    &[0, 1, 2],
                );
            }
            geo::FragmentOp::Mesh(layout, op) => {
                let (object, camera, offset) = layout.slots();
                let matrix = |slot, start| self.enc.v.get(&slot)?.read(buffers, mem, start, 64);
                let transform =
                    mesh::Transform::read(layout, &matrix(object, 0)?, &matrix(camera, offset)?)?;
                let add = if let Some(start) = op.offset() {
                    mesh::vector(&f0?.read(buffers, mem, start, 16)?)?
                } else {
                    [0.; 4]
                };
                (
                    BoundVertex::Mesh(transform),
                    sh::FragUniforms { add, clip: [0.; 4] },
                )
            }
            geo::FragmentOp::Canvas(f) => (
                BoundVertex::Canvas(sh::VertexUniforms::read(
                    &vs(0, 56)?,
                    &vs(1, 112)?,
                    &vs(2, 64)?,
                    &vs(3, 336)?,
                )?),
                f.uniforms(&f0?.read(buffers, mem, 0, if f.mask { 32 } else { 16 })?)?,
            ),
            geo::FragmentOp::Splash => {
                let v = crate::metal::sprite_shader::SpriteUniforms::read(
                    &vs(0, 64)?,
                    &vs(1, 752)?,
                    &vs(2, 16)?,
                )?;
                sampler.lod_bias +=
                    crate::metal::sprite_shader::bias(&f0?.read(buffers, mem, 0, 8)?)?;
                if !sampler.lod_bias.is_finite() {
                    return None;
                }
                // The exact splash fragment does not read canvas uniforms.
                (
                    BoundVertex::Splash(v),
                    sh::FragUniforms {
                        add: [0.; 4],
                        clip: [0.; 4],
                    },
                )
            }
        };
        let pr = self.primitive;
        if pr.count > 262144 || !matches!(pr.mode, 3 | 4) {
            return None;
        }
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
                Input::Buffer(id, off).read(
                    buffers,
                    mem,
                    0,
                    (pr.count as usize).checked_mul(width)?,
                )?,
                width,
            ))
        } else {
            None
        };
        let mut unique = HashMap::<u64, u32>::new();
        let mut vertices = Vec::new();
        let mut elements = Vec::new();
        for i in 0..pr.count as usize {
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
            let n = n.checked_add_signed(pr.base)?;
            let index = if let Some(&v) = unique.get(&n) {
                v
            } else {
                let attrs = &self.pipeline.attrs;
                let (a0, a1) = (attrs[0], attrs[1]);
                let read = |attr| fetch(attr, n, &self.enc.v, buffers, mem);
                let vertex = match &vu {
                    BoundVertex::Mesh(v) => v.shade(read(a0)?, read(a1)?),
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
        if crate::metal::ui_probe::take(4, 8) {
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
        store.ui_draw(
            self.enc.src,
            pass,
            sampler,
            self.enc.state,
            fs,
            &fu,
            &vertices,
            &triangles,
        )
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
            (Stage::LerpVertex, Stage::LerpFragment) => geo::FragmentOp::ColorLerp,
            (Stage::LerpVertex, _) | (_, Stage::LerpFragment) => return ret(0),
            (Stage::MeshVertex(layout), Stage::MeshFragment(op)) if layout.compatible(op) => {
                geo::FragmentOp::Mesh(layout, op)
            }
            (Stage::MeshVertex(_), _) | (_, Stage::MeshFragment(_)) => return ret(0),
            (Stage::UiVertex, Stage::UiFragment(f)) => geo::FragmentOp::Canvas(f),
            (Stage::SplashVertex, Stage::SplashFragment) => geo::FragmentOp::Splash,
            (Stage::UiVertex | Stage::SplashVertex, _)
            | (_, Stage::UiFragment(_) | Stage::SplashFragment) => return ret(0),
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
        } else {
            p.ui.props
                .attributes(prop.vd, if shader.textured() { 3 } else { 2 })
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
            if b == 0 {
                enc.src = a
            }
            observe = true
        }
        "setFragmentTextures:withRange:" => {
            if b == 0 && c != 0 {
                enc.src = mem.read_u64(a).unwrap_or(0)
            }
            observe = true
        }
        "setFragmentSamplerState:atIndex:" => {
            if b == 0 {
                enc.sampler = a
            }
        }
        "setFragmentSamplerStates:withRange:" => {
            if b == 0 && c != 0 {
                enc.sampler = mem.read_u64(a).unwrap_or(0)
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
                eprintln!("[ui-trace] draw request selector={s} pso={:#x} bound_texture={:#x} sampler={:#x} modeled_sampler={} depth_state={:#x} pass={:?} vb_slots={:?} fb_slots={:?} unknown_state={} bias={:?} fill={} clip={}",enc.pipeline,enc.src,enc.sampler,p.ui.props.samplers.contains_key(&enc.sampler),enc.depth,enc.pass,enc.v.keys(),enc.f.keys(),enc.unsupported,enc.bias,enc.fill,enc.depth_clip);
            }
            let pipeline = p.ui.psos.get(&enc.pipeline)?.clone();
            let make = (|| {
                if enc.unsupported
                    || enc.bias != [0.; 3]
                    || enc.fill != 0
                    || enc.depth_clip != 0
                    || enc.pass.is_none()
                {
                    return None;
                }
                let pr=match s{
                    "drawPrimitives:vertexStart:vertexCount:"=>Primitive{mode:a,start:b,count:c,indices:None,base:0},
                    "drawPrimitives:vertexStart:vertexCount:instanceCount:" if d==1=>Primitive{mode:a,start:b,count:c,indices:None,base:0},
                    "drawPrimitives:vertexStart:vertexCount:instanceCount:baseInstance:" if d==1&&e==0=>Primitive{mode:a,start:b,count:c,indices:None,base:0},
                    "drawIndexedPrimitives:indexCount:indexType:indexBuffer:indexBufferOffset:"=>Primitive{mode:a,start:0,count:b,indices:Some((d,e,c)),base:0},
                    "drawIndexedPrimitives:indexCount:indexType:indexBuffer:indexBufferOffset:instanceCount:" if f==1=>Primitive{mode:a,start:0,count:b,indices:Some((d,e,c)),base:0},
                    EXT if f==1=>{let(base,instance)=extra?;if instance!=0{return None}Primitive{mode:a,start:0,count:b,indices:Some((d,e,c)),base:base as i64}}
                    _=>return None,
                };
                if !matches!(pr.mode, 3 | 4) || pr.count > 262144 {
                    return None;
                }
                let sampler = if pipeline.shader.textured()
                    && !matches!(pipeline.shader, geo::FragmentOp::ColorLerp)
                {
                    p.ui.props.samplers.get(&enc.sampler)?.valid()?
                } else {
                    geo::Sampler::default()
                };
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
                    primitive: pr,
                })
            })();
            let cmd = g.metal.commands.get_mut(g.metal.encoders.get(&id)?)?;
            if let Some(draw) = make.filter(|_| cmd.status <= 1) {
                cmd.work.push(Blit::Canvas(draw))
            } else {
                cmd.status = 5;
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
            "setDepthBias:slopeScale:clamp:" => enc.bias = std::array::from_fn(one),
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
