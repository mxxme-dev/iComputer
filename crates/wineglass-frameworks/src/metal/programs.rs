//! Software pipeline for simple fullscreen, single-texture Metal passes.
//! Unknown shader programs must never be treated as successful draws.
use super::{FrameworkState, GuestMemory, HashMap, StubOutcome};

#[derive(Clone, Debug, Default)]
pub(super) struct Programs {
    libraries: HashMap<u64, (String, Stage)>,
    functions: HashMap<u64, (String, Stage)>,
    descriptors: HashMap<u64, PipelineDesc>,
    arrays: HashMap<u64, [u64; 8]>,
    ui: ui_bridge::Catalog,
    attachments: HashMap<u64, ColorState>,
    pipelines: HashMap<u64, (usize, bool, BlitSampler, ColorState)>,
    encoders: HashMap<u64, Bindings>,
    rejected_trace: RejectedTrace,
    ui_remaps: HashMap<u64, u32>,
    base_instance_constants: HashMap<u64, bool>,
    ui_attribute_arrays: [u64; 32],
    ui_attribute_indices: HashMap<u64, usize>,
    ui_trace_seen: u128,
}

/// Optional local diagnostics. Only rejected programs are captured; this never turns
/// a failed compilation into a pipeline, and does not send source anywhere.
#[derive(Clone, Debug, Default)]
struct RejectedTrace {
    seen: std::collections::HashSet<(u64, usize)>,
    source_bytes: usize,
}

impl RejectedTrace {
    const MAX_ENTRIES: usize = 128;
    const MAX_EACH: usize = 512 * 1024;
    const MAX_TOTAL: usize = 8 * 1024 * 1024;

    fn select(&mut self, source: &str) -> Option<(u64, bool)> {
        use std::hash::{Hash, Hasher};
        if self.seen.len() >= Self::MAX_ENTRIES {
            return None;
        }
        let mut h = std::collections::hash_map::DefaultHasher::new();
        source.hash(&mut h);
        let id = h.finish();
        let size = source.len();
        if !self.seen.insert((id, size)) {
            return None;
        }
        let complete =
            size != 0 && size <= Self::MAX_EACH && size <= Self::MAX_TOTAL - self.source_bytes;
        if complete {
            self.source_bytes += size;
        }
        Some((id, complete))
    }

    fn print(&mut self, source: Option<&str>) {
        let src = source.unwrap_or("");
        let Some((id, complete)) = self.select(src) else {
            return;
        };
        let size = src.len();
        if complete {
            eprintln!("[wineglass:msl-rejected] id={id:016x} bytes={size} complete=true\n{src}\n[wineglass:msl-end] id={id:016x}");
        } else {
            eprintln!("[wineglass:msl-rejected] id={id:016x} bytes={size} complete=false (source unavailable or capture limit reached)");
        }
    }
}

#[cfg(test)]
#[test]
fn rejected_msl_trace_is_deduplicated_and_bounded() {
    let mut trace = RejectedTrace::default();
    assert!(trace.select("unhandled shader").unwrap().1);
    assert!(trace.select("unhandled shader").is_none());
    assert_eq!(trace.source_bytes, "unhandled shader".len());
    assert!(
        !trace
            .select(&"x".repeat(RejectedTrace::MAX_EACH + 1))
            .unwrap()
            .1
    );
    assert!(!trace.select("").unwrap().1);
    trace.source_bytes = RejectedTrace::MAX_TOTAL;
    assert!(!trace.select("later").unwrap().1);
    for i in 0..RejectedTrace::MAX_ENTRIES {
        trace.select(&format!("shader{i}"));
    }
    assert_eq!(trace.seen.len(), RejectedTrace::MAX_ENTRIES);
    assert!(trace.select("too many").is_none());
}

#[derive(Clone, Copy, Debug, Default)]
struct PipelineDesc {
    functions: [u64; 2],
    colors: u64,
}

