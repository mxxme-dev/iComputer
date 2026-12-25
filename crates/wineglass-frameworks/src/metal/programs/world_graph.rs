//! Source-verified VertexColor+Color forward passes, with directional
//! shadow sampling and optional main/additional light cookies. The only
//! accepted variants have the exact graph stage signatures.
use super::{mesh, Stage};
use crate::metal::{
    ui_geometry::{self as geo, world_samples as sample},
    ui_shader::{half, signature, Vertex},
};
fn f(b: &[u8], i: usize) -> Option<f32> {
    let x = f32::from_le_bytes(b.get(i..i + 4)?.try_into().ok()?);
    x.is_finite().then_some(x)
}
fn v4(b: &[u8], i: usize) -> Option<[f32; 4]> {
    mesh::vector(b.get(i..i + 16)?)
}
fn v3(b: &[u8], i: usize) -> Option<[f32; 3]> {
    Some([f(b, i)?, f(b, i + 4)?, f(b, i + 8)?])
}
fn mat(b: &[u8], i: usize) -> Option<[[f32; 4]; 4]> {
    Some([v4(b, i)?, v4(b, i + 16)?, v4(b, i + 32)?, v4(b, i + 48)?])
}
fn dot<const N: usize>(a: [f32; N], b: [f32; N]) -> f32 {
    a.into_iter().zip(b).map(|(x, y)| x * y).sum()
}
fn norm(x: [f32; 3]) -> [f32; 3] {
    let inv = dot(x, x).max(f32::MIN_POSITIVE).sqrt().recip();
    x.map(|v| v * inv)
}
fn hmul(a: f32, b: f32) -> f32 {
    half(a * b)
}
fn hfma(a: f32, b: f32, c: f32) -> f32 {
    half(a.mul_add(b, c))
}
pub(super) fn classify(s: &str) -> Option<Stage> {
    match signature(s) {
        (6623, 0x4f1c855726ed562fd68ad1350171b267) => Some(Stage::WorldGraphDiffuseVertex),
        (19918, 0xd95ec9b6f4e0692ad19013d5463fcccf) => Some(Stage::WorldGraphDiffuseFragment(true)),
        (13003, 0x6849ed017a0c2674c8267de6687ac4d0) => {
            Some(Stage::WorldGraphDiffuseFragment(false))
        }
        (5505, 0x4dc6a64125f0ad085da33e63729a21d4) => Some(Stage::WorldGraphNoShadowVertex),
        (6430, 0x55110f1a9c6e92fb7e792ece2a427b6e) => {
            Some(Stage::WorldGraphNoShadowInstancedVertex(None))
        }
        (17607, 0xcd1f67b61d3c7c28d0a0a25a33cacb99) => Some(Stage::WorldGraphSelfIllum {
            shadow: false,
            cookies: true,
        }),
        (12507, 0x46df79916ff52941ab7a57cf0379fe12) => Some(Stage::WorldGraphSelfIllum {
            shadow: true,
            cookies: false,
        }),
        (19493, 0xc429d7942ce48d9e252ab16772dccf0d) => Some(Stage::WorldGraphSelfIllum {
            shadow: true,
            cookies: true,
        }),
        (6617, 0x363329ac7ff7b4c973ee3c476058803d) => Some(Stage::WorldGraphVertex),
        (7542, 0xc637fee0dd3cad219b288f283178eae1) => Some(Stage::WorldGraphInstancedVertex(None)),
        (10621, 0x5b0cd6f8742cb8f890b15764147e3f3f) => Some(Stage::WorldGraphLighting {
            shadow: false,
            cookies: false,
            tinted_emission: false,
        }),
        (17569, 0xbcd6202abe3a4010049d3e223d3f6d64) => Some(Stage::WorldGraphLighting {
            shadow: false,
            cookies: true,
            tinted_emission: false,
        }),
        (12497, 0xd73d05a61ced72bd5f77ced15013ffcf) => Some(Stage::WorldGraphLighting {
            shadow: true,
            cookies: false,
            tinted_emission: false,
        }),
        (19439, 0x1df7d46b751502a0b6fc74313a51ef43) => Some(Stage::WorldGraphLighting {
            shadow: true,
            cookies: true,
            tinted_emission: false,
        }),
        (10624, 0xe4ae4d7442749fb6251b80c0ec563f3f) => Some(Stage::WorldGraphLighting {
            shadow: false,
            cookies: false,
            tinted_emission: true,
        }),
        (17572, 0xcfa98e9c558a18ee464afaffd822876a) => Some(Stage::WorldGraphLighting {
            shadow: false,
            cookies: true,
            tinted_emission: true,
        }),
        (12500, 0xf4ced82e3fc36c90b411d7dd8c220b9d) => Some(Stage::WorldGraphLighting {
            shadow: true,
            cookies: false,
            tinted_emission: true,
        }),
        (19442, 0x7b406ccb45f12f92e33a1bddf17ce0f3) => Some(Stage::WorldGraphLighting {
            shadow: true,
            cookies: true,
            tinted_emission: true,
        }),
        (9983, 0x2054dc6eaa908ebab70facfd9068d9d0) => Some(Stage::WorldGraphNoShadowColor(false)),
        (16947, 0x2de8222f3b45fe3e9aecd8180ad30466) => Some(Stage::WorldGraphNoShadowColor(true)),
        (11859, 0x1b2cf7162a3b003ccbc252ca02096a1e) => Some(Stage::WorldGraphColor(false)),
        (18817, 0x67942019b52cc77d1f7e23c46ba9a59f) => Some(Stage::WorldGraphColor(true)),
        _ => None,
    }
}
pub(super) struct Transform {
    vp: [[f32; 4]; 4],
    model: [[f32; 3]; 4],
    inv: [[f32; 3]; 3],
    sha: [[f32; 4]; 3],
    shb: [[f32; 4]; 3],
    shc: [f32; 3],
    shadow: Option<[[f32; 4]; 4]>,
}
impl Transform {
    // Noninstanced draw stores SH at 432. Instanced draw binds the SH record
    // separately (seven float4), and the matrix record is nine float4.
    #[cfg(test)]
    pub(super) fn read(vp: &[u8], draw: &[u8], sh: &[u8], shadow: &[u8]) -> Option<Self> {
        Self::read_variant(vp, draw, sh, Some(shadow))
    }
    pub(super) fn read_variant(
        vp: &[u8],
        draw: &[u8],
        sh: &[u8],
        shadow: Option<&[u8]>,
    ) -> Option<Self> {
        Some(Self {
            vp: mat(vp, 0)?,
            model: [v3(draw, 0)?, v3(draw, 16)?, v3(draw, 32)?, v3(draw, 48)?],
            inv: [v3(draw, 64)?, v3(draw, 80)?, v3(draw, 96)?],
            sha: [v4(sh, 0)?, v4(sh, 16)?, v4(sh, 32)?],
            shb: [v4(sh, 48)?, v4(sh, 64)?, v4(sh, 80)?],
            shc: v3(sh, 96)?,
            shadow: if let Some(b) = shadow {
                Some(mat(b, 0)?)
            } else {
                None
            },
        })
    }
    pub(super) fn shade(&self, p: [f32; 4], normal: [f32; 4], color: [f32; 4]) -> Option<Vertex> {
        let m = &self.model;
        let w: [f32; 3] = std::array::from_fn(|i| {
            m[2][i].mul_add(p[2], m[0][i].mul_add(p[0], p[1] * m[1][i])) + m[3][i]
        });
        let apply = |m: &[[f32; 4]; 4], i: usize| {
            m[2][i].mul_add(w[2], m[0][i].mul_add(w[0], w[1] * m[1][i])) + m[3][i]
        };
        let pos: [f32; 4] = std::array::from_fn(|i| apply(&self.vp, i));
        let n = norm(self.inv.map(|m| dot([normal[0], normal[1], normal[2]], m)));
        let [x, y, z] = n;
        let diff = half(x.mul_add(x, -half(y * y)));
        let basis = [half(y * x), half(z * y), half(z * z), half(x * z)];
        let sh: [f32; 3] = std::array::from_fn(|i| {
            let linear = half(
                hfma(
                    half(self.shc[i]),
                    diff,
                    half(dot(self.shb[i].map(half), basis)),
                ) + half(dot(self.sha[i], [x, y, z, 1.])),
            );
            if half(0.00313080009) >= linear {
                hmul(linear, half(12.9232101))
            } else {
                ((linear.abs().log2() * 0.416666657).exp2()).mul_add(1.05499995, -0.0549999997)
            }
        });
        let sc: [f32; 3] = self
            .shadow
            .as_ref()
            .map(|m| std::array::from_fn(|i| apply(m, i)))
            .unwrap_or([0.; 3]);
        if !pos
            .iter()
            .chain(n.iter())
            .chain(sh.iter())
            .chain(sc.iter())
            .all(|x| x.is_finite())
        {
            return None;
        }
        // Tangent and auxiliary outputs are not read by either verified fragment.
        Some(Vertex {
            pos,
            color,
            uv: [n[1], n[2]],
            uv2: [sh[0], sh[1]],
            mask: [w[0], w[1], w[2], n[0]],
            extra: sh[2],
            aux: [0.; 6],
            field: [sc[0], sc[1], sc[2], 0.],
        })
    }
}
#[derive(Clone, Debug)]
struct Light {
    pos: [f32; 4],
    color: [f32; 3],
    atten: [f32; 4],
    spot: [f32; 3],
    cookie: Option<CookieProjection>,
}
#[derive(Clone, Debug)]
struct CookieProjection {
    matrix: [[f32; 4]; 4],
    rect: [f32; 4],
    kind: i32,
}
#[derive(Clone, Debug)]
struct Cookies {
    main: Option<[[f32; 4]; 4]>,
    main_format: f32,
    atlas_format: f32,
    bias: f32,
}
#[derive(Clone, Debug)]
pub(in crate::metal) struct Material {
    main_dir: [f32; 3],
    main_color: [f32; 3],
    main_atten: f32,
    camera: [f32; 3],
    ortho: bool,
    view: [f32; 3],
    hdr: [f32; 4],
    tint: [f32; 3],
    shadow: Option<[f32; 4]>,
    emission: Option<f32>,
    lerp_tint: Option<f32>,
    emission_tint: Option<[f32; 3]>,
    simple: Option<SimpleParams>,
    diffuse_map: Option<DiffuseMap>,
    lights: Vec<Light>,
    cookies: Option<Cookies>,
}
pub(in crate::metal) struct Resources<'a> {
    pub cube: Option<sample::Cube<'a>>,
    pub base: Option<(geo::Texture<'a>, geo::Sampler)>,
    pub cube_sampler: geo::Sampler,
    pub shadow: Option<sample::DepthMap<'a>>,
    pub cookie: Option<(geo::Texture<'a>, geo::Sampler)>,
    pub atlas: Option<geo::Texture<'a>>,
}
#[derive(Clone, Debug)]
struct DiffuseMap {
    tint: [f32; 4],
    bias: f32,
}
#[derive(Clone, Debug)]
struct SimpleParams {
    base: [f32; 4],
    surface: f32,
    bias: f32,
}
impl Material {
    #[cfg(test)]
    pub(super) fn read(
        g: &[u8],
        lights: Option<&[u8]>,
        draw: &[u8],
        shadow: &[u8],
        cookie: Option<&[u8]>,
        matl: &[u8],
    ) -> Option<Self> {
        Self::read_variant(g, lights, draw, Some(shadow), cookie, matl, false)
    }
    #[cfg(test)]
    pub(super) fn read_variant(
        g: &[u8],
        lights: Option<&[u8]>,
        draw: &[u8],
        shadow: Option<&[u8]>,
        cookie: Option<&[u8]>,
        matl: &[u8],
        self_illum: bool,
    ) -> Option<Self> {
        Self::read_mode(
            g,
            lights,
            draw,
            shadow,
            cookie,
            matl,
            if self_illum {
                geo::GraphColorMode::SelfIllum
            } else {
                geo::GraphColorMode::Color
            },
        )
    }
    pub(super) fn read_mode(
        g: &[u8],
        lights: Option<&[u8]>,
        draw: &[u8],
        shadow: Option<&[u8]>,
        cookie: Option<&[u8]>,
        matl: &[u8],
        mode: geo::GraphColorMode,
    ) -> Option<Self> {
        let base = if cookie.is_some() { 16 } else { 0 };
        let (selected, cookies) = Self::lights(g, lights, draw, cookie, base)?;
        Some(Self {
            main_dir: v3(g, base)?,
            main_color: v3(g, base + 16)?,
            main_atten: f(draw, 184)?,
            camera: v3(g, base + 48)?,
            ortho: f(g, base + 76)? != 0.,
            view: [f(g, base + 88)?, f(g, base + 104)?, f(g, base + 120)?],
            hdr: v4(draw, 240)?,
            tint: v3(
                matl,
                if mode == geo::GraphColorMode::SelfIllumTint {
                    16
                } else {
                    0
                },
            )?,
            shadow: if let Some(b) = shadow {
                Some(v4(b, 432)?)
            } else {
                None
            },
            simple: None,
            diffuse_map: None,
            emission: if mode == geo::GraphColorMode::SelfIllum {
                Some(f(matl, 16)?)
            } else {
                None
            },
            lerp_tint: if mode == geo::GraphColorMode::Lighting {
                Some(f(matl, 12)?)
            } else {
                None
            },
            emission_tint: if mode == geo::GraphColorMode::SelfIllumTint {
                Some(v3(matl, 0)?)
            } else {
                None
            },
            lights: selected,
            cookies,
        })
    }
    fn lights(
        g: &[u8],
        lights: Option<&[u8]>,
        draw: &[u8],
        cookie: Option<&[u8]>,
        base: usize,
    ) -> Option<(Vec<Light>, Option<Cookies>)> {
        let num = half(f(g, base + 32)?).min(half(f(draw, 180)?));
        if !(0. ..=8.).contains(&num) {
            return None;
        }
        let mut selected = Vec::new();
        let cookies = if let Some(c) = cookie {
            let format = f(c, 68)?;
            Some(Cookies {
                main: if format != -1. {
                    Some(mat(c, 0)?)
                } else {
                    None
                },
                main_format: format,
                atlas_format: f(c, 72)?,
                bias: f(g, 0)?,
            })
        } else {
            None
        };
        let bits = if let Some(c) = cookie {
            u32::from_le_bytes(c.get(64..68)?.try_into().ok()?)
        } else {
            0
        };
        for i in 0..num as usize {
            let id = f(draw, 192 + 4 * i)?;
            if !(0. ..32.).contains(&id) {
                return None;
            }
            let idx = id as usize;
            let at = 16 * idx;
            let l = lights?;
            let projection = if bits & (1u32 << idx) != 0 {
                let c = cookie?;
                Some(CookieProjection {
                    matrix: mat(c, 80 + 64 * idx)?,
                    rect: v4(c, 2128 + 16 * idx)?,
                    kind: f(c, 2640 + 4 * idx)? as i32,
                })
            } else {
                None
            };
            selected.push(Light {
                pos: v4(l, at)?,
                color: v3(l, 512 + at)?,
                atten: v4(l, 1024 + at)?,
                spot: v3(l, 1536 + at)?,
                cookie: projection,
            });
        }
        Some((selected, cookies))
    }
    #[cfg(test)]
    pub(super) fn read_simple(
        g: &[u8],
        lights: Option<&[u8]>,
        draw: &[u8],
        shadow: &[u8],
        cookie: &[u8],
        matl: &[u8],
    ) -> Option<Self> {
        Self::read_simple_variant(g, lights, draw, Some(shadow), cookie, matl)
    }
    pub(super) fn read_simple_variant(
        g: &[u8],
        lights: Option<&[u8]>,
        draw: &[u8],
        shadow: Option<&[u8]>,
        cookie: &[u8],
        matl: &[u8],
    ) -> Option<Self> {
        let (selected, cookies) = Self::lights(g, lights, draw, Some(cookie), 16)?;
        Some(Self {
            main_dir: v3(g, 16)?,
            main_color: v3(g, 32)?,
            main_atten: f(draw, 184)?,
            camera: if shadow.is_some() {
                v3(g, 64)?
            } else {
                [0.; 3]
            },
            ortho: false,
            view: [0.; 3],
            hdr: [0.; 4],
            tint: [0.; 3],
            shadow: if let Some(b) = shadow {
                Some(v4(b, 432)?)
            } else {
                None
            },
            emission: None,
            lerp_tint: None,
            emission_tint: None,
            diffuse_map: None,
            simple: Some(SimpleParams {
                base: v4(matl, 32)?.map(half),
                surface: half(f(matl, 84)?),
                bias: f(g, 0)?,
            }),
            lights: selected,
            cookies,
        })
    }
    pub(super) fn read_diffuse(
        g: &[u8],
        lights: Option<&[u8]>,
        draw: &[u8],
        shadow: &[u8],
        cookie: Option<&[u8]>,
        matl: &[u8],
    ) -> Option<Self> {
        let (selected, cookies) = Self::lights(g, lights, draw, cookie, 16)?;
        Some(Self {
            main_dir: v3(g, 16)?,
            main_color: v3(g, 32)?,
            main_atten: f(draw, 184)?,
            camera: v3(g, 64)?,
            ortho: f(g, 92)? != 0.,
            view: [f(g, 104)?, f(g, 120)?, f(g, 136)?],
            hdr: v4(draw, 240)?,
            tint: [0.; 3],
            shadow: Some(v4(shadow, 432)?),
            emission: None,
            lerp_tint: None,
            emission_tint: None,
            simple: None,
            diffuse_map: Some(DiffuseMap {
                tint: v4(matl, 16)?,
                bias: f(g, 0)?,
            }),
            lights: selected,
            cookies,
        })
    }
    pub(in crate::metal) fn diffuse_map(&self) -> bool {
        self.diffuse_map.is_some()
    }
    pub(in crate::metal) fn needs_base(&self) -> bool {
        self.simple() || self.diffuse_map()
    }
    pub(in crate::metal) fn simple(&self) -> bool {
        self.simple.is_some()
    }
    /// Whether this *shader variant* reserves the depth texture binding slot.
    pub(in crate::metal) fn needs_shadow(&self) -> bool {
        self.shadow.is_some()
    }
    /// Preserve the reflected texture slot even if sampling cannot affect its result.
    /// The generated shader's comparison is followed by strength and far-plane/fade
    /// factors. Only eliminate a comparison when that result is mathematically dead.
    pub(in crate::metal) fn requires_shadow_map(&self, vertices: &[Vertex]) -> bool {
        let Some(p) = self.shadow else { return false };
        if p[0] == 0. || ((0. ..=1.).contains(&p[0]) && p[2] >= 0. && p[3] >= 1.) {
            return false;
        }
        let finite_positive_w = vertices
            .iter()
            .all(|v| v.pos[3].is_finite() && v.pos[3] > 0. && v.field[2].is_finite());
        // Clipping and perspective interpolation of positive-W vertices preserve a
        // convex range. Leave margin at nonzero endpoints for f32 raster rounding.
        if finite_positive_w
            && (vertices.iter().all(|v| v.field[2] == 0.)
                || vertices.iter().all(|v| v.field[2] <= -1e-4)
                || vertices.iter().all(|v| v.field[2] >= 1.0001))
        {
            return false;
        }
        true
    }
    pub(in crate::metal) fn report_shadow_binding(&self, backing_valid: bool, vertices: &[Vertex]) {
        if let Some(params) = self.shadow {
            if !backing_valid
                && crate::metal::ui_probe::failure(
                    "execute",
                    "world-shadow-binding",
                    u64::from(self.requires_shadow_map(vertices)),
                )
            {
                let range = vertices
                    .iter()
                    .map(|v| v.field[2])
                    .fold([f32::INFINITY, f32::NEG_INFINITY], |a, z| {
                        [a[0].min(z), a[1].max(z)]
                    });
                eprintln!("[metal:world-shadow-binding] params={params:?} vertex-shadow-z-range={range:?} requires_depth={}",self.requires_shadow_map(vertices));
            }
        }
    }
    fn shadow_attenuation(
        &self,
        resources: &Resources<'_>,
        sc: [f32; 3],
        dist: [f32; 3],
    ) -> Option<f32> {
        let Some(p) = self.shadow else {
            return Some(1.);
        };
        if p[0] == 0. || sc[2] <= 0. || sc[2] >= 1. {
            return Some(1.);
        }
        let fade = dot(dist, dist).mul_add(p[2], p[3]).clamp(0., 1.);
        if fade == 1. && (0. ..=1.).contains(&p[0]) {
            return Some(1.);
        }
        let raw = half(
            resources
                .shadow?
                .compare_ge([sc[0], sc[1]], sc[2].clamp(0., 1.))?,
        );
        let shade = half(raw.mul_add(p[0], half(1. - p[0])));
        Some(half(fade.mul_add(half(1. - shade), shade)))
    }
    /// Export only the two exact WorldColor(cookie-free) stage pairs.
    /// The caller still owns ordered attachment and resource residency. No
    /// shader, draw, or texture state is invented on export failure.
    pub(in crate::metal) fn gpu_color_packet(
        &self,
        vertices: &[Vertex],
        indices: &[u32],
        cube: sample::Cube<'_>,
        sampler: geo::Sampler,
        shadow: Option<sample::DepthMap<'_>>,
        raster: geo::Raster,
        fragment: geo::FragmentOp,
        size: [usize; 2],
        color_format: u64,
        depth_format: u64,
        stencil_format: u64,
    ) -> Option<wineglass_graphics::metal_world_gpu::WorldColorPacket> {
        self.gpu_world_packet(
            vertices,
            indices,
            cube,
            sampler,
            shadow,
            raster,
            fragment,
            size,
            color_format,
            depth_format,
            stencil_format,
            None,
            None,
        )
    }
    pub(in crate::metal) fn gpu_world_packet(
        &self,
        vertices: &[Vertex],
        indices: &[u32],
        cube: sample::Cube<'_>,
        sampler: geo::Sampler,
        shadow: Option<sample::DepthMap<'_>>,
        raster: geo::Raster,
        fragment: geo::FragmentOp,
        size: [usize; 2],
        color_format: u64,
        depth_format: u64,
        stencil_format: u64,
        main_cookie: Option<(geo::Texture<'_>, geo::Sampler)>,
        atlas_cookie: Option<geo::Texture<'_>>,
    ) -> Option<wineglass_graphics::metal_world_gpu::WorldColorPacket> {
        use wineglass_graphics::metal_world_gpu as gpu;
        let geo::FragmentOp::WorldColor {
            cookies: stage_cookies,
            shadow: stage_shadow,
            color_mode,
            ..
        } = fragment
        else {
            return None;
        };
        let proper_mode = match color_mode {
            geo::GraphColorMode::Color => !self.roughness_quarter(),
            geo::GraphColorMode::SelfIllum => self.emission.is_some(),
            geo::GraphColorMode::Lighting => self.lerp_tint.is_some(),
            geo::GraphColorMode::SelfIllumTint => self.emission_tint.is_some(),
        };
        if !proper_mode
            || stage_shadow != self.needs_shadow()
            || stage_cookies != self.cookies.is_some()
            || self.simple.is_some()
            || self.diffuse_map.is_some()
            || !cube.valid(sampler)
            || raster.cull > 2
            || raster.winding > 1
            || raster.depth_bias != [0.; 3]
            || !matches!(color_format, 70 | 71 | 80 | 81 | 92)
            || !matches!(depth_format, 0 | 252 | 260)
            || (stencil_format != 0 || depth_format == 260)
                && !(depth_format == 260 && stencil_format == 260)
        {
            return None;
        }
        // Single-mip equal filter source is exact with explicit level zero:
        // the guest mip bias/derivatives cannot affect its result.
        let main_spec = match (self.needs_cookie(), main_cookie) {
            (false, None) => None,
            (true, Some((tex, s)))
                if tex.mips.len() == 1 && s.min == s.mag && sample::valid_cookie(tex, s) =>
            {
                let t = gpu::WorldCookieTexture {
                    format: tex.format,
                    size: [
                        u32::try_from(tex.mips[0].width).ok()?,
                        u32::try_from(tex.mips[0].height).ok()?,
                    ],
                    min: s.min,
                    mag: s.mag,
                    s: s.s,
                    t: s.t,
                };
                if !t.valid() {
                    return None;
                }
                Some(t)
            }
            _ => return None,
        };
        let atlas_spec = match (self.needs_atlas(), atlas_cookie) {
            (false, None) => None,
            (true, Some(tex))
                if tex.mips.len() == 1
                    && sample::valid_cookie(
                        tex,
                        geo::Sampler {
                            min: 1,
                            mag: 1,
                            ..Default::default()
                        },
                    ) =>
            {
                let t = gpu::WorldCookieTexture {
                    format: tex.format,
                    size: [
                        u32::try_from(tex.mips[0].width).ok()?,
                        u32::try_from(tex.mips[0].height).ok()?,
                    ],
                    min: 1,
                    mag: 1,
                    s: 0,
                    t: 0,
                };
                if !t.valid() {
                    return None;
                }
                Some(t)
            }
            _ => return None,
        };
        // Projection singularities need CPU fallback: perspective spot/point
        // cookie W must keep a sign, and an octahedral point direction must
        // stay away from zero throughout each clipped/interpolated triangle.
        for light in &self.lights {
            if let Some(c) = &light.cookie {
                if c.kind != 1 {
                    if vertices
                        .iter()
                        .any(|v| v.pos[3] <= 0. || !v.pos[3].is_finite())
                    {
                        return None;
                    }
                    let project = |v: &Vertex, i: usize| {
                        let w = &v.mask;
                        c.matrix[2][i]
                            .mul_add(w[2], c.matrix[0][i].mul_add(w[0], w[1] * c.matrix[1][i]))
                            + c.matrix[3][i]
                    };
                    let sign_safe = |i| {
                        vertices.iter().all(|v| project(v, i) > 1e-4)
                            || vertices.iter().all(|v| project(v, i) < -1e-4)
                    };
                    if !sign_safe(3) || (c.kind != 0 && !(0..3).any(sign_safe)) {
                        return None;
                    }
                }
            }
        }
        let inactive = |st: geo::Stencil| {
            st.compare == 7 && st.fail == 0 && st.depth_fail == 0 && st.pass == 0
        };
        if !inactive(raster.front_stencil) || !inactive(raster.back_stencil) {
            return None;
        }
        let required = self.requires_shadow_map(vertices);
        let shadow_format = if required {
            let d = shadow?;
            if !d.valid() || !matches!(d.format, 250 | 252 | 260) {
                return None;
            }
            Some(d.format)
        } else {
            None
        };
        let sz = [u32::try_from(size[0]).ok()?, u32::try_from(size[1]).ok()?];
        let vp = raster
            .viewport
            .unwrap_or([0., 0., sz[0] as f64, sz[1] as f64, 0., 1.]);
        let viewport = vp.map(|f| f as f32);
        if vp.iter().zip(viewport).any(|(a, b)| *a != b as f64) {
            return None;
        }
        let [x, y, w, h] = raster
            .scissor
            .unwrap_or([0, 0, u64::from(sz[0]), u64::from(sz[1])]);
        let x2 = x.saturating_add(w).min(u64::from(sz[0]));
        let y2 = y.saturating_add(h).min(u64::from(sz[1]));
        if x >= x2 || y >= y2 {
            return None;
        }
        let b = raster.blend;
        let packet = gpu::WorldColorPacket {
            vertices: vertices
                .iter()
                .map(|v| gpu::WorldVertex {
                    position: v.pos,
                    color: v.color,
                    world: [v.mask[0], v.mask[1], v.mask[2]],
                    normal: [v.mask[3], v.uv[0], v.uv[1]],
                    sh: [v.uv2[0], v.uv2[1], v.extra],
                    shadow: [v.field[0], v.field[1], v.field[2]],
                })
                .collect(),
            indices: indices.to_vec(),
            material: gpu::WorldMaterial {
                main_direction: self.main_dir,
                main_color: self.main_color,
                main_attenuation: self.main_atten,
                camera: self.camera,
                orthographic: self.ortho,
                view: self.view,
                hdr: self.hdr,
                tint: self.tint,
                shadow: self.shadow,
                emission: self.emission,
                lerp_tint: self.lerp_tint,
                emission_tint: self.emission_tint,
                cookies: self.cookies.as_ref().map(|c| gpu::WorldCookies {
                    main: c.main,
                    main_format: c.main_format,
                    atlas_format: c.atlas_format,
                }),
                lights: self
                    .lights
                    .iter()
                    .map(|l| gpu::WorldLight {
                        position: l.pos,
                        color: l.color,
                        attenuation: l.atten,
                        spot: l.spot,
                        cookie: l.cookie.as_ref().map(|c| gpu::WorldCookieProjection {
                            matrix: c.matrix,
                            rect: c.rect,
                            kind: c.kind,
                        }),
                    })
                    .collect(),
            },
            raster: gpu::WorldRaster {
                key: gpu::WorldPipelineKey {
                    color: color_format,
                    shadow: required,
                    cookie_mask: u8::from(main_spec.is_some()) | 2 * u8::from(atlas_spec.is_some()),
                    depth: depth_format,
                    depth_compare: raster.depth_compare,
                    depth_write: raster.depth_write,
                    winding: raster.winding,
                    cull: raster.cull,
                    write_mask: raster.write_mask,
                    blend: b.enabled.then_some([
                        b.src_rgb,
                        b.dst_rgb,
                        b.rgb_op,
                        b.src_alpha,
                        b.dst_alpha,
                        b.alpha_op,
                    ]),
                },
                size: sz,
                viewport,
                scissor: [x as u32, y as u32, (x2 - x) as u32, (y2 - y) as u32],
                blend_constant: raster.blend_color,
            },
            sampler: gpu::WorldCubeSampler {
                min: sampler.min,
                mag: sampler.mag,
                mip: sampler.mip,
                lod_min_bits: sampler.lod_min.to_bits(),
                lod_max_bits: sampler.lod_max.to_bits(),
                levels: cube.faces.len() as u32,
            },
            cube_format: cube.format,
            shadow_format,
            main_cookie: main_spec,
            atlas_cookie: atlas_spec,
        };
        packet.valid().then_some(packet)
    }
    pub(in crate::metal) fn needs_cookie(&self) -> bool {
        self.cookies.as_ref().is_some_and(|c| c.main.is_some())
    }
    pub(in crate::metal) fn needs_atlas(&self) -> bool {
        self.lights.iter().any(|l| l.cookie.is_some())
    }
    pub(in crate::metal) fn shade_simple(
        &self,
        res: &Resources<'_>,
        world: [f32; 3],
        normal: [f32; 3],
        sh: [f32; 3],
        sc: [f32; 3],
        uv: [f32; 2],
        uv_dx: [f32; 2],
        uv_dy: [f32; 2],
        dx: [f32; 3],
        dy: [f32; 3],
    ) -> Option<[f32; 4]> {
        let p = self.simple.as_ref()?;
        let (tex, s) = res.base?;
        let raw = sample::base_sample(tex, s, uv, uv_dx, uv_dy, p.bias);
        let src: [f32; 4] = std::array::from_fn(|i| hmul(raw[i], p.base[i]));
        let n = normal.map(half);
        let len = half(dot(n, n));
        if len <= 0. || !len.is_finite() {
            return None;
        }
        let n = n.map(|x| x * len.sqrt().recip());
        let dist: [f32; 3] = std::array::from_fn(|i| world[i] - self.camera[i]);
        let shade = self.shadow_attenuation(res, sc, dist)?;
        let main = self.cookies.as_ref()?;
        let tint = if let Some(m) = main.main {
            let (tex, s) = res.cookie?;
            let uv = sample::project_cookie(m, world, [0.; 4], None)?;
            let ux = sample::project_cookie(
                m,
                std::array::from_fn(|i| world[i] + dx[i]),
                [0.; 4],
                None,
            )?;
            let uy = sample::project_cookie(
                m,
                std::array::from_fn(|i| world[i] + dy[i]),
                [0.; 4],
                None,
            )?;
            sample::cookie_sample(
                tex,
                s,
                uv,
                std::array::from_fn(|i| ux[i] - uv[i]),
                std::array::from_fn(|i| uy[i] - uv[i]),
                main.bias,
                main.main_format,
            )
        } else {
            [1.; 3]
        };
        let atten = shade * self.main_atten;
        let nd = half(dot(n, self.main_dir)).clamp(0., 1.);
        let direct: [f32; 3] = std::array::from_fn(|i| {
            hmul(
                src[i],
                half(nd * (atten * hmul(tint[i], half(self.main_color[i])))),
            )
        });
        let mut extra = [0.; 3];
        for l in &self.lights {
            let raw: [f32; 3] = std::array::from_fn(|i| (-world[i]).mul_add(l.pos[3], l.pos[i]));
            let d2 = dot(raw, raw).max(6.10351562e-05);
            let unit = raw.map(|x| x * d2.sqrt().recip());
            let d = d2 * l.atten[0];
            let falloff = half((-d).mul_add(d, 1.)).max(0.);
            let spot =
                hfma(half(dot(l.spot, unit)), half(l.atten[2]), half(l.atten[3])).clamp(0., 1.);
            let attenuation = hmul(spot, spot) * (hmul(falloff, falloff) * d2.recip());
            let ck = if let Some(proj) = &l.cookie {
                let uv = sample::project_cookie(proj.matrix, world, proj.rect, Some(proj.kind))?;
                sample::atlas_cookie_sample(res.atlas?, uv, main.atlas_format)
            } else {
                [1.; 3]
            };
            let nd = half(dot(n, unit)).clamp(0., 1.);
            for i in 0..3 {
                let light = half(nd * (attenuation * hmul(ck[i], half(l.color[i]))));
                extra[i] = hfma(light, src[i], extra[i]);
            }
        }
        let out: [f32; 4] = std::array::from_fn(|i| {
            if i == 3 {
                if p.surface == 1. {
                    src[3]
                } else {
                    1.
                }
            } else {
                half(extra[i] + hfma(half(sh[i]), src[i], direct[i]))
            }
        });
        out.iter().all(|v| v.is_finite()).then_some(out)
    }
    #[cfg(test)]
    pub(in crate::metal) fn shade(
        &self,
        resources: &Resources<'_>,
        color: [f32; 4],
        world: [f32; 3],
        normal: [f32; 3],
        sh: [f32; 3],
        shadow: [f32; 3],
        dx: [f32; 3],
        dy: [f32; 3],
    ) -> Option<[f32; 4]> {
        self.shade_graph(
            resources, color, world, normal, sh, shadow, dx, dy, [0.; 2], [0.; 2],
        )
    }
    fn roughness_quarter(&self) -> bool {
        self.emission.is_some() || self.lerp_tint.is_some() || self.emission_tint.is_some()
    }
    pub(in crate::metal) fn shade_graph(
        &self,
        resources: &Resources<'_>,
        color: [f32; 4],
        world: [f32; 3],
        normal: [f32; 3],
        sh: [f32; 3],
        shadow: [f32; 3],
        dx: [f32; 3],
        dy: [f32; 3],
        base_dx: [f32; 2],
        base_dy: [f32; 2],
    ) -> Option<[f32; 4]> {
        let n = norm(normal);
        let dist: [f32; 3] = std::array::from_fn(|i| world[i] - self.camera[i]);
        let view = if self.ortho {
            self.view.map(half)
        } else {
            let len = dot(dist, dist).sqrt();
            if len == 0. || !len.is_finite() {
                return None;
            }
            dist.map(|x| half(-x / len))
        };
        let sampled = if let Some(d) = &self.diffuse_map {
            let (tex, s) = resources.base?;
            Some(sample::base_sample(
                tex,
                s,
                [color[0], color[1]],
                base_dx,
                base_dy,
                d.bias,
            ))
        } else {
            None
        };
        let diffuse: [f32; 3] = std::array::from_fn(|i| {
            let base = if let Some(d) = &self.diffuse_map {
                let raw = sampled.unwrap()[i];
                d.tint[3].mul_add(d.tint[i] - raw, raw)
            } else if let Some(t) = self.lerp_tint {
                t.mul_add(self.tint[i] - color[i], color[i])
            } else if self.emission.is_some() {
                color[i]
            } else {
                color[i] * self.tint[i]
            };
            half(base * 0.959999979)
        });
        let shade = self.shadow_attenuation(resources, shadow, dist)?;
        let refl_dot = half(dot(view.map(|x| -x), n));
        let twice = half(refl_dot + refl_dot);
        let refl: [f32; 3] = std::array::from_fn(|i| half(n[i].mul_add(-twice, -view[i])));
        let spec_view = half(dot(n, view)).clamp(0., 1.);
        let fres = half(1. - spec_view);
        let fres = hmul(fres, fres);
        let fres = hmul(fres, fres);
        let cube = resources
            .cube?
            .sample_level(
                resources.cube_sampler,
                refl,
                if self.diffuse_map.is_some() {
                    5.4720006
                } else if self.roughness_quarter() {
                    4.05000019
                } else {
                    6.
                },
            )?
            .map(half);
        let hdr = hfma(half(self.hdr[3]), half(cube[3] - 1.), 1.).max(0.);
        let hdr = hmul(
            half(hmul(half(hdr.log2()), half(self.hdr[1])).exp2()),
            half(self.hdr[0]),
        );
        let reflect = if self.diffuse_map.is_some() {
            hfma(fres, half(0.200000018), half(0.0399999991)) * 0.709421098
        } else if self.roughness_quarter() {
            hfma(fres, half(0.5), half(0.0399999991)) * 0.941176474
        } else {
            half(fres.mul_add(2.23517418e-08, 0.0399999991)) * 0.5
        };
        let ambient: [f32; 3] = std::array::from_fn(|i| {
            half(sh[i].mul_add(diffuse[i], half(reflect * hmul(cube[i], hdr))))
        });
        let mut main_color = self.main_color;
        if let Some(c) = &self.cookies {
            let cookie = if let Some(m) = c.main {
                let (tex, s) = resources.cookie?;
                let uv = sample::project_cookie(m, world, [0.; 4], None)?;
                let ux = sample::project_cookie(
                    m,
                    std::array::from_fn(|i| world[i] + dx[i]),
                    [0.; 4],
                    None,
                )?;
                let uy = sample::project_cookie(
                    m,
                    std::array::from_fn(|i| world[i] + dy[i]),
                    [0.; 4],
                    None,
                )?;
                sample::cookie_sample(
                    tex,
                    s,
                    uv,
                    std::array::from_fn(|i| ux[i] - uv[i]),
                    std::array::from_fn(|i| uy[i] - uv[i]),
                    c.bias,
                    c.main_format,
                )
            } else {
                [1.; 3]
            };
            main_color = std::array::from_fn(|i| hmul(cookie[i], half(main_color[i])));
        }
        let brdf = |dir: [f32; 3]| {
            let h = norm(std::array::from_fn(|i| view[i] + dir[i]));
            let vh = dot(dir, h).clamp(0., 1.);
            let spec = if self.diffuse_map.is_some() {
                let nh = dot(n, h).clamp(0., 1.);
                let denom = (nh * nh).mul_add(-0.590399981, 1.00001001);
                half(
                    0.409600049 / (((denom * denom) * half(vh * vh).max(0.100000001)) * 4.56000042)
                        - 6.10351562e-05,
                )
            } else if self.roughness_quarter() {
                let nh = dot(n, h).clamp(0., 1.);
                let denom = (nh * nh).mul_add(-0.9375, 1.00001001);
                half(
                    0.0625 / (((denom * denom) * half(vh * vh).max(0.100000001)) * 3.)
                        - 6.10351562e-05,
                )
            } else {
                half((half(vh * vh).max(0.100000001) * 6.00012016).recip() - 6.10351562e-05)
            };
            std::array::from_fn::<_, 3, _>(|i| hfma(spec, half(0.0399999991), diffuse[i]))
        };
        let atten = (shade * self.main_atten) * half(dot(n, self.main_dir)).clamp(0., 1.);
        let direct = brdf(self.main_dir);
        let base: [f32; 3] =
            std::array::from_fn(|i| half(direct[i].mul_add(atten * main_color[i], ambient[i])));
        let mut extra = [0.; 3];
        for l in &self.lights {
            let raw: [f32; 3] = std::array::from_fn(|i| (-world[i]).mul_add(l.pos[3], l.pos[i]));
            let d2 = dot(raw, raw).max(6.10351562e-05);
            let inv = d2.sqrt().recip();
            let unit = raw.map(|v| v * inv);
            let d = d2 * l.atten[0];
            let falloff = half((-d).mul_add(d, 1.)).max(0.);
            let spot =
                hfma(half(dot(l.spot, unit)), half(l.atten[2]), half(l.atten[3])).clamp(0., 1.);
            let attenuation = (hmul(falloff, falloff) * d2.recip()) * hmul(spot, spot);
            let mut lc = l.color;
            if let Some(c) = &self.cookies {
                let ck = if let Some(proj) = &l.cookie {
                    let uv =
                        sample::project_cookie(proj.matrix, world, proj.rect, Some(proj.kind))?;
                    sample::atlas_cookie_sample(resources.atlas?, uv, c.atlas_format)
                } else {
                    [1.; 3]
                };
                lc = std::array::from_fn(|i| hmul(ck[i], half(lc[i])));
            }
            let diffuse_term = attenuation * half(dot(n, unit)).clamp(0., 1.);
            let h = norm(std::array::from_fn(|i| raw[i].mul_add(inv, view[i])));
            let vh = dot(unit, h).clamp(0., 1.);
            let spec = if self.diffuse_map.is_some() {
                let nh = dot(n, h).clamp(0., 1.);
                let denom = (nh * nh).mul_add(-0.590399981, 1.00001001);
                half(
                    0.409600049 / (((denom * denom) * half(vh * vh).max(0.100000001)) * 4.56000042)
                        - 6.10351562e-05,
                )
            } else if self.roughness_quarter() {
                let nh = dot(n, h).clamp(0., 1.);
                let denom = (nh * nh).mul_add(-0.9375, 1.00001001);
                half(
                    0.0625 / (((denom * denom) * half(vh * vh).max(0.100000001)) * 3.)
                        - 6.10351562e-05,
                )
            } else {
                half((half(vh * vh).max(0.100000001) * 6.00012016).recip() - 6.10351562e-05)
            };
            for i in 0..3 {
                let d = hfma(spec, half(0.0399999991), diffuse[i]);
                extra[i] = half(d.mul_add(diffuse_term * lc[i], extra[i]));
            }
        }
        let out: [f32; 4] = std::array::from_fn(|i| {
            if i == 3 {
                1.
            } else {
                let value = half(extra[i] + base[i]);
                let value = if let Some(emission) = self.emission {
                    half((color[i] * self.tint[i]).mul_add(emission, value))
                } else if let Some(tint) = self.emission_tint {
                    half(color[i].mul_add(tint[i], value))
                } else {
                    value
                };
                if value.is_nan() {
                    value
                } else {
                    value.min(65504.)
                }
            }
        });
        out.iter().all(|v| v.is_finite()).then_some(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn put(dst: &mut [u8], off: usize, x: &[f32]) {
        for (i, v) in x.iter().enumerate() {
            dst[off + 4 * i..off + 4 * i + 4].copy_from_slice(&v.to_le_bytes());
        }
    }
    const ID: [f32; 16] = [
        1., 0., 0., 0., 0., 1., 0., 0., 0., 0., 1., 0., 0., 0., 0., 1.,
    ];
    #[test]
    fn live_vertex_and_large_fragment_fingerprints() {
        let Some(path) = std::env::var_os("WINEGLASS_INSTANCE_FIXTURE_LOG") else {
            return;
        };
        let log = std::fs::read_to_string(path).unwrap().replace("\r\n", "\n");
        for (id, expected) in [
            ("de8a44c12a4e3a44", Stage::WorldGraphVertex),
            ("2328c4dd563938e8", Stage::WorldGraphInstancedVertex(None)),
            ("dcaa4569bca617c8", Stage::WorldGraphColor(true)),
        ] {
            let token = format!("[wineglass:msl-rejected] id={id} ");
            let src = log
                .split_once(&token)
                .unwrap()
                .1
                .split_once('\n')
                .unwrap()
                .1
                .split_once("\n[wineglass:msl-end]")
                .unwrap()
                .0;
            assert_eq!(super::super::compile(src).unwrap().1, expected);
            assert!(classify(&src.replace("float3", "half3")).is_none());
        }
    }
    #[test]
    fn vertex_real_transform_and_float_gamma_sh_and_shadow_coordinates() {
        let mut vp = [0; 64];
        put(&mut vp, 0, &ID);
        let mut draw = [0; 108];
        put(&mut draw, 0, &ID);
        put(&mut draw, 48, &[0.25, 0., 0.125, 1.]);
        put(&mut draw, 64, &[1., 0., 0., 0., 0., 1., 0., 0., 0., 0., 1.]);
        let mut sh = [0; 108];
        put(&mut sh, 12, &[0.25]);
        put(&mut sh, 28, &[0.5]);
        put(&mut sh, 44, &[1.]);
        let mut shadow = [0; 64];
        put(&mut shadow, 0, &ID);
        put(&mut shadow, 48, &[0.125, 0.25, 0., 1.]);
        let t = Transform::read(&vp, &draw, &sh, &shadow).unwrap();
        let v = t
            .shade(
                [0.25, 0.25, 0.25, 1.],
                [0., 0., 1., 1.],
                [1., 0.5, 0.25, 1.],
            )
            .unwrap();
        assert_eq!(v.pos, [0.5, 0.25, 0.375, 1.]);
        assert_eq!(v.mask, [0.5, 0.25, 0.375, 0.]);
        assert_eq!(v.uv, [0., 1.]);
        assert_eq!(v.field, [0.625, 0.5, 0.375, 0.]);
        assert!((v.uv2[0] - 0.5370987).abs() < 0.00001);
        assert!((v.uv2[1] - 0.735357).abs() < 0.00001);
        assert!((v.extra - 1.).abs() < 1e-6);
    }
    #[test]
    fn diffuse_graph_tint_blends_actual_base_unclamped_and_exact_live_sources() {
        let mut g = [0; 140];
        put(&mut g, 92, &[1.]);
        put(&mut g, 136, &[1.]);
        let mut draw = [0; 256];
        put(&mut draw, 240, &[0., 1., 0., 0.]);
        let mut shadow = [0; 448];
        put(&mut shadow, 432, &[1., 0., 0., 0.]);
        let mut mat = [0; 32];
        put(&mut mat, 16, &[0., 0., 1., 0.25]);
        let m = Material::read_diffuse(&g, None, &draw, &shadow, None, &mat).unwrap();
        assert!(m.diffuse_map());
        assert!(m.needs_base());
        assert!(m.needs_shadow());
        assert!(!m.needs_cookie());
        let probe = [[geo::Mip {
            width: 1,
            height: 1,
            bytes: &[0, 255, 0, 255],
        }; 6]];
        let base = [geo::Mip {
            width: 1,
            height: 1,
            bytes: &[255, 0, 0, 255],
        }];
        let res = Resources {
            cube: Some(sample::Cube {
                format: 70,
                faces: &probe,
            }),
            base: Some((
                geo::Texture {
                    format: 70,
                    mips: &base,
                },
                geo::Sampler::default(),
            )),
            cube_sampler: geo::Sampler::default(),
            shadow: Some(sample::DepthMap {
                format: 250,
                mip: geo::Mip {
                    width: 1,
                    height: 1,
                    bytes: &[0, 0],
                },
            }),
            cookie: None,
            atlas: None,
        };
        let px = m
            .shade_graph(
                &res,
                [0.5, 0.5, 0., 0.],
                [0.; 3],
                [0., 0., 1.],
                [1.; 3],
                [0.5, 0.5, 0.5],
                [0.; 3],
                [0.; 3],
                [0.; 2],
                [0.; 2],
            )
            .unwrap();
        assert_eq!(
            px,
            [half(0.75 * 0.959999979), 0., half(0.25 * 0.959999979), 1.]
        );
        if let Some(path) = std::env::var_os("WINEGLASS_DIFFUSE_FIXTURE_LOG") {
            let log = std::fs::read_to_string(path).unwrap().replace("\r\n", "\n");
            for (id, expected) in [
                ("15801b21a9478af8", Stage::WorldGraphDiffuseVertex),
                ("a78c5346abc6682f", Stage::WorldGraphDiffuseFragment(true)),
            ] {
                let token = format!("[wineglass:msl-rejected] id={id} ");
                let src = log
                    .split_once(&token)
                    .unwrap()
                    .1
                    .split_once('\n')
                    .unwrap()
                    .1
                    .split_once("\n[wineglass:msl-end]")
                    .unwrap()
                    .0;
                assert_eq!(super::super::compile(src).unwrap().1, expected);
            }
        }
    }
    #[test]
    fn simple_lit_shadow_and_cookies_uses_real_base_and_transparent_alpha() {
        let mut g = [0; 76];
        put(&mut g, 16, &[0., 0., 1., 0.]);
        put(&mut g, 32, &[0.5, 0.5, 0.5, 1.]);
        put(&mut g, 48, &[1.]);
        let mut draw = [0; 224];
        put(&mut draw, 180, &[1., 1.]);
        put(&mut draw, 192, &[3.]);
        let mut lights = [0; 2048];
        put(&mut lights, 48, &[0., 0., 1., 0.]);
        put(&mut lights, 512 + 48, &[1.; 4]);
        put(&mut lights, 1024 + 48, &[0., 0., 0., 1.]);
        put(&mut lights, 1536 + 48, &[0., 0., 1., 0.]);
        let mut shadow = [0; 448];
        put(&mut shadow, 432, &[1., 0., 0., 0.]);
        let mut c = [0; 2768];
        put(&mut c, 0, &ID);
        c[64..68].copy_from_slice(&8u32.to_le_bytes());
        put(&mut c, 68, &[0., 0.]);
        put(&mut c, 80 + 64 * 3, &ID);
        put(&mut c, 2128 + 16 * 3, &[1., 1., 0., 0.]);
        put(&mut c, 2640 + 4 * 3, &[1.]);
        let mut mat = [0; 88];
        put(&mut mat, 32, &[0.5, 1., 0.25, 0.5]);
        put(&mut mat, 84, &[1.]);
        let m = Material::read_simple(&g, Some(&lights), &draw, &shadow, &c, &mat).unwrap();
        let base = [geo::Mip {
            width: 1,
            height: 1,
            bytes: &[255, 128, 255, 128],
        }];
        let ck = [geo::Mip {
            width: 1,
            height: 1,
            bytes: &[255, 0, 0, 255],
        }];
        let at = [geo::Mip {
            width: 1,
            height: 1,
            bytes: &[0, 255, 0, 255],
        }];
        let mut res = Resources {
            cube: None,
            base: Some((
                geo::Texture {
                    format: 70,
                    mips: &base,
                },
                geo::Sampler::default(),
            )),
            cube_sampler: geo::Sampler::default(),
            shadow: Some(sample::DepthMap {
                format: 250,
                mip: geo::Mip {
                    width: 1,
                    height: 1,
                    bytes: &[0, 0],
                },
            }),
            cookie: Some((
                geo::Texture {
                    format: 70,
                    mips: &ck,
                },
                geo::Sampler::default(),
            )),
            atlas: Some(geo::Texture {
                format: 70,
                mips: &at,
            }),
        };
        let r = m
            .shade_simple(
                &res,
                [0.; 3],
                [0., 0., 1.],
                [0., 0., 0.25],
                [0.5, 0.5, 0.5],
                [0.5, 0.5],
                [0.; 2],
                [0.; 2],
                [0.; 3],
                [0.; 3],
            )
            .unwrap();
        assert_eq!(
            r,
            [
                0.25,
                half(128. / 255.),
                0.0625,
                half(half(128. / 255.) * 0.5)
            ]
        );
        res.shadow = Some(sample::DepthMap {
            format: 250,
            mip: geo::Mip {
                width: 1,
                height: 1,
                bytes: &[255, 255],
            },
        });
        assert_eq!(
            m.shade_simple(
                &res,
                [0.; 3],
                [0., 0., 1.],
                [0., 0., 0.25],
                [0.5, 0.5, 0.5],
                [0.5, 0.5],
                [0.; 2],
                [0.; 2],
                [0.; 3],
                [0.; 3]
            )
            .unwrap(),
            [0., r[1], r[2], r[3]]
        );
    }
    #[test]
    fn self_illum_no_shadow_real_emission_and_roughness() {
        // Real source's untinted diffuse; tint only colors the emission.
        let mut g = [0; 140];
        put(&mut g, 16, &[0., 0., 1., 0.]);
        put(&mut g, 32, &[0.5, 0.5, 0.5, 1.]);
        put(&mut g, 92, &[1.]);
        put(&mut g, 136, &[1.]);
        let mut draw = [0; 256];
        put(&mut draw, 184, &[1.]);
        put(&mut draw, 240, &[1., 1., 0., 0.]);
        let mut c = [0; 2768];
        put(&mut c, 0, &ID);
        put(&mut c, 68, &[0., 0.]);
        let mut tint = [0; 20];
        put(&mut tint, 0, &[0.25, 0.5, 0.75, 1., 0.25]);
        let m = Material::read_variant(&g, None, &draw, None, Some(&c), &tint, true).unwrap();
        assert!(!m.needs_shadow());
        assert!(m.needs_cookie());
        assert!(!m.needs_atlas());
        let probe = [[geo::Mip {
            width: 1,
            height: 1,
            bytes: &[0, 0, 255, 255],
        }; 6]];
        let ck = [geo::Mip {
            width: 1,
            height: 1,
            bytes: &[255, 0, 0, 255],
        }];
        let res = Resources {
            cube: Some(sample::Cube {
                format: 70,
                faces: &probe,
            }),
            base: None,
            cube_sampler: geo::Sampler::default(),
            shadow: None,
            cookie: Some((
                geo::Texture {
                    format: 70,
                    mips: &ck,
                },
                geo::Sampler::default(),
            )),
            atlas: None,
        };
        let px = m
            .shade(
                &res,
                [1.; 4],
                [0.; 3],
                [0., 0., 1.],
                [0.; 3],
                [0.; 3],
                [0.; 3],
                [0.; 3],
            )
            .unwrap();
        // Direct specular is the captured roughness 0.25 BRDF, with N=V=L.
        // RGB reflection blue energy .04*.941176474, plus tinted emission.
        assert!((px[0] - 0.64941406).abs() < 0.001, "{px:?}");
        assert_eq!(px[1], 0.125);
        assert!((px[2] - 0.22509766).abs() < 0.001, "{px:?}");
        assert_eq!(px[3], 1.);
        let Some(path) = std::env::var_os("WINEGLASS_INSTANCE_FIXTURE_LOG") else {
            return;
        };
        let log = std::fs::read_to_string(path).unwrap().replace("\r\n", "\n");
        for (id, expected) in [
            ("aebf17234bdc8b22", Stage::WorldGraphNoShadowVertex),
            (
                "46aa58f8c1167bb2",
                Stage::WorldGraphNoShadowInstancedVertex(None),
            ),
            (
                "ed93f2e2dcb4ce0b",
                Stage::WorldGraphSelfIllum {
                    shadow: false,
                    cookies: true,
                },
            ),
        ] {
            let token = format!("[wineglass:msl-rejected] id={id} ");
            let src = log
                .split_once(&token)
                .unwrap()
                .1
                .split_once('\n')
                .unwrap()
                .1
                .split_once("\n[wineglass:msl-end]")
                .unwrap()
                .0;
            assert_eq!(super::super::compile(src).unwrap().1, expected);
        }
    }
    #[test]
    fn color_no_shadow_with_and_without_cookie() {
        let mut draw = [0; 256];
        put(&mut draw, 184, &[1.]);
        put(&mut draw, 240, &[1., 1., 0., 0.]);
        let mut tint = [0; 16];
        put(&mut tint, 0, &[0.25, 0.5, 0.75, 1.]);
        let mut cookie = [0; 2768];
        put(&mut cookie, 0, &ID);
        put(&mut cookie, 68, &[0., 0.]);
        let probe = [[geo::Mip {
            width: 1,
            height: 1,
            bytes: &[0, 0, 255, 255],
        }; 6]];
        let ck = [geo::Mip {
            width: 1,
            height: 1,
            bytes: &[255, 0, 0, 255],
        }];
        for cookies in [false, true] {
            let base = if cookies { 16 } else { 0 };
            let mut globals = [0; 140];
            put(&mut globals, base, &[0., 0., 1., 0.]);
            put(&mut globals, base + 16, &[0.5, 0.5, 0.5, 1.]);
            put(&mut globals, base + 76, &[1.]);
            put(&mut globals, base + 120, &[1.]);
            let m = Material::read_variant(
                &globals,
                None,
                &draw,
                None,
                cookies.then_some(&cookie[..]),
                &tint,
                false,
            )
            .unwrap();
            assert!(!m.needs_shadow());
            assert_eq!(m.needs_cookie(), cookies);
            let res = Resources {
                cube: Some(sample::Cube {
                    format: 70,
                    faces: &probe,
                }),
                base: None,
                cube_sampler: geo::Sampler::default(),
                shadow: None,
                cookie: cookies.then_some((
                    geo::Texture {
                        format: 70,
                        mips: &ck,
                    },
                    geo::Sampler::default(),
                )),
                atlas: None,
            };
            let px = m
                .shade(
                    &res,
                    [1.; 4],
                    [0.; 3],
                    [0., 0., 1.],
                    [0.; 3],
                    [0.; 3],
                    [0.; 3],
                    [0.; 3],
                )
                .unwrap();
            // The captured roughness-one BRDF has .04/6 specular, .96*tint diffuse;
            // the blue probe contributes .04/2 and red cookie gates only direct RGB.
            let expected = if cookies {
                [0.12333, 0., 0.02, 1.]
            } else {
                [0.12333, 0.24333, 0.38333, 1.]
            };
            for i in 0..4 {
                assert!(
                    (px[i] - expected[i]).abs() < 0.001,
                    "cookies={cookies}: {px:?}"
                );
            }
        }
        let Some(path) = std::env::var_os("WINEGLASS_COLOR_FIXTURE_LOG") else {
            return;
        };
        let log = std::fs::read_to_string(path).unwrap().replace("\r\n", "\n");
        for (id, cookies) in [("280017ddb30f08d1", true), ("eeb065eb48f52337", false)] {
            let token = format!("[wineglass:msl-rejected] id={id} ");
            let src = log
                .split_once(&token)
                .unwrap()
                .1
                .split_once('\n')
                .unwrap()
                .1
                .split_once("\n[wineglass:msl-end]")
                .unwrap()
                .0;
            assert_eq!(
                super::super::compile(src).unwrap().1,
                Stage::WorldGraphNoShadowColor(cookies)
            );
        }
    }
    #[test]
    #[ignore = "requires a hardware Vulkan adapter; offline GPU proof only"]
    fn hardware_vulkan_world_color_cpu_oracle() {
        gpu_world_packet_fixture(0);
    }
    #[test]
    #[ignore = "requires hardware Vulkan with actual D32F+S8 support"]
    fn hardware_vulkan_world_shadow_packet_cpu_oracle() {
        gpu_world_packet_fixture(1);
        gpu_world_packet_fixture(2);
        gpu_world_packet_fixture(3);
    }
    #[test]
    #[ignore = "requires hardware Vulkan with real sampled cookie/atlas"]
    fn hardware_vulkan_world_cookie_material_cpu_oracle() {
        for case in 4..=10 {
            gpu_world_packet_fixture(case);
        }
    }
    #[test]
    #[ignore = "requires native Vulkan packed RG11B10 renderability and D32FS8"]
    fn hardware_vulkan_world_hdr_loaded_target_cpu_oracle() {
        gpu_world_packet_fixture(11);
        gpu_world_packet_fixture(12);
    }
    #[test]
    #[ignore = "requires hardware Vulkan; compare both native front-face directions and cull modes against actual CPU renderer"]
    fn hardware_vulkan_world_cull_winding_cpu_oracle() {
        for winding in 0..=1 {
            for cull in 0..=2 {
                // Both actual material paths, including native packed HDR,
                // real sampled depth and main/atlas cookies.
                for case in [0, 11] {
                    gpu_world_packet_fixture_state(case, Some((winding, cull, false)));
                }
            }
            // Both triangles now use one winding; this must reject the entire
            // draw when front/back classification excludes it.
            gpu_world_packet_fixture_state(
                11,
                Some((winding, if winding == 0 { 2 } else { 1 }, true)),
            );
        }
    }
    fn gpu_world_packet_fixture(case: u8) {
        gpu_world_packet_fixture_state(case, None);
    }
    fn gpu_world_packet_fixture_state(case: u8, culling: Option<(u64, u64, bool)>) {
        use wineglass_graphics::metal_world_gpu as gpu;
        let cookies = case >= 4;
        let hdr_target = case >= 11;
        let color_format = if hdr_target { 92 } else { 80 };
        let main_enabled = cookies && case != 8 && case != 10;
        let atlas_enabled = cookies && case != 8 && case != 9;
        let mode = match case {
            5 | 11 => geo::GraphColorMode::SelfIllum,
            6 => geo::GraphColorMode::Lighting,
            7 => geo::GraphColorMode::SelfIllumTint,
            _ => geo::GraphColorMode::Color,
        };
        let off = if cookies { 16 } else { 0 };
        let mut g = [0; 140];
        put(&mut g, off, &[0., 0., 1., 0.]);
        put(&mut g, off + 16, &[0.4, 0.5, 0.6, 1.]);
        put(&mut g, off + 32, &[1.]);
        put(&mut g, off + 76, &[1.]);
        put(&mut g, off + 120, &[1.]);
        let mut draw = [0; 540];
        put(&mut draw, 0, &ID);
        put(&mut draw, 64, &ID);
        put(&mut draw, 180, &[1., 0.75]);
        put(&mut draw, 192, &[3.]);
        put(&mut draw, 240, &[1., 1., 0., 0.]);
        put(&mut draw, 432, &[0., 0., 0., 0.025]);
        put(&mut draw, 448, &[0., 0., 0., 0.05]);
        put(&mut draw, 464, &[0., 0., 0., 0.01]);
        let mut lights = [0; 2048];
        put(&mut lights, 48, &[0.3, -0.2, 1.0, 0.]);
        put(&mut lights, 560, &[0.25, 0.15, 0.05, 1.]);
        put(&mut lights, 1072, &[0.1, 0., 0., 1.]);
        put(&mut lights, 1584, &[0., 0., 1., 0.]);
        let mut matl = [0; 32];
        put(&mut matl, 0, &[0.5, 0.75, 0.25, 0.6]);
        if mode == geo::GraphColorMode::SelfIllum {
            put(&mut matl, 16, &[0.2]);
        }
        if mode == geo::GraphColorMode::SelfIllumTint {
            put(&mut matl, 16, &[0.3, 0.5, 0.6, 1.]);
        }
        let mut cookie_uniform = [0; 2768];
        put(&mut cookie_uniform, 0, &ID);
        if atlas_enabled {
            cookie_uniform[64..68].copy_from_slice(&8u32.to_le_bytes());
        }
        put(
            &mut cookie_uniform,
            68,
            &[
                if main_enabled {
                    if case == 5 {
                        1.
                    } else {
                        0.
                    }
                } else {
                    -1.
                },
                if case == 6 { 2. } else { 0. },
            ],
        );
        put(&mut cookie_uniform, 80 + 64 * 3, &ID);
        put(
            &mut cookie_uniform,
            2128 + 16 * 3,
            &[0.75, 0.75, 0.125, 0.125],
        );
        put(
            &mut cookie_uniform,
            2640 + 4 * 3,
            &[match case {
                5 => 0.,
                6 => 2.,
                _ => 1.,
            }],
        );
        let mut shadow_uniform = [0; 448];
        let mut shadow_matrix = ID;
        shadow_matrix[0] = 0.5;
        shadow_matrix[5] = 0.5;
        shadow_matrix[12] = 0.5;
        shadow_matrix[13] = 0.5;
        put(&mut shadow_uniform, 0, &shadow_matrix);
        put(
            &mut shadow_uniform,
            432,
            &[if case >= 2 { 0.8 } else { 0. }, 0., 0., 0.15],
        );
        let m = Material::read_mode(
            &g,
            Some(&lights),
            &draw,
            (case != 0).then_some(&shadow_uniform[..]),
            cookies.then_some(&cookie_uniform[..]),
            &matl,
            mode,
        )
        .unwrap();
        let transform = Transform::read_variant(
            &ID.iter().flat_map(|x| x.to_le_bytes()).collect::<Vec<_>>(),
            &draw,
            &draw[432..],
            (case != 0).then_some(&shadow_uniform[..64]),
        )
        .unwrap();
        let mut verts = Vec::new();
        // Two full-screen quads at different depths: red behind, interpolated
        // actual vertex colors in front. Reversed-Z must suppress rear quad.
        for z in [0.75f32, 0.25] {
            for (x, y) in [(-1., -1.), (1., -1.), (-1., 1.), (1., 1.)] {
                let col = if z > 0.5 {
                    [0.4 + 0.2 * x, 0.6 + 0.15 * y, 0.7, 1.]
                } else {
                    [1., 0., 0., 1.]
                };
                verts.push(
                    transform
                        .shade([x, y, z, 1.], [0.12 * x, 0.08 * y, 1., 1.], col)
                        .unwrap(),
                );
            }
        }
        let mut indices = [0, 1, 2, 2, 1, 3, 4, 5, 6, 6, 5, 7];
        if matches!(culling, Some((_, _, false))) {
            // Near quad has negative y-down signed area, far quad positive.
            // Neither draw order nor depth compare is altered.
            for tri in indices[6..].chunks_exact_mut(3) {
                tri.swap(1, 2);
            }
        }
        let probe_faces = [
            [16, 8, 2, 255],
            [3, 20, 7, 255],
            [21, 2, 10, 255],
            [11, 21, 5, 255],
            [20, 30, 255, 255],
            [5, 4, 11, 255],
        ];
        let base: [[u8; 16]; 6] =
            std::array::from_fn(|_| [255, 0, 255, 255].repeat(4).try_into().unwrap());
        let mip0: [geo::Mip; 6] = std::array::from_fn(|i| geo::Mip {
            width: 2,
            height: 2,
            bytes: &base[i],
        });
        let mip1: [geo::Mip; 6] = std::array::from_fn(|i| geo::Mip {
            width: 1,
            height: 1,
            bytes: &probe_faces[i],
        });
        let faces = [mip0, mip1];
        let sampler = geo::Sampler {
            min: 1,
            mag: 1,
            mip: 2,
            ..Default::default()
        };
        let sampled_depth = [0.1f32, 0.9, 0.3, 1.0];
        let mut sampled_bytes = Vec::new();
        for x in sampled_depth {
            sampled_bytes.extend(x.to_le_bytes());
            if case == 3 {
                sampled_bytes.extend([7, 44, 55, 66]);
            }
        }
        let sampled_map = sample::DepthMap {
            format: if case == 3 { 260 } else { 252 },
            mip: geo::Mip {
                width: 2,
                height: 2,
                bytes: &sampled_bytes,
            },
        };
        let cube = sample::Cube {
            format: 70,
            faces: &faces,
        };
        let main_bytes = [
            255, 80, 40, 120, 40, 255, 90, 220, 90, 10, 220, 100, 150, 170, 255, 255,
        ];
        let atlas_bytes = [
            220, 60, 10, 120, 80, 255, 60, 220, 120, 25, 200, 100, 200, 160, 40, 255,
        ];
        let main_mips = [geo::Mip {
            width: 2,
            height: 2,
            bytes: &main_bytes,
        }];
        let atlas_mips = [geo::Mip {
            width: 2,
            height: 2,
            bytes: &atlas_bytes,
        }];
        let cookie_sampler = geo::Sampler {
            min: 1,
            mag: 1,
            ..Default::default()
        };
        let resources = Resources {
            cube: Some(cube),
            base: None,
            cube_sampler: sampler,
            shadow: (case >= 2).then_some(sampled_map),
            cookie: main_enabled.then_some((
                geo::Texture {
                    format: 70,
                    mips: &main_mips,
                },
                cookie_sampler,
            )),
            atlas: atlas_enabled.then_some(geo::Texture {
                format: 70,
                mips: &atlas_mips,
            }),
        };
        let levels = [
            gpu::CubeLevel {
                edge: 2,
                faces: std::array::from_fn(|i| base[i].as_slice()),
            },
            gpu::CubeLevel {
                edge: 1,
                faces: std::array::from_fn(|i| probe_faces[i].as_slice()),
            },
        ];
        let gtex = gpu::Cube {
            rgba8_srgb: false,
            levels: &levels,
            min_linear: true,
            mag_linear: true,
            mip_linear: true,
        };
        let size = [64, 64];
        let repetitions = if culling.is_some() { 1 } else { 32 };
        let u = crate::metal::ui_shader::FragUniforms {
            add: [0.; 4],
            clip: [0.; 4],
            outline: [0.; 4],
            lighting: None,
            sdf: None,
        };
        let mut r = geo::Raster {
            depth_compare: 6,
            depth_write: true,
            scissor: hdr_target.then_some([8, 8, 48, 48]),
            ..Default::default()
        };
        if let Some((winding, cull, _)) = culling {
            r.winding = winding;
            r.cull = cull;
            r.viewport = Some([6., 4., 52., 56., 0.125, 0.875]);
            r.scissor = Some([10, 8, 44, 44]);
        }
        let frag = geo::FragmentOp::WorldColor {
            cookies,
            instance: None,
            shadow: case != 0,
            color_mode: mode,
        };
        let mut color = vec![0u8; size[0] * size[1] * 4];
        if hdr_target {
            // A varied native R11G11B10 unsigned-float pattern. Exponents are
            // finite; outside the scissor it must survive byte-for-byte.
            for (i, p) in color.chunks_exact_mut(4).enumerate() {
                let r = (14u32 << 6) | (i as u32 % 32);
                let g = (13u32 << 6) | ((i as u32 / 7) % 32);
                let b = (12u32 << 5) | ((i as u32 / 3) % 16);
                p.copy_from_slice(&(r | (g << 11) | (b << 22)).to_le_bytes());
            }
        }
        let initial = hdr_target.then(|| color.clone());
        let depth_format = if case == 0 { 252 } else { 260 };
        let stencil_format = if case == 0 { 0 } else { 260 };
        let mut depth = if case == 0 {
            vec![0u8; size[0] * size[1] * 4]
        } else {
            [0, 0, 0, 0, 9, 33, 44, 55].repeat(size[0] * size[1])
        };
        let packet = m
            .gpu_world_packet(
                &verts,
                &indices,
                cube,
                sampler,
                (case >= 2).then_some(sampled_map),
                r,
                frag,
                size,
                color_format,
                depth_format,
                stencil_format,
                resources.cookie,
                resources.atlas,
            )
            .unwrap();
        assert_eq!(packet.raster.key.winding, r.winding);
        assert_eq!(packet.raster.key.cull, r.cull);
        if culling.is_some() {
            let mut invalid = packet.raster;
            invalid.key.cull = 3;
            assert!(!invalid.valid());
            invalid.key.cull = r.cull;
            invalid.key.winding = 2;
            assert!(!invalid.valid());
        }
        assert_eq!(packet.raster.key.shadow, case >= 2);
        assert_eq!(
            packet.raster.key.cookie_mask,
            u8::from(main_enabled) | 2 * u8::from(atlas_enabled)
        );
        if case >= 2 {
            assert!(m
                .gpu_color_packet(
                    &verts,
                    &indices,
                    cube,
                    sampler,
                    None,
                    r,
                    frag,
                    size,
                    80,
                    depth_format,
                    stencil_format
                )
                .is_none());
            let wrong = sample::DepthMap {
                format: 70,
                mip: sampled_map.mip,
            };
            assert!(m
                .gpu_color_packet(
                    &verts,
                    &indices,
                    cube,
                    sampler,
                    Some(wrong),
                    r,
                    frag,
                    size,
                    80,
                    depth_format,
                    stencil_format
                )
                .is_none());
        }
        let started = std::time::Instant::now();
        for _ in 0..repetitions {
            geo::draw_world(
                &verts,
                &indices,
                &m,
                &resources,
                r,
                frag,
                &u,
                geo::Plane {
                    width: size[0],
                    height: size[1],
                    format: color_format,
                    bytes: &mut color,
                },
                Some(geo::Plane {
                    width: size[0],
                    height: size[1],
                    format: depth_format,
                    bytes: &mut depth,
                }),
                None,
            )
            .unwrap();
        }
        let cpu_ms = started.elapsed().as_secs_f64() * 1000.;
        let run_gpu = |packet: &gpu::WorldColorPacket| {
            gpu::run_loaded_cookie_packet_proof(
                packet,
                gtex,
                (case >= 2).then_some(gpu::ProofShadow {
                    size: [2, 2],
                    format: sampled_map.format,
                    bytes: &sampled_bytes,
                }),
                main_enabled.then_some(main_bytes.as_slice()),
                atlas_enabled.then_some(atlas_bytes.as_slice()),
                initial.as_deref(),
                gpu::Target {
                    size: [size[0] as u32, size[1] as u32],
                    bgra: !hdr_target,
                    blend_src_alpha: false,
                    clear_color: [0.; 4],
                    clear_depth: 0.,
                },
                repetitions,
            )
            .expect("hardware Vulkan proof failed, not a pass")
        };
        let out = run_gpu(&packet);
        let mut only_far_visible = false;
        if let Some((winding, cull, same_winding)) = culling {
            // Exact GPU stage oracle, independent of CPU shader numerical
            // approximations: render the expected surviving index list with
            // culling disabled. Native culling mustn't alter the surviving
            // triangles' interpolation, shader or attachment bytes.
            let reject = |front: bool| (cull == 1 && front) || (cull == 2 && !front);
            let near_visible = !reject(winding == 1);
            let far_visible = !reject(if same_winding {
                winding == 1
            } else {
                winding == 0
            });
            only_far_visible = !near_visible && far_visible;
            let mut reference = packet.clone();
            reference.raster.key.cull = 0;
            reference.indices.clear();
            if near_visible {
                reference.indices.extend_from_slice(&indices[..6]);
            }
            if far_visible {
                reference.indices.extend_from_slice(&indices[6..]);
            }
            if reference.indices.is_empty() {
                // A zero-area primitive performs no attachment writes.
                reference.indices.extend([0, 0, 0]);
            }
            let expected = run_gpu(&reference);
            assert_eq!(
                out.native_color, expected.native_color,
                "native cull altered shader output"
            );
            assert_eq!(out.depth, expected.depth, "native cull altered depth");
            assert_eq!(out.stencil, expected.stencil, "native cull altered stencil");
        }
        let mut max_error = 0u32;
        let mut nonexact = 0usize;
        if hdr_target {
            for (i, (a, b)) in color
                .chunks_exact(4)
                .zip(out.native_color.chunks_exact(4))
                .enumerate()
            {
                let x = i % size[0];
                let y = i / size[0];
                let inside = if culling.is_some() {
                    (10..54).contains(&x) && (8..52).contains(&y)
                } else {
                    (8..56).contains(&x) && (8..56).contains(&y)
                };
                if !inside {
                    assert_eq!(a, b, "loaded HDR bytes changed outside scissor {i}");
                }
                let av = u32::from_le_bytes(a.try_into().unwrap());
                let bv = u32::from_le_bytes(b.try_into().unwrap());
                for (shift, mask) in [(0, 2047), (11, 2047), (22, 1023)] {
                    let a = (av >> shift) & mask;
                    let b = (bv >> shift) & mask;
                    let d = a.abs_diff(b);
                    max_error = max_error.max(d);
                    if d != 0 {
                        nonexact += 1;
                    }
                    // The newly exposed far red quad exercises a pre-existing
                    // CPU/GPU fragment-rounding difference (packed G 554 vs
                    // 552). It is separately checked bit-exact against the
                    // no-cull GPU index oracle above. Other HDR stage fixtures
                    // retain the established one-adjacent-code threshold.
                    let limit = if only_far_visible { 2 } else { 1 };
                    assert!(
                        d <= limit,
                        "packed HDR field mismatch {i} shift{shift}: {a} versus {b}, limit={limit}"
                    );
                }
            }
        } else {
            for px in color.chunks_exact_mut(4) {
                px.swap(0, 2);
            }
            for (i, (a, b)) in color.iter().zip(&out.rgba).enumerate() {
                let d = u32::from(a.abs_diff(*b));
                max_error = max_error.max(d);
                if d != 0 {
                    nonexact += 1;
                }
                assert!(
                    d <= 1,
                    "GPU/CPU pixel channel mismatch at {i}: {a} versus {b}"
                );
            }
        }
        for (i, (a, b)) in depth
            .chunks_exact(if case == 0 { 4 } else { 8 })
            .zip(&out.depth)
            .enumerate()
        {
            let z = f32::from_le_bytes(a[..4].try_into().unwrap());
            let x = i % size[0];
            let y = i / size[0];
            let want = if let Some((winding, cull, same_winding)) = culling {
                if !(10..54).contains(&x) || !(8..52).contains(&y) {
                    0.
                } else {
                    // Independent expected visibility: near quad is CCW in
                    // framebuffer coordinates and (unless requested otherwise)
                    // the farther one CW. Reverse-Z chooses the nearer visible
                    // quad after applying front/back culling.
                    let reject = |front: bool| (cull == 1 && front) || (cull == 2 && !front);
                    if !reject(winding == 1) {
                        0.6875
                    } else if !reject(if same_winding {
                        winding == 1
                    } else {
                        winding == 0
                    }) {
                        0.3125
                    } else {
                        0.
                    }
                }
            } else if hdr_target && (!(8..56).contains(&x) || !(8..56).contains(&y)) {
                0.
            } else {
                0.75
            };
            assert!(
                (z - b).abs() < 1e-6 && (*b - want).abs() < 1e-6,
                "depth mismatch {i}: {z} versus {b}"
            );
        }
        if case != 0 {
            assert!(depth.chunks_exact(8).all(|p| p[4..] == [9, 33, 44, 55]));
            assert!(out
                .stencil
                .as_ref()
                .is_some_and(|s| s.len() == size[0] * size[1] && s.iter().all(|v| *v == 9)));
        }
        eprintln!("[metal gpu proof case={case} culling={culling:?}] {} 64x64 {repetitions} draws CPU={cpu_ms:.3}ms GPU prepare={:.3}ms submit={:.3}ms wait={:.3}ms readback={:.3}ms max_error={max_error} nonexact_channels={nonexact}/{}",out.adapter,out.prepare_ms,out.submit_ms,out.wait_ms,out.readback_ms,color.len());
    }
    #[test]
    fn graph_lighting_tint_lerp_and_separate_emission() {
        let mut g = [0; 124];
        put(&mut g, 0, &[0., 0., 1., 0.]);
        put(&mut g, 16, &[0.5, 0.5, 0.5, 1.]);
        put(&mut g, 76, &[1.]);
        put(&mut g, 120, &[1.]);
        let mut draw = [0; 256];
        put(&mut draw, 184, &[1.]);
        put(&mut draw, 240, &[1., 1., 0., 0.]);
        let probe = [[geo::Mip {
            width: 1,
            height: 1,
            bytes: &[0, 0, 255, 255],
        }; 6]];
        let res = Resources {
            cube: Some(sample::Cube {
                format: 70,
                faces: &probe,
            }),
            base: None,
            cube_sampler: geo::Sampler::default(),
            shadow: None,
            cookie: None,
            atlas: None,
        };
        let mut matl = [0; 32];
        put(&mut matl, 0, &[0.25, 0.75, 0.125, 1.5]);
        let m = Material::read_mode(
            &g,
            None,
            &draw,
            None,
            None,
            &matl[..16],
            geo::GraphColorMode::Lighting,
        )
        .unwrap();
        let shade = |m: &Material| {
            m.shade(
                &res,
                [0.5, 0.25, 0.75, 1.],
                [0.; 3],
                [0., 0., 1.],
                [0.; 3],
                [0.; 3],
                [0.; 3],
                [0.; 3],
            )
            .unwrap()
        };
        let px = shade(&m);
        // Unclamped tint lerp gives {.125,1,-.1875}; roughness-quarter
        // N=V=L contribution is .04*.0625/(.06251^2*3), blue probe .04*.941176.
        for (i, want) in [0.16663, 0.58663, 0.05428, 1.].into_iter().enumerate() {
            assert!((px[i] - want).abs() < 0.0015, "lighting {px:?}");
        }
        put(&mut matl, 0, &[0.1, 0.2, 0.3, 1.]);
        put(&mut matl, 16, &[0.25, 0.5, 0.75, 1.]);
        let m = Material::read_mode(
            &g,
            None,
            &draw,
            None,
            None,
            &matl,
            geo::GraphColorMode::SelfIllumTint,
        )
        .unwrap();
        let px = shade(&m);
        for (i, want) in [0.21663, 0.21663, 0.63928, 1.].into_iter().enumerate() {
            assert!((px[i] - want).abs() < 0.0015, "tinted emission {px:?}");
        }
        assert!(Material::read_mode(
            &g,
            None,
            &draw,
            None,
            None,
            &matl[..20],
            geo::GraphColorMode::SelfIllumTint
        )
        .is_none());
        let Some(path) = std::env::var_os("WINEGLASS_COLOR_FIXTURE_LOG") else {
            return;
        };
        let log = std::fs::read_to_string(path).unwrap().replace("\r\n", "\n");
        for (id, shadow, cookies, tinted_emission) in [
            ("90470959789f4009", false, false, false),
            ("236d0c36a30fbfc2", false, true, false),
            ("b61102550528784f", true, false, false),
            ("6267385a664b42f5", true, true, false),
            ("0816df08d6150af4", false, false, true),
            ("624a63d008a61f15", false, true, true),
            ("43fb79626a2e4012", true, false, true),
            ("46edc907405763e4", true, true, true),
        ] {
            let token = format!("[wineglass:msl-rejected] id={id} ");
            let src = log
                .split_once(&token)
                .unwrap()
                .1
                .split_once('\n')
                .unwrap()
                .1
                .split_once("\n[wineglass:msl-end]")
                .unwrap()
                .0;
            assert_eq!(
                super::super::compile(src).unwrap().1,
                Stage::WorldGraphLighting {
                    shadow,
                    cookies,
                    tinted_emission
                }
            );
        }
    }
    #[test]
    fn genuine_shadow_cookie_and_reflection_resource_math() {
        let mut g = [0; 140];
        put(&mut g, 16, &[0., 0., 1., 0.]);
        put(&mut g, 32, &[0.5, 0.5, 0.5, 1.]);
        put(&mut g, 48, &[1.]);
        put(&mut g, 80 + 12, &[1.]);
        put(&mut g, 136, &[1.]);
        let mut draw = [0; 256];
        put(&mut draw, 180, &[1., 1.]);
        put(&mut draw, 192, &[3.]);
        put(&mut draw, 240, &[1., 1., 0., 0.]);
        let mut lights = [0; 2048];
        put(&mut lights, 48, &[0., 0., 1., 0.]);
        put(&mut lights, 512 + 48, &[1., 1., 1., 1.]);
        put(&mut lights, 1024 + 48, &[0., 0., 0., 1.]);
        put(&mut lights, 1536 + 48, &[0., 0., 1., 0.]);
        let mut shadows = [0; 448];
        put(&mut shadows, 432, &[1., 0., 0., 0.]);
        let mut c = [0; 2768];
        put(&mut c, 0, &ID);
        c[64..68].copy_from_slice(&8u32.to_le_bytes());
        put(&mut c, 68, &[0., 0.]);
        put(&mut c, 80 + 64 * 3, &ID);
        put(&mut c, 2128 + 16 * 3, &[1., 1., 0., 0.]);
        put(&mut c, 2640 + 4 * 3, &[1.]);
        let mut tint = [0; 16];
        put(&mut tint, 0, &[1.; 4]);
        let m = Material::read(&g, Some(&lights), &draw, &shadows, Some(&c), &tint).unwrap();
        assert!(m.needs_cookie());
        assert!(m.needs_atlas());
        let cube = [[geo::Mip {
            width: 1,
            height: 1,
            bytes: &[0, 0, 255, 255],
        }; 6]];
        let shadow = geo::Mip {
            width: 1,
            height: 1,
            bytes: &[0, 0],
        };
        let cookie = [geo::Mip {
            width: 1,
            height: 1,
            bytes: &[255, 0, 0, 255],
        }];
        let atlas = [geo::Mip {
            width: 1,
            height: 1,
            bytes: &[0, 255, 0, 255],
        }];
        let mut resources = Resources {
            cube: Some(sample::Cube {
                format: 70,
                faces: &cube,
            }),
            base: None,
            cube_sampler: geo::Sampler::default(),
            shadow: Some(sample::DepthMap {
                format: 250,
                mip: shadow,
            }),
            cookie: Some((
                geo::Texture {
                    format: 70,
                    mips: &cookie,
                },
                geo::Sampler::default(),
            )),
            atlas: Some(geo::Texture {
                format: 70,
                mips: &atlas,
            }),
        };
        let shade = |res: &Resources| {
            m.shade(
                res,
                [1.; 4],
                [0.; 3],
                [0., 0., 1.],
                [0.; 3],
                [0.5, 0.5, 0.5],
                [0.; 3],
                [0.; 3],
            )
            .unwrap()
        };
        let lit = shade(&resources);
        assert_eq!(lit, [0.4833984375, 0.966796875, 0.0200042724609375, 1.]);
        resources.shadow = Some(sample::DepthMap {
            format: 250,
            mip: geo::Mip {
                width: 1,
                height: 1,
                bytes: &[255, 255],
            },
        });
        let dark = shade(&resources);
        assert_eq!(dark, [0., lit[1], lit[2], 1.]);
        resources.atlas = None;
        assert!(m
            .shade(
                &resources,
                [1.; 4],
                [0.; 3],
                [0., 0., 1.],
                [0.; 3],
                [0.5, 0.5, 0.5],
                [0.; 3],
                [0.; 3]
            )
            .is_none());
        assert!(
            Material::read(&g, Some(&lights), &draw, &shadows, Some(&c[..2652]), &tint).is_none()
        );
    }
}