#[derive(Clone, Copy, Debug)]
struct ColorState {
    format: u64,
    mask: u8,
    blend: bool,
}
impl Default for ColorState {
    fn default() -> Self {
        Self {
            format: 0,
            mask: 15,
            blend: false,
        }
    }
}
#[derive(Clone, Copy, Debug, PartialEq)]
enum Stage {
    Vertex,
    Fragment(usize, bool, BlitSampler),
    UiVertex,
    MergedCanvasVertex,
    MergedSdfVertex(sdf_merged::Variant),
    MergedSdfFragment(sdf_merged::Fragment),
    MergedCanvasFragment(super::ui_shader::Fragment),
    UiFragment(super::ui_shader::Fragment),
    SplashVertex,
    SplashFragment,
    ClearLibrary,
    ClearVertex,
    ClearFragment,
    LerpVertex,
    LerpFragment,
    MeshVertex(mesh::Layout),
    MeshFragment(mesh::Color),
    Diffuse2dVertex,
    Diffuse2dFragment,
    SimpleLitVertex,
    SimpleLitShadowVertex,
    SimpleLitShadowFragment,
    SimpleLitCookieFragment,
    SimpleLitFragment,
    ShadowVertex(shadow::Layout),
    ShadowFragment,
    ShadowLegacyFragment,
    ParticleVertex(particles::Variant),
    ParticleFragment(particles::Variant),
    WorldGraphVertex,
    WorldGraphDiffuseVertex,
    WorldGraphDiffuseFragment(bool),
    WorldGraphNoShadowVertex,
    WorldGraphNoShadowInstancedVertex(Option<bool>),
    WorldGraphSelfIllum {
        shadow: bool,
        cookies: bool,
    },
    WorldGraphInstancedVertex(Option<bool>),
    WorldGraphColor(bool),
    WorldGraphNoShadowColor(bool),
    WorldGraphLighting {
        shadow: bool,
        cookies: bool,
        tinted_emission: bool,
    },
    TextCoreVertex,
    TextCoreFragment,
    UnderlayVertex,
    UnderlayFragment,
    DistanceVertex,
    DistanceFragment(bool),
    SdfVertex,
    SdfFragment(bool),
    BitmapVertex(bitmap::Variant),
    BitmapFragment(bitmap::Variant, bool),
}
pub(super) mod bitmap;
pub(super) mod canvas_merged;
pub(super) mod diffuse_2d;
pub(super) mod mesh;
pub(super) mod particles;
pub(super) mod sdf;
pub(super) mod sdf_merged;
pub(super) mod shadow;
pub(super) mod simple_lit;
pub(super) mod world_graph;
impl Stage {
    fn is_vertex(self) -> bool {
        matches!(
            self,
            Self::LerpVertex
                | Self::Vertex
                | Self::UiVertex
                | Self::MergedCanvasVertex
                | Self::MergedSdfVertex(_)
                | Self::SplashVertex
                | Self::ClearVertex
                | Self::MeshVertex(_)
                | Self::Diffuse2dVertex
                | Self::SimpleLitVertex
                | Self::SimpleLitShadowVertex
                | Self::ShadowVertex(_)
                | Self::ParticleVertex(_)
                | Self::BitmapVertex(_)
                | Self::SdfVertex
                | Self::DistanceVertex
                | Self::UnderlayVertex
                | Self::TextCoreVertex
                | Self::WorldGraphVertex
                | Self::WorldGraphInstancedVertex(_)
                | Self::WorldGraphDiffuseVertex
                | Self::WorldGraphNoShadowVertex
                | Self::WorldGraphNoShadowInstancedVertex(_)
        )
    }
    fn ui_trace_bit(self) -> u128 {
        match self {
            Self::LerpVertex => 1 << 13,
            Self::LerpFragment => 1 << 14,
            Self::MeshVertex(_) => 1 << 11,
            Self::MeshFragment(_) => 1 << 12,
            Self::Diffuse2dVertex => 1 << 15,
            Self::Diffuse2dFragment => 1 << 16,
            Self::SimpleLitShadowVertex => 1 << 55,
            Self::SimpleLitShadowFragment => 1 << 56,
            Self::SimpleLitCookieFragment => 1 << 70,
            Self::SimpleLitVertex => 1 << 17,
            Self::SimpleLitFragment => 1 << 18,
            Self::ShadowVertex(shadow::Layout::GraphInstanced(_)) => 1 << 42,
            Self::ShadowVertex(shadow::Layout::Graph) => 1 << 19,
            Self::ShadowVertex(shadow::Layout::Urp) => 1 << 20,
            Self::ShadowVertex(shadow::Layout::Legacy) => 1 << 47,
            Self::ShadowLegacyFragment => 1 << 48,
            Self::ShadowFragment => 1 << 21,
            Self::ParticleVertex(particles::Variant::Mobile) => 1 << 22,
            Self::ParticleFragment(particles::Variant::Mobile) => 1 << 23,
            Self::ParticleVertex(particles::Variant::Legacy) => 1 << 24,
            Self::ParticleFragment(particles::Variant::Legacy) => 1 << 25,
            Self::WorldGraphDiffuseVertex => 1 << 57,
            Self::WorldGraphDiffuseFragment(false) => 1 << 58,
            Self::WorldGraphDiffuseFragment(true) => 1 << 59,
            Self::WorldGraphNoShadowVertex => 1 << 49,
            Self::WorldGraphNoShadowInstancedVertex(_) => 1 << 50,
            Self::WorldGraphSelfIllum { shadow, cookies } => {
                1 << (51 + 2 * shadow as u64 + cookies as u64)
            }
            Self::WorldGraphVertex => 1 << 43,
            Self::WorldGraphInstancedVertex(_) => 1 << 44,
            Self::WorldGraphColor(false) => 1 << 45,
            Self::WorldGraphColor(true) => 1 << 46,
            Self::WorldGraphNoShadowColor(false) => 1 << 60,
            Self::WorldGraphNoShadowColor(true) => 1 << 61,
            Self::WorldGraphLighting {
                shadow,
                cookies,
                tinted_emission,
            } => 1 << (62 + 4 * tinted_emission as u64 + 2 * shadow as u64 + cookies as u64),
            Self::TextCoreVertex => 1 << 40,
            Self::TextCoreFragment => 1 << 41,
            Self::UnderlayVertex => 1 << 38,
            Self::UnderlayFragment => 1 << 39,
            Self::DistanceVertex => 1 << 35,
            Self::DistanceFragment(false) => 1 << 36,
            Self::DistanceFragment(true) => 1 << 37,
            Self::SdfVertex => 1 << 32,
            Self::SdfFragment(false) => 1 << 33,
            Self::SdfFragment(true) => 1 << 34,
            Self::BitmapVertex(bitmap::Variant::Regular) => 1 << 26,
            Self::BitmapVertex(bitmap::Variant::Custom) => 1 << 27,
            Self::BitmapFragment(bitmap::Variant::Regular, false) => 1 << 28,
            Self::BitmapFragment(bitmap::Variant::Regular, true) => 1 << 29,
            Self::BitmapFragment(bitmap::Variant::Custom, false) => 1 << 30,
            Self::BitmapFragment(bitmap::Variant::Custom, true) => 1 << 31,
            Self::UiVertex => 1,
            Self::SplashVertex => 1 << 9,
            Self::SplashFragment => 1 << 10,
            Self::ClearLibrary => 1 << 71,
            Self::ClearVertex => 1 << 72,
            Self::ClearFragment => 1 << 73,
            Self::UiFragment(f) | Self::MergedCanvasFragment(f) => {
                1 << (1 + 4 * (f.premultiply as u16) + 2 * (f.mask as u16) + f.cutout as u16)
            }
            _ => 0,
        }
    }
}
#[derive(Clone, Copy, Debug)]
pub(super) enum Uniform<const N: usize> {
    Bytes([f32; N]),
    Buffer(u64, u64),
}
impl<const N: usize> Uniform<N> {
    fn bytes(mem: &GuestMemory, addr: u64) -> Option<[f32; N]> {
        let bytes = mem.read_bytes(addr, N * 4).ok()?;
        Some(std::array::from_fn(|i| {
            f32::from_le_bytes(bytes[i * 4..i * 4 + 4].try_into().unwrap())
        }))
    }
    fn value(self, buffers: &HashMap<u64, (u64, u64)>, mem: &GuestMemory) -> Option<[f32; N]> {
        match self {
            Self::Bytes(values) => Some(values),
            Self::Buffer(id, offset) => {
                let &(base, len) = buffers.get(&id)?;
                if offset.checked_add((N * 4) as u64)? > len {
                    return None;
                }
                Self::bytes(mem, base.checked_add(offset)?)
            }
        }
    }
    fn offset(&mut self, value: u64) -> Option<()> {
        if let Self::Buffer(_, offset) = self {
            *offset = value;
            Some(())
        } else {
            None
        }
    }
}
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct BlitSampler {
    pub(super) linear: bool,
    pub(super) mip_nearest: bool,
}

impl BlitSampler {
    // MSL constexpr samplers default to nearest spatial filtering, no mip filtering,
    // normalized coordinates, and clamp-to-edge. Inspect the sampler used by this
    // sample operation, not other declarations in the same shader.
    fn from_compact(source: &str) -> Option<Self> {
        let name = source
            .split_once("_BlitTexture.sample(")?
            .1
            .split_once(',')?
            .0;
        if name.is_empty() || !name.bytes().all(|c| c == b'_' || c.is_ascii_alphanumeric()) {
            return None;
        }
        let declaration = format!("constexprsampler{name}(");
        let args = source
            .split_once(declaration.as_str())?
            .1
            .split_once(");")?
            .0;
        let mut filter = None;
        let mut mip = None;
        for arg in args.split(',') {
            match arg {
                "filter::linear" | "filter::nearest" if filter.is_none() => {
                    filter = Some(arg == "filter::linear");
                }
                "mip_filter::nearest" | "mip_filter::none" if mip.is_none() => {
                    mip = Some(arg == "mip_filter::nearest");
                }
                "coord::normalized" | "address::clamp_to_edge" => {}
                _ => return None,
            }
        }
        Some(Self {
            linear: filter.unwrap_or(false),
            mip_nearest: mip.unwrap_or(false),
        })
    }
}

#[derive(Clone, Copy, Debug)]
pub(super) struct Raster {
    pub(super) sampler: BlitSampler,
    pub(super) viewport: Option<[f64; 4]>,
    pub(super) scissor: Option<[u64; 4]>,
    pub(super) mask: u8,
}
impl Default for Raster {
    fn default() -> Self {
        Self {
            viewport: None,
            scissor: None,
            mask: 15,
            sampler: BlitSampler {
                linear: true,
                mip_nearest: true,
            },
        }
    }
}
#[derive(Clone, Copy, Debug)]
pub(super) struct FullDraw {
    pub(super) src: u64,
    pub(super) dst: u64,
    scale: Uniform<4>,
    mip: Uniform<1>,
    raster: Raster,
    gamma: bool,
}
impl FullDraw {
    pub(super) fn execute(
        self,
        textures: &mut super::texture::Store,
        buffers: &HashMap<u64, (u64, u64)>,
        mem: &GuestMemory,
    ) -> bool {
        // Buffer contents are read when this queued draw executes, after earlier command-buffer copies;
        // set*Bytes data, in contrast, is copied at encoding time.
        let (Some(scale), Some([mip])) =
            (self.scale.value(buffers, mem), self.mip.value(buffers, mem))
        else {
            return false;
        };
        textures.draw_fullscreen(self.src, self.dst, scale, self.gamma, mip, self.raster)
    }
}
pub(super) mod ui_bridge;

#[derive(Clone, Debug, Default)]
struct Bindings {
    pipeline: u64,
    scale: Option<Uniform<4>>,
    mip: Option<Uniform<1>>,
    raster: Raster,
    textures: HashMap<usize, u64>,
    destination: u64,
}
impl Programs {
    pub(super) fn begin(
        &mut self,
        encoder: u64,
        destination: u64,
        pass: Option<super::render::UiPass>,
    ) {
        self.ui.begin(encoder, pass);
        self.encoders.insert(
            encoder,
            Bindings {
                destination,
                ..Default::default()
            },
        );
    }
    pub(super) fn end(&mut self, encoder: u64) {
        self.ui.end(encoder);
        self.encoders.remove(&encoder);
    }
}

pub(super) fn send(
    g: &mut FrameworkState,
    sel: &str,
    args: [u64; 8],
    mem: &GuestMemory,
) -> Option<StubOutcome> {
    let [id, _, a, b, c, d, ..] = args;
    let ret = |v| Some(StubOutcome::Return(v));
    let name = if sel.starts_with("newFunctionWithName:") {
        super::super::class_from_ns_string(g, mem, a).map(|p| p.0)
    } else {
        None
    };
    if Some(id) == g.metal.device && sel == "newLibraryWithSource:options:error:" {
        let source = g.strings.get(&a).map(String::as_str);
        let Some(program) = source.and_then(compile) else {
            if std::env::var_os("WINEGLASS_TRACE_REJECTED_MSL").as_deref()
                == Some(std::ffi::OsStr::new("1"))
            {
                g.metal.programs.rejected_trace.print(source);
            }
            return None;
        };
        let bit = program.1.ui_trace_bit();
        if bit != 0 {
            super::ui_probe::arm();
            if super::ui_probe::take(8, 16) {
                eprintln!(
                    "[ui-trace] lowered {:?}; waiting for function, PSO, draw",
                    program.1
                );
            }
        }
        if bit != 0
            && g.metal.programs.ui_trace_seen & bit == 0
            && std::env::var_os("WINEGLASS_TRACE_REJECTED_MSL").as_deref()
                == Some(std::ffi::OsStr::new("1"))
        {
            g.metal.programs.ui_trace_seen |= bit;
            eprintln!(
                "[wineglass:msl-ui] lowered {:?}; no draw implied",
                program.1
            );
        }
        let lib = g.objc.alloc_object("MTLLibrary");
        g.metal.programs.libraries.insert(lib, program);
        return ret(lib);
    }
    if g.objc.object_class(id) == Some("MTLFunctionConstantValues") {
        // UI fragments declare a mandatory uint32 remap at function constant 1.
        // Capture at setter time; Unity passes stack pointers. Other constants do
        // not affect these exact stages and are not fabricated on their behalf.
        // Bool constant 4 specializes Unity shaders that explicitly subtract
        // the API base instance. MTLDataTypeBool is 53 (one byte).
        let base_ptr = match sel {
            "setConstantValue:type:atIndex:" if c == 4 => Some(a),
            "setConstantValues:type:withRange:" if c <= 4 && d > 4 - c && b == 53 => {
                a.checked_add(4 - c)
            }
            "setConstantValue:type:withName:"
                if super::super::class_from_ns_string(g, mem, c)
                    .is_some_and(|p| p.0 == "has_base_vertex_instance") =>
            {
                Some(a)
            }
            _ => None,
        };
        if let Some(ptr) = base_ptr {
            g.metal.programs.base_instance_constants.remove(&id);
            if b == 53 {
                if let Ok(v) = mem.read_bytes(ptr, 1) {
                    if v[0] <= 1 {
                        g.metal
                            .programs
                            .base_instance_constants
                            .insert(id, v[0] != 0);
                    }
                }
            }
            return ret(0);
        }
        let slot = match sel {
            "reset" => {
                g.metal.programs.ui_remaps.remove(&id);
                g.metal.programs.base_instance_constants.remove(&id);
                return ret(0);
            }
            "setConstantValue:type:atIndex:" if c == 1 => Some(a),
            "setConstantValues:type:withRange:" if c <= 1 && d > 1 - c => {
                if b == 33 {
                    a.checked_add((1 - c) * 4)
                } else {
                    None
                }
            }
            "setConstantValue:type:withName:"
                if super::super::class_from_ns_string(g, mem, c)
                    .is_some_and(|p| p.0 == "rp_output_remap_mask") =>
            {
                Some(a)
            }
            _ => return None,
        };
        g.metal.programs.ui_remaps.remove(&id);
        if b == 33 {
            if let Some(v) = slot
                .filter(|&ptr| ptr != 0)
                .and_then(|ptr| mem.read_u32(ptr).ok())
            {
                g.metal.programs.ui_remaps.insert(id, v);
            }
        }
        return ret(0);
    }
    if matches!(sel, "vertexAttributes" | "stageInputAttributes")
        && g.metal.programs.functions.get(&id).is_some_and(|(_, s)| {
            matches!(
                s,
                Stage::UiVertex
                    | Stage::MergedCanvasVertex
                    | Stage::MergedSdfVertex(_)
                    | Stage::SplashVertex
                    | Stage::ClearVertex
                    | Stage::MeshVertex(_)
                    | Stage::Diffuse2dVertex
                    | Stage::SimpleLitVertex
                    | Stage::SimpleLitShadowVertex
                    | Stage::ShadowVertex(_)
                    | Stage::ParticleVertex(_)
                    | Stage::BitmapVertex(_)
                    | Stage::SdfVertex
                    | Stage::DistanceVertex
                    | Stage::UnderlayVertex
                    | Stage::TextCoreVertex
                    | Stage::WorldGraphVertex
                    | Stage::WorldGraphInstancedVertex(_)
                    | Stage::WorldGraphDiffuseVertex
                    | Stage::WorldGraphNoShadowVertex
                    | Stage::WorldGraphNoShadowInstancedVertex(_)
            )
        })
    {
        let family = match g.metal.programs.functions[&id].1 {
            Stage::ClearVertex => 14,
            Stage::MergedSdfVertex(_) => 15,
            Stage::SplashVertex => 1,
            Stage::MeshVertex(_) => 2,
            Stage::Diffuse2dVertex => 3,
            Stage::SimpleLitVertex | Stage::SimpleLitShadowVertex => 4,
            Stage::ShadowVertex(shadow::Layout::Graph | shadow::Layout::GraphInstanced(_)) => 5,
            Stage::ShadowVertex(shadow::Layout::Urp) => 6,
            Stage::ParticleVertex(particles::Variant::Mobile) => 7,
            Stage::ParticleVertex(particles::Variant::Legacy) => 8,
            Stage::BitmapVertex(_)
            | Stage::SdfVertex
            | Stage::UnderlayVertex
            | Stage::TextCoreVertex => 9,
            Stage::DistanceVertex => 10,
            Stage::WorldGraphVertex
            | Stage::WorldGraphInstancedVertex(_)
            | Stage::WorldGraphNoShadowVertex
            | Stage::WorldGraphNoShadowInstancedVertex(_) => 11,
            Stage::ShadowVertex(shadow::Layout::Legacy) => 12,
            Stage::WorldGraphDiffuseVertex => 13,
            _ => 0,
        };
        let k = 2 * family + usize::from(sel == "stageInputAttributes");
        let mut array = g.metal.programs.ui_attribute_arrays[k];
        if array == 0 {
            array = g.objc.alloc_object("NSArray");
            let mut ids = Vec::with_capacity(3);
            for i in 0..if family == 10 || family == 15 {
                5
            } else if family == 9 || family == 11 || family == 13 {
                4
            } else if matches!(family, 2 | 3 | 5 | 6 | 12 | 14) {
                2
            } else {
                3
            } {
                let attr = g.objc.alloc_object(if k % 2 == 0 {
                    "MTLVertexAttribute"
                } else {
                    "MTLAttribute"
                });
                g.metal.programs.ui_attribute_indices.insert(
                    attr,
                    if family == 15 {
                        48 + i
                    } else if family == 14 {
                        46 + i
                    } else if family == 13 {
                        42 + i
                    } else if family == 12 {
                        40 + i
                    } else if family == 11 {
                        36 + i
                    } else if family == 10 {
                        31 + i
                    } else {
                        family * 3 + i
                    },
                );
                ids.push(attr);
            }
            g.arrays.insert(array, ids);
            g.metal.programs.ui_attribute_arrays[k] = array;
        }
        return ret(array);
    }
    if let Some(&i) = g.metal.programs.ui_attribute_indices.get(&id) {
        if (48..53).contains(&i) {
            let index = i - 48;
            return match sel {
                "name" => ret(g.ns_string(
                    ["POSITION0", "NORMAL0", "COLOR0", "TEXCOORD0", "TEXCOORD1"][index].into(),
                )),
                "attributeIndex" => ret(index as u64),
                "attributeType" => ret([6, 5, 19, 4, 4][index]),
                "isActive" => ret(1),
                "isPatchData" | "isPatchControlPointData" => ret(0),
                _ => None,
            };
        }
        if (46..48).contains(&i) {
            // Reflection matches the exact stage-in declaration: attribute 0
            // float4 position and non-consecutive attribute 3 half4 color.
            return match sel {
                "name" => ret(g.ns_string(if i == 46 { "pos" } else { "color" }.into())),
                "attributeIndex" => ret(if i == 46 { 0 } else { 3 }),
                "attributeType" => ret(if i == 46 { 6 } else { 19 }),
                "isActive" => ret(1),
                "isPatchData" | "isPatchControlPointData" => ret(0),
                _ => None,
            };
        }
        return match sel {
            "name" => ret(g.ns_string(
                [
                    "POSITION0",
                    "COLOR0",
                    "TEXCOORD0",
                    "POSITION0",
                    "TEXCOORD0",
                    "COLOR0",
                    "POSITION0",
                    "COLOR0",
                    "", // unused mesh family index 8
                    "POSITION0",
                    "TEXCOORD0",
                    "", // unused diffuse family index 11
                    "POSITION0",
                    "NORMAL0",
                    "TEXCOORD0",
                    "POSITION0",
                    "NORMAL0",
                    "", // unused graph shadow index 17
                    "POSITION0",
                    "NORMAL0",
                    "", // unused URP shadow index 20
                    "POSITION0",
                    "COLOR0",
                    "TEXCOORD0",
                    "POSITION0",
                    "COLOR0",
                    "TEXCOORD0",
                    "POSITION0",
                    "COLOR0",
                    "TEXCOORD0",
                    "TEXCOORD1",
                    "POSITION0",
                    "NORMAL0",
                    "COLOR0",
                    "TEXCOORD0",
                    "TEXCOORD1",
                    "POSITION0",
                    "NORMAL0",
                    "TANGENT0",
                    "COLOR0",
                    "POSITION0",
                    "NORMAL0",
                    "POSITION0",
                    "NORMAL0",
                    "TANGENT0",
                    "TEXCOORD0",
                ][i]
                    .into(),
            )),
            "attributeIndex" => ret(if i >= 42 {
                (i - 42) as u64
            } else if i >= 40 {
                (i - 40) as u64
            } else if i >= 36 {
                (i - 36) as u64
            } else if i >= 31 {
                (i - 31) as u64
            } else if i >= 27 {
                (i - 27) as u64
            } else {
                (i % 3) as u64
            }),
            "attributeType" => ret([
                6, 6, 4, 5, 4, 6, 5, 6, 0, 5, 6, 0, 6, 5, 4, 5, 5, 0, 6, 5, 0, 5, 6, 5, 6, 6, 4, 6,
                6, 6, 4, 6, 5, 6, 6, 4, 5, 5, 6, 6, 6, 5, 5, 5, 6, 6,
            ][i]), // canvas position/color/UV; splash position/UV/color
            "isActive" => ret(1),
            "isPatchData" | "isPatchControlPointData" => ret(0),
            _ => None,
        };
    }
    let p = &mut g.metal.programs;
    if let Some((entry, stage)) = p.libraries.get(&id) {
        return match sel {
            "newFunctionWithName:" | "newFunctionWithName:constantValues:error:" => {
                if *stage == Stage::ClearLibrary {
                    let function = match name.as_deref() {
                        Some("clear_vprog") => Stage::ClearVertex,
                        Some("clear_fshader") => Stage::ClearFragment,
                        _ => return ret(0),
                    };
                    // Both real functions belong to the same compiled source.
                    // Neither declares function constants or output remaps.
                    let obj = g.objc.alloc_object("MTLFunction");
                    p.functions.insert(obj, (name.unwrap(), function));
                    return ret(obj);
                }
                let trace = stage.ui_trace_bit() != 0 && super::ui_probe::take(0, 24);
                if trace {
                    eprintln!("[ui-trace] specialize stage={stage:?} selector={sel} entry_matches={} remap={:?}",name.as_ref()==Some(entry),p.ui_remaps.get(&b));
                }
                if name.as_ref() != Some(entry) {
                    return ret(0);
                }
                if matches!(
                    stage,
                    Stage::UiFragment(_)
                        | Stage::MergedCanvasFragment(_)
                        | Stage::MergedSdfFragment(_)
                        | Stage::SplashFragment
                        | Stage::MeshFragment(_)
                        | Stage::LerpFragment
                        | Stage::Diffuse2dFragment
                        | Stage::SimpleLitFragment
                        | Stage::SimpleLitShadowFragment
                        | Stage::SimpleLitCookieFragment
                        | Stage::ShadowFragment
                        | Stage::ShadowLegacyFragment
                        | Stage::ParticleFragment(_)
                        | Stage::BitmapFragment(..)
                        | Stage::SdfFragment(_)
                        | Stage::DistanceFragment(_)
                        | Stage::UnderlayFragment
                        | Stage::TextCoreFragment
                        | Stage::WorldGraphColor(_)
                        | Stage::WorldGraphNoShadowColor(_)
                        | Stage::WorldGraphLighting { .. }
                        | Stage::WorldGraphDiffuseFragment(_)
                        | Stage::WorldGraphSelfIllum { .. }
                ) && (sel != "newFunctionWithName:constantValues:error:"
                    || !p.ui_remaps.get(&b).is_some_and(|r| r & 15 == 0))
                {
                    // A missing value is not a constant zero. Only color target 0
                    // is implemented; never alias another target onto the drawable.
                    return ret(0);
                }
                let obj = g.objc.alloc_object("MTLFunction");
                let specialized = if matches!(
                    stage,
                    Stage::ShadowVertex(shadow::Layout::GraphInstanced(_))
                        | Stage::WorldGraphInstancedVertex(_)
                        | Stage::WorldGraphNoShadowInstancedVertex(_)
                ) {
                    if sel != "newFunctionWithName:constantValues:error:" {
                        return ret(0);
                    }
                    let Some(&value) = p.base_instance_constants.get(&b) else {
                        return ret(0);
                    };
                    if matches!(stage, Stage::WorldGraphInstancedVertex(_)) {
                        Stage::WorldGraphInstancedVertex(Some(value))
                    } else if matches!(stage, Stage::WorldGraphNoShadowInstancedVertex(_)) {
                        Stage::WorldGraphNoShadowInstancedVertex(Some(value))
                    } else {
                        Stage::ShadowVertex(shadow::Layout::GraphInstanced(Some(value)))
                    }
                } else {
                    *stage
                };
                p.functions.insert(obj, (entry.clone(), specialized));
                if trace {
                    eprintln!("[ui-trace] specialized function={obj:#x}");
                }
                ret(obj)
            }
            "device" => ret(g.metal.device?),
            _ => None,
        };
    }
    if let Some((entry, stage)) = p.functions.get(&id) {
        return match sel {
            "functionType" => ret(if stage.is_vertex() { 1 } else { 2 }),
            "name" => {
                let text = entry.clone();
                ret(g.ns_string(text))
            }
            "device" => ret(g.metal.device?),
            _ => None,
        };
    }
    if let Some(result) = ui_bridge::send(g, sel, args, mem, None) {
        return Some(result);
    }
    let p = &mut g.metal.programs;
    if g.objc.object_class(id) == Some("MTLRenderPipelineColorAttachmentDescriptor") {
        let attr = p.attachments.entry(id).or_default();
        return match sel {
            "setPixelFormat:" => {
                attr.format = a;
                ret(0)
            }
            "pixelFormat" => ret(attr.format),
            "setWriteMask:" => {
                attr.mask = (a & 15) as u8;
                ret(0)
            }
            "writeMask" => ret(attr.mask as u64),
            "setBlendingEnabled:" => {
                attr.blend = a != 0;
                ret(0)
            }
            "isBlendingEnabled" => ret(attr.blend as u64),
            _ => None,
        };
    }
    if let Some(array) = p.arrays.get_mut(&id) {
        return match sel {
            "objectAtIndexedSubscript:" | "objectAtIndex:" if a < 8 => {
                let slot = &mut array[a as usize];
                if *slot == 0 {
                    *slot = g
                        .objc
                        .alloc_object("MTLRenderPipelineColorAttachmentDescriptor");
                }
                ret(*slot)
            }
            "setObject:atIndexedSubscript:" if b < 8 => {
                array[b as usize] = a;
                ret(0)
            }
            _ => None,
        };
    }
    if g.objc.object_class(id) == Some("MTLRenderPipelineDescriptor") {
        let desc = p.descriptors.entry(id).or_default();
        return match sel {
            "colorAttachments" => {
                if desc.colors == 0 {
                    desc.colors = g
                        .objc
                        .alloc_object("MTLRenderPipelineColorAttachmentDescriptorArray");
                    p.arrays.insert(desc.colors, [0; 8]);
                }
                ret(desc.colors)
            }
            "setVertexFunction:" => {
                desc.functions[0] = a;
                ret(0)
            }
            "setFragmentFunction:" => {
                desc.functions[1] = a;
                ret(0)
            }
            "vertexFunction" => ret(desc.functions[0]),
            "fragmentFunction" => ret(desc.functions[1]),
            "reset" => {
                *desc = PipelineDesc::default();
                ret(0)
            }
            _ => None,
        };
    }
    if Some(id) == g.metal.device
        && matches!(
            sel,
            "newRenderPipelineStateWithDescriptor:error:"
                | "newRenderPipelineStateWithDescriptor:options:reflection:error:"
        )
    {
        let desc = p.descriptors.get(&a)?;
        let [v, f] = desc.functions;
        let color = p
            .arrays
            .get(&desc.colors)
            .and_then(|a| p.attachments.get(&a[0]))
            .copied()
            .unwrap_or_default();
        if color.blend {
            return ret(0);
        } // Blended shader passes aren't supported by this pipeline.
        if p.functions.get(&v)?.1 != Stage::Vertex {
            return ret(0);
        }
        let Stage::Fragment(slot, gamma, sampler) = p.functions.get(&f)?.1 else {
            return ret(0);
        };
        let obj = g.objc.alloc_object("MTLRenderPipelineState");
        p.pipelines.insert(obj, (slot, gamma, sampler, color));
        return ret(obj);
    }
    let binding = p.encoders.get_mut(&id)?;
    match sel {
        // This recognized shader pair uses vertex and fragment buffer index zero.
        "setVertexBytes:length:atIndex:" if c == 0 && b >= 16 => {
            binding.scale = Some(Uniform::Bytes(Uniform::<4>::bytes(mem, a)?));
        }
        "setFragmentBytes:length:atIndex:" if c == 0 && b >= 4 => {
            binding.mip = Some(Uniform::Bytes(Uniform::<1>::bytes(mem, a)?));
        }
        "setVertexBuffer:offset:atIndex:" if c == 0 => {
            binding.scale = (a != 0).then_some(Uniform::Buffer(a, b));
        }
        "setFragmentBuffer:offset:atIndex:" if c == 0 => {
            binding.mip = (a != 0).then_some(Uniform::Buffer(a, b));
        }
        "setVertexBufferOffset:atIndex:" if b == 0 => binding.scale.as_mut()?.offset(a)?,
        "setFragmentBufferOffset:atIndex:" if b == 0 => binding.mip.as_mut()?.offset(a)?,
        "setVertexBuffers:offsets:withRange:" | "setFragmentBuffers:offsets:withRange:"
            if c <= 31 && d <= 31 - c =>
        {
            // NSRange occupies two GPRs. The offsets are NSUInteger, not u32.
            if c == 0 && d > 0 {
                let buffer = mem.read_u64(a).ok()?;
                let offset = if buffer == 0 {
                    0
                } else {
                    mem.read_u64(b).ok()?
                };
                if sel.starts_with("setVertex") {
                    binding.scale = (buffer != 0).then_some(Uniform::Buffer(buffer, offset));
                } else {
                    binding.mip = (buffer != 0).then_some(Uniform::Buffer(buffer, offset));
                }
            }
        }
        "setViewport:" => {
            // MTLViewport is six doubles, passed indirectly by the ARM64 ABI.
            let bytes = mem.read_bytes(a, 48).ok()?;
            binding.raster.viewport = Some(std::array::from_fn(|i| {
                f64::from_le_bytes(bytes[i * 8..i * 8 + 8].try_into().unwrap())
            }));
        }
        "setScissorRect:" => {
            let bytes = mem.read_bytes(a, 32).ok()?;
            binding.raster.scissor = Some(std::array::from_fn(|i| {
                u64::from_le_bytes(bytes[i * 8..i * 8 + 8].try_into().unwrap())
            }));
        }
        "setRenderPipelineState:" => binding.pipeline = a,
        "setFragmentTexture:atIndex:" => {
            binding.textures.insert(b as usize, a);
        }
        "setFragmentTextures:withRange:" if b <= 128 && c <= 128 - b => {
            for i in 0..c {
                binding
                    .textures
                    .insert((b + i) as usize, mem.read_u64(a.checked_add(i * 8)?).ok()?);
            }
        }
        "drawPrimitives:vertexStart:vertexCount:"
        | "drawPrimitives:vertexStart:vertexCount:instanceCount:"
            if a == 3 && b == 0 && c == 3 && (!sel.ends_with("instanceCount:") || d == 1) =>
        {
            let (slot, gamma, sampler, color) = p.pipelines.get(&binding.pipeline)?;
            let src = *binding.textures.get(slot)?;
            let dst = binding.destination;
            if src == 0
                || dst == 0
                || (color.format != 0 && g.metal.textures.format(dst) != Some(color.format))
            {
                return None;
            }
            let owner = g.metal.encoders.get(&id)?;
            let command = g.metal.commands.get_mut(owner)?;
            command.work.push(super::Blit::Fullscreen(FullDraw {
                src,
                dst,
                scale: binding.scale.unwrap_or(Uniform::Bytes([1., 1., 0., 0.])),
                mip: binding.mip.unwrap_or(Uniform::Bytes([0.])),
                raster: Raster {
                    mask: color.mask,
                    sampler: *sampler,
                    ..binding.raster
                },
                gamma: *gamma,
            }));
        }
        _ => return None,
    }
    ret(0)
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn accepts_only_known_fullscreen_shader_forms() {
        assert_eq!(compile("vertex Out triangle(uint id [[vertex_id]]) { Out v; v.mtl_Position = _BlitScaleBias; return v; }"),Some(("triangle".into(),Stage::Vertex)));
        assert_eq!(compile("fragment half4 copy(texture2d<half> _BlitTexture [[texture(3)]]) { constexpr sampler s(address::clamp_to_edge); return _BlitTexture.sample(s, uv, level(_BlitMipLevel)); }"),Some(("copy".into(),Stage::Fragment(3,false,BlitSampler::default()))));
        assert_eq!(compile("fragment half4 other() {return half4(1);}"), None);
    }
    #[test]
    fn blit_uses_the_referenced_constant_sampler() {
        let template = "fragment half4 copy(texture2d<half> _BlitTexture [[texture(3)]]) { constexpr sampler linear(filter::linear,mip_filter::nearest,address::clamp_to_edge); constexpr sampler point(filter::nearest,address::clamp_to_edge); return _BlitTexture.sample(USED, uv, level(_BlitMipLevel)); }";
        for (used, state) in [
            (
                "linear",
                BlitSampler {
                    linear: true,
                    mip_nearest: true,
                },
            ),
            ("point", BlitSampler::default()),
        ] {
            assert_eq!(
                compile(&template.replace("USED", used)),
                Some(("copy".into(), Stage::Fragment(3, false, state)))
            );
        }
        assert!(compile(&template.replace("USED", "missing")).is_none());
        assert!(compile(
            &template
                .replace("USED", "linear")
                .replace("mip_filter::nearest", "mip_filter::linear")
        )
        .is_none());
    }
    #[test]
    fn blit_resamples_and_swizzles() {
        let mut store = super::super::texture::Store::default();
        store.drawable(1, 2, 2, 80);
        store.drawable(2, 3, 4, 70);
        assert!(store.clear(1, [0, 100, 255, 255]));
        assert!(store.fullscreen(1, 2, [1., 1., 0., 0.], false));
        let (size, rgba) = store.rgba(2).unwrap();
        assert_eq!(size, [3, 4]);
        assert_eq!(rgba, [0, 100, 255, 255].repeat(12));
        assert!(store.fullscreen(1, 2, [1., 1., 0., 0.], true));
        let (_, data) = store.rgba(2).unwrap();
        assert_eq!(&data[0..4], &[0, 168, 255, 255]);
        assert!(!store.fullscreen(98, 2, [1., 1., 0., 0.], false));
    }
}
// Unity's exact clear shader source contains both stages in one library.
// Match its complete semantic source modulo whitespace and terminal NULs;
// do not accept a matching name with a different shader body.
const CLEAR_SOURCE: &str = r#"
#include <metal_stdlib>
using namespace metal;
struct ApplicationData { float4 pos [[attribute(0)]]; half4 color [[attribute(3)]]; };
struct RasterizerData { float4 pos [[position]]; half4 color; };
vertex RasterizerData clear_vprog(ApplicationData input [[stage_in]]) {
    return (RasterizerData) { .pos = input.pos, .color = input.color };
}
fragment half4 clear_fshader(RasterizerData input [[stage_in]]) {
    return input.color;
}
"#;

fn compile(source: &str) -> Option<(String, Stage)> {
    if source.len() <= 4096 && source.contains("clear_vprog(") {
        let compact = |text: &str| {
            text.trim_matches(|c: char| c == '\0' || c.is_whitespace())
                .split_whitespace()
                .collect::<String>()
        };
        if compact(source) == compact(CLEAR_SOURCE) {
            return Some(("clear_vprog".into(), Stage::ClearLibrary));
        }
    }
    // Exact world fragment sources are larger than the canvas family; keep
    // a separate bounded fingerprint path, never a partial-source match.
    if source.len() <= 32768 && source.contains("xlatMtlMain(") {
        if let Some(stage) = simple_lit::classify(source) {
            return Some(("xlatMtlMain".into(), stage));
        }
        if let Some(stage) = world_graph::classify(source) {
            return Some(("xlatMtlMain".into(), stage));
        }
    }

    if source.len() <= 8192 && source.contains("xlatMtlMain(") {
        match super::ui_shader::signature(source) {
            (2572, 0x1356bd6308a057038f934e06cb930f8a) => {
                return Some(("xlatMtlMain".into(), Stage::LerpVertex))
            }
            (1503, 0x6322b15dfb8becb02f84059836c148d8) => {
                return Some(("xlatMtlMain".into(), Stage::LerpFragment))
            }
            _ => {}
        }
        if let Some(stage) = sdf::classify(source) {
            return Some(("xlatMtlMain".into(), stage));
        }
        if let Some(stage) = bitmap::classify(source) {
            return Some(("xlatMtlMain".into(), stage));
        }
        if let Some(stage) = particles::classify(source) {
            return Some(("xlatMtlMain".into(), stage));
        }
        if let Some(stage) = shadow::classify(source) {
            return Some(("xlatMtlMain".into(), stage));
        }
        if let Some(stage) = simple_lit::classify(source) {
            return Some(("xlatMtlMain".into(), stage));
        }
        if let Some(stage) = diffuse_2d::classify(source) {
            return Some(("xlatMtlMain".into(), stage));
        }
        if let Some(stage) = mesh::classify(source) {
            return Some(("xlatMtlMain".into(), stage));
        }
        if let Some(vertex) = super::sprite_shader::classify(source) {
            return Some((
                "xlatMtlMain".into(),
                if vertex {
                    Stage::SplashVertex
                } else {
                    Stage::SplashFragment
                },
            ));
        }
    }
    if let Some(variant) = sdf_merged::classify(source) {
        return Some(("xlatMtlMain".into(), Stage::MergedSdfVertex(variant)));
    }
    if let Some(fragment) = sdf_merged::classify_fragment(source) {
        return Some(("xlatMtlMain".into(), Stage::MergedSdfFragment(fragment)));
    }
    if canvas_merged::classify(source) {
        return Some(("xlatMtlMain".into(), Stage::MergedCanvasVertex));
    }
    if let Some(fragment) = canvas_merged::classify_fragment(source) {
        return Some(("xlatMtlMain".into(), Stage::MergedCanvasFragment(fragment)));
    }
    if let Some(ui) = super::ui_shader::classify(source) {
        let stage = match ui {
            super::ui_shader::Program::Vertex => Stage::UiVertex,
            super::ui_shader::Program::Fragment(f) => Stage::UiFragment(f),
        };
        return Some(("xlatMtlMain".into(), stage));
    }
    let line = source
        .lines()
        .map(str::trim)
        .find(|s| s.starts_with("vertex ") || s.starts_with("fragment "))?;
    let name = line
        .split_once('(')?
        .0
        .split_whitespace()
        .last()?
        .to_owned();
    let stage = if line.starts_with("vertex ")
        && source.contains("vertex_id")
        && source.contains("_BlitScaleBias")
        && source.contains("mtl_Position")
    {
        Stage::Vertex
    } else if line.starts_with("fragment ")
        && source.contains("_BlitTexture.sample(")
        && source.matches(".sample(").count() == 1
        && source.contains("clamp_to_edge")
        && source.contains("_BlitMipLevel")
    {
        let compact = source.split_whitespace().collect::<String>();
        let slot = compact
            .split_once("_BlitTexture[[texture(")?
            .1
            .split_once(')')?
            .0
            .parse()
            .ok()?;
        Stage::Fragment(
            slot,
            source.contains("0.0031308") && source.contains("exp2("),
            BlitSampler::from_compact(&compact)?,
        )
    } else {
        return None;
    };
    Some((name, stage))
}

#[cfg(test)]
mod presentation_test {
    use super::super::{message, render};
    use super::*;
    fn call(
        g: &mut FrameworkState,
        mem: &mut GuestMemory,
        id: u64,
        sel: &str,
        values: &[u64],
    ) -> u64 {
        let mut args = [0; 8];
        args[0] = id;
        args[2..2 + values.len()].copy_from_slice(values);
        let got = render::send(g, sel, args, [0; 8], mem).or_else(|| message(g, sel, args, mem));
        match got {
            Some(StubOutcome::Return(v)) => v,
            _ => panic!("unsupported {sel}"),
        }
    }
    #[test]
    fn ui_vertex_reflection_and_required_fragment_remap() {
        let mut g = FrameworkState::new();
        let mut mem = GuestMemory::new();
        let dev = g.objc.alloc_object("MTLDevice");
        g.metal.device = Some(dev);
        let fun = g.objc.alloc_object("MTLFunction");
        g.metal
            .programs
            .functions
            .insert(fun, ("xlatMtlMain".into(), Stage::UiVertex));
        assert_eq!(call(&mut g, &mut mem, fun, "functionType", &[]), 1);
        let array = call(&mut g, &mut mem, fun, "vertexAttributes", &[]);
        let attrs = g.arrays[&array].clone();
        assert_eq!(attrs.len(), 3);
        for (i, id) in attrs.into_iter().enumerate() {
            assert_eq!(call(&mut g, &mut mem, id, "attributeIndex", &[]), i as u64);
            assert_eq!(
                call(&mut g, &mut mem, id, "attributeType", &[]),
                [6, 6, 4][i]
            );
            assert_eq!(call(&mut g, &mut mem, id, "isActive", &[]), 1);
        }
        let f = super::super::ui_shader::Fragment {
            premultiply: false,
            mask: false,
            cutout: false,
        };
        let lib = g.objc.alloc_object("MTLLibrary");
        g.metal
            .programs
            .libraries
            .insert(lib, ("xlatMtlMain".into(), Stage::UiFragment(f)));
        let constants = g.objc.alloc_object("MTLFunctionConstantValues");
        let entry = g.ns_string("xlatMtlMain".into());
        let addr = mem.allocate_scratch(8).unwrap();
        let selector = "newFunctionWithName:constantValues:error:";
        let args = [entry, constants, 0];
        assert_eq!(call(&mut g, &mut mem, lib, selector, &args), 0);
        mem.write_u32(addr, 0x76543211).unwrap();
        call(
            &mut g,
            &mut mem,
            constants,
            "setConstantValue:type:atIndex:",
            &[addr, 33, 1],
        );
        assert_eq!(call(&mut g, &mut mem, lib, selector, &args), 0);
        mem.write_u32(addr, 0x76543210).unwrap();
        call(
            &mut g,
            &mut mem,
            constants,
            "setConstantValue:type:atIndex:",
            &[addr, 33, 1],
        );
        mem.write_u32(addr, 99).unwrap(); // setter copied, not borrowed
        let actual = call(&mut g, &mut mem, lib, selector, &args);
        assert_ne!(actual, 0);
        assert_eq!(call(&mut g, &mut mem, actual, "functionType", &[]), 2);
        call(&mut g, &mut mem, constants, "reset", &[]);
        assert_eq!(call(&mut g, &mut mem, lib, selector, &args), 0);
    }
    #[test]
    fn submitted_fullscreen_draw_uses_bound_mip_viewport_scissor_and_rgba_mask() {
        let mut g = FrameworkState::new();
        let mut mem = GuestMemory::new();
        let device = g.objc.alloc_object("MTLDevice");
        g.metal.device = Some(device);
        let drawable = render::drawable(&mut g, 1, 4, 3, 80);
        let dst = call(&mut g, &mut mem, drawable, "texture", &[]);
        let source_desc = super::super::descriptor_2d(&mut g, [0, 0, 70, 4, 2, 1, 0, 0]);
        let src = call(
            &mut g,
            &mut mem,
            device,
            "newTextureWithDescriptor:",
            &[source_desc],
        );
        // Base level green, level one contains two pixels with different red/blue.
        assert!(g.metal.textures.clear(src, [0, 255, 0, 255]));
        let tmp = mem.allocate_scratch(128).unwrap();
        for (i, n) in [0u64, 0, 0, 2, 1, 1].into_iter().enumerate() {
            mem.write_u64(tmp + i as u64 * 8, n).unwrap();
        }
        let bytes = tmp + 48;
        mem.write_bytes(bytes, &[200, 1, 10, 8, 40, 2, 250, 15])
            .unwrap();
        call(
            &mut g,
            &mut mem,
            src,
            "replaceRegion:mipmapLevel:withBytes:bytesPerRow:",
            &[tmp, 1, bytes, 8],
        );
        let vert=g.ns_string("vertex Out triangle(uint i [[vertex_id]]) { Out v; v.mtl_Position = _BlitScaleBias; return v; }".into());
        let frag=g.ns_string("fragment half4 copy(texture2d<half> _BlitTexture [[texture(0)]]) { constexpr sampler s(mip_filter::nearest,address::clamp_to_edge); return _BlitTexture.sample(s, uv, level(_BlitMipLevel)); }".into());
        let vertlib = call(
            &mut g,
            &mut mem,
            device,
            "newLibraryWithSource:options:error:",
            &[vert, 0, 0],
        );
        let fraglib = call(
            &mut g,
            &mut mem,
            device,
            "newLibraryWithSource:options:error:",
            &[frag, 0, 0],
        );
        let vname = g.ns_string("triangle".into());
        let fname = g.ns_string("copy".into());
        let vfun = call(&mut g, &mut mem, vertlib, "newFunctionWithName:", &[vname]);
        let ffun = call(&mut g, &mut mem, fraglib, "newFunctionWithName:", &[fname]);
        let desc = g.objc.alloc_object("MTLRenderPipelineDescriptor");
        call(&mut g, &mut mem, desc, "setVertexFunction:", &[vfun]);
        call(&mut g, &mut mem, desc, "setFragmentFunction:", &[ffun]);
        let arr = call(&mut g, &mut mem, desc, "colorAttachments", &[]);
        let color = call(&mut g, &mut mem, arr, "objectAtIndexedSubscript:", &[0]);
        assert_eq!(call(&mut g, &mut mem, color, "writeMask", &[]), 15);
        call(&mut g, &mut mem, color, "setPixelFormat:", &[80]);
        call(&mut g, &mut mem, color, "setWriteMask:", &[10]); // red+blue on a BGRA attachment
        let pso = call(
            &mut g,
            &mut mem,
            device,
            "newRenderPipelineStateWithDescriptor:error:",
            &[desc, 0],
        );
        assert_ne!(pso, 0);
        call(&mut g, &mut mem, color, "setWriteMask:", &[0]); // pipeline has its own snapshot
        assert!(g.metal.textures.clear(dst, [20, 30, 40, 50]));
        let pass = g.objc.alloc_object("MTLRenderPassDescriptor");
        let colors = call(&mut g, &mut mem, pass, "colorAttachments", &[]);
        let attr = call(&mut g, &mut mem, colors, "objectAtIndexedSubscript:", &[0]);
        call(&mut g, &mut mem, attr, "setTexture:", &[dst]);
        let queue = call(&mut g, &mut mem, device, "newCommandQueue", &[]);
        let cmd = call(&mut g, &mut mem, queue, "commandBuffer", &[]);
        let enc = call(
            &mut g,
            &mut mem,
            cmd,
            "renderCommandEncoderWithDescriptor:",
            &[pass],
        );
        call(&mut g, &mut mem, enc, "setRenderPipelineState:", &[pso]);
        call(
            &mut g,
            &mut mem,
            enc,
            "setFragmentTexture:atIndex:",
            &[src, 0],
        );
        let buf = call(
            &mut g,
            &mut mem,
            device,
            "newBufferWithLength:options:",
            &[16, 0],
        );
        let contents = call(&mut g, &mut mem, buf, "contents", &[]);
        mem.write_u64(tmp, buf).unwrap();
        mem.write_u64(tmp + 8, 8).unwrap();
        call(
            &mut g,
            &mut mem,
            enc,
            "setFragmentBuffers:offsets:withRange:",
            &[tmp, tmp + 8, 0, 1],
        );
        // Viewport covers x=1..3 and y=1. The scissor permits only x=2, which
        // samples the second texel of mip one (not the first, or an average).
        for (i, v) in [1.0f64, 1., 2., 1., 0., 1.].into_iter().enumerate() {
            mem.write_u64(tmp + i as u64 * 8, v.to_bits()).unwrap();
        }
        call(&mut g, &mut mem, enc, "setViewport:", &[tmp]);
        for (i, v) in [2u64, 0, 1, 3].into_iter().enumerate() {
            mem.write_u64(tmp + i as u64 * 8, v).unwrap();
        }
        call(&mut g, &mut mem, enc, "setScissorRect:", &[tmp]);
        call(
            &mut g,
            &mut mem,
            enc,
            "drawPrimitives:vertexStart:vertexCount:",
            &[3, 0, 3],
        );
        let work = &g.metal.commands[&cmd].work;
        assert_eq!(
            work.iter()
                .filter(|op| matches!(op, crate::metal::Blit::Fullscreen(_)))
                .count(),
            1
        );
        assert_eq!(
            work.iter()
                .filter(|op| matches!(op, crate::metal::Blit::BeginRender(_, _)))
                .count(),
            usize::from(crate::metal::gpu_batch::enabled())
        );
        // Buffer contents aren't copied at encode time; the draw sees this late CPU write.
        mem.write_u32(contents + 8, 1.0f32.to_bits()).unwrap();
        call(&mut g, &mut mem, enc, "endEncoding", &[]);
        call(&mut g, &mut mem, cmd, "presentDrawable:", &[drawable]);
        assert!(g.metal.render.front.is_none());
        call(&mut g, &mut mem, cmd, "commit", &[]);
        assert_eq!(call(&mut g, &mut mem, cmd, "status", &[]), 4);
        let wineglass_graphics::SceneNode::Surface { draws, .. } =
            g.metal.render.front.as_ref().unwrap()
        else {
            panic!("no presented surface")
        };
        let presented = draws[0].cpu_texture().unwrap();
        assert_eq!(presented.size, [4, 3]);
        let mut want = [20u8, 30, 40, 50].repeat(12);
        want[24..28].copy_from_slice(&[40, 30, 250, 50]);
        assert_eq!(presented.rgba, want);
    }
}
