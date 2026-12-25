//! Exact no-shadow, non-instanced Simple Lit ForwardLit variant:
//! _ADDITIONAL_LIGHTS + EVALUATE_SH_VERTEX. No shadow/cookie/specular
//! variant is represented by this evaluator. All lighting comes from the
//! real draw's constant buffers, and additional-light indices are bounded.
use super::{mesh, Stage};
use crate::metal::ui_shader::{half, signature, Vertex};

const VERTEX: (usize, u128) = (5636, 0x60fb361cf1786ddb5420d01a178f5bf7);
const FRAGMENT: (usize, u128) = (6542, 0xcb98e050fe4057e7e38966e3e2672285);
fn stage(id: (usize, u128)) -> Option<Stage> {
    match id {
        (6776, 0x250bedf1c6593e3d2bd49f4622bb4e1e) => Some(Stage::SimpleLitShadowVertex),
        (13482, 0xbfd594f4e1207af8c1c41ecc6d867e78) => Some(Stage::SimpleLitCookieFragment),
        (15446, 0xc9a0652cd383db9e0ed04d9d524114b6) => Some(Stage::SimpleLitShadowFragment),
        VERTEX => Some(Stage::SimpleLitVertex),
        FRAGMENT => Some(Stage::SimpleLitFragment),
        _ => None,
    }
}
pub(super) fn classify(source: &str) -> Option<Stage> {
    stage(signature(source))
}
fn scalar(b: &[u8], start: usize) -> Option<f32> {
    let v = f32::from_le_bytes(b.get(start..start + 4)?.try_into().ok()?);
    v.is_finite().then_some(v)
}
fn vec4(b: &[u8], start: usize) -> Option<[f32; 4]> {
    mesh::vector(b.get(start..start + 16)?)
}
fn vec3(b: &[u8], start: usize) -> Option<[f32; 3]> {
    Some([
        scalar(b, start)?,
        scalar(b, start + 4)?,
        scalar(b, start + 8)?,
    ])
}
fn dot<const N: usize>(a: [f32; N], b: [f32; N]) -> f32 {
    a.into_iter().zip(b).map(|(x, y)| x * y).sum()
}
fn hdot<const N: usize>(a: [f32; N], b: [f32; N]) -> f32 {
    half(dot(a.map(half), b.map(half)))
}
fn hmul(a: f32, b: f32) -> f32 {
    half(a * b)
}
fn hfma(a: f32, b: f32, c: f32) -> f32 {
    half(a.mul_add(b, c))
}

/// Classify a rejected exact-stage normal without exposing vertex-buffer contents.
/// The compiled stage's second normalization is unguarded. Do not invent a
/// replacement normal for a nonfinite result.
pub(super) fn normal_failure_rule(normal: [f32; 4]) -> &'static str {
    if normal[..3].iter().any(|v| !v.is_finite()) {
        "nonfinite-input-normal"
    } else if normal[..3].iter().all(|v| *v == 0.) {
        "zero-input-normal"
    } else {
        "nonfinite-transformed-normal"
    }
}

pub(super) struct Transform {
    vp: [[f32; 4]; 4],
    model: [[f32; 3]; 4],
    inv: [[f32; 3]; 3],
    sh_a: [[f32; 4]; 3],
    sh_b: [[f32; 4]; 3],
    sh_c: [f32; 3],
    st: [f32; 4],
    shadow: Option<[[f32; 4]; 4]>,
}
impl Transform {
    pub(super) fn read(vp: &[u8], draw: &[u8], mat: &[u8]) -> Option<Self> {
        Self::read_variant(vp, draw, mat, None)
    }
    pub(super) fn read_variant(
        vp: &[u8],
        draw: &[u8],
        mat: &[u8],
        shadow: Option<&[u8]>,
    ) -> Option<Self> {
        // UnityPerDraw layout: ObjectToWorld@0, WorldToObject@64,
        // SHAr/Ag/Ab@432, SHBr/Bg/Bb@480, SHC@528.
        Some(Self {
            vp: [vec4(vp, 0)?, vec4(vp, 16)?, vec4(vp, 32)?, vec4(vp, 48)?],
            model: [
                vec3(draw, 0)?,
                vec3(draw, 16)?,
                vec3(draw, 32)?,
                vec3(draw, 48)?,
            ],
            inv: [vec3(draw, 64)?, vec3(draw, 80)?, vec3(draw, 96)?],
            sh_a: [vec4(draw, 432)?, vec4(draw, 448)?, vec4(draw, 464)?],
            sh_b: [vec4(draw, 480)?, vec4(draw, 496)?, vec4(draw, 512)?],
            sh_c: vec3(draw, 528)?,
            st: vec4(mat, 0)?,
            shadow: if let Some(b) = shadow {
                Some([vec4(b, 0)?, vec4(b, 16)?, vec4(b, 32)?, vec4(b, 48)?])
            } else {
                None
            },
        })
    }
    pub(super) fn shade(&self, p: [f32; 4], normal: [f32; 4], uv: [f32; 4]) -> Option<Vertex> {
        let m = &self.model;
        let world: [f32; 3] = std::array::from_fn(|i| {
            m[2][i].mul_add(p[2], m[0][i].mul_add(p[0], p[1] * m[1][i])) + m[3][i]
        });
        let v = &self.vp;
        let pos = std::array::from_fn(|i| {
            v[2][i].mul_add(world[2], v[0][i].mul_add(world[0], world[1] * v[1][i])) + v[3][i]
        });
        let raw = [normal[0], normal[1], normal[2]];
        let n = self.inv.map(|m| dot(raw, m));
        let n = n.map(|x| x * dot(n, n).max(f32::MIN_POSITIVE).sqrt().recip());
        // The compiled stage normalizes again before SH and half-normal export.
        let n = n.map(|x| x * dot(n, n).sqrt().recip());
        if !n.iter().all(|x| x.is_finite()) {
            return None;
        }
        let [x, y, z] = n;
        let diff = half(x.mul_add(x, -half(y * y)));
        let basis = [half(y * x), half(z * y), half(z * z), half(x * z)];
        let w = [x, y, z, 1.];
        let sh: [f32; 3] = std::array::from_fn(|i| {
            let b = hdot(self.sh_b[i], basis);
            let c = hfma(half(self.sh_c[i]), diff, b);
            let a = half(dot(self.sh_a[i], w));
            let linear = half(c + a);
            // The Metal shader evaluates SH in linear and converts to gamma.
            // Match the source's half intermediate and piecewise transfer.
            let value = if half(0.00313080009) >= linear {
                hmul(linear, half(12.9232101))
            } else {
                (linear.abs().log2() * 0.416666657)
                    .exp2()
                    .mul_add(1.05499995, -0.0549999997)
            };
            half(value)
        });
        let nh = n.map(half);
        let uv = [
            uv[0].mul_add(self.st[0], self.st[2]),
            uv[1].mul_add(self.st[1], self.st[3]),
        ];
        // Packing is solely the raster interpolation layout. The stage varies
        // float3 world, half3 normal, half3 SH, float2 UV (eleven channels).
        Some(Vertex {
            pos,
            uv,
            color: [world[0], world[1], world[2], nh[0]],
            mask: [nh[1], nh[2], sh[0], sh[1]],
            uv2: [0.; 2],
            extra: sh[2],
            aux: [0.; 6],
            field: self
                .shadow
                .as_ref()
                .map(|m| {
                    std::array::from_fn(|i| {
                        if i == 3 {
                            0.
                        } else {
                            m[2][i].mul_add(world[2], m[0][i].mul_add(world[0], world[1] * m[1][i]))
                                + m[3][i]
                        }
                    })
                })
                .unwrap_or([0.; 4]),
        })
    }
}

#[derive(Clone, Debug)]
struct Light {
    pos: [f32; 4],
    color: [f32; 3],
    atten: [f32; 4],
    spot: [f32; 3],
}
#[derive(Clone, Debug)]
pub(in crate::metal) struct Lighting {
    main_pos: [f32; 3],
    main_color: [f32; 3],
    base: [f32; 4],
    main_atten: f32,
    surface: f32,
    lights: Vec<Light>,
}

impl Lighting {
    pub(super) fn read(
        glob: &[u8],
        lights: Option<&[u8]>,
        draw: &[u8],
        mat: &[u8],
    ) -> Option<Self> {
        let global_count = half(scalar(glob, 48)?);
        let draw_count = half(scalar(draw, 180)?);
        let count = global_count.min(draw_count);
        if !count.is_finite() || !(0. ..=8.).contains(&count) {
            return None;
        }
        // Shader truncates half -> int -> uint. The declared two float4
        // index vectors permit at most 8 lights. Reject out-of-range data.
        let count = count as usize;
        let mut selected = Vec::with_capacity(count);
        for i in 0..count {
            let idx = scalar(draw, 192 + 4 * i)?;
            if !(0. ..32.).contains(&idx) {
                return None;
            }
            let at = 16 * (idx as usize);
            let b = lights?;
            selected.push(Light {
                pos: vec4(b, at)?,
                color: vec3(b, 512 + at)?,
                atten: vec4(b, 1024 + at)?,
                spot: vec3(b, 1536 + at)?,
            });
        }
        let base = vec4(mat, 32)?.map(half);
        let surface = half(scalar(mat, 84)?);
        if !base.iter().chain([surface].iter()).all(|x| x.is_finite()) {
            return None;
        }
        Some(Self {
            main_pos: vec3(glob, 16)?,
            main_color: vec3(glob, 32)?,
            base,
            main_atten: scalar(draw, 184)?,
            surface,
            lights: selected,
        })
    }
    pub(in crate::metal) fn shade(
        &self,
        packed0: [f32; 4],
        packed1: [f32; 4],
        extra: f32,
        sample: [f32; 4],
    ) -> Option<[f32; 4]> {
        let world = [packed0[0], packed0[1], packed0[2]];
        let normal = [packed0[3], packed1[0], packed1[1]].map(half);
        let len = hdot(normal, normal);
        if !(len > 0.) || !len.is_finite() {
            return None;
        }
        let n = normal.map(|x| x * len.sqrt().recip());
        let sh = [packed1[2], packed1[3], extra].map(half);
        let src: [f32; 4] = std::array::from_fn(|i| hmul(half(sample[i]), self.base[i]));
        let main_nd = half(dot(n, self.main_pos)).clamp(0., 1.);
        let main: [f32; 3] = std::array::from_fn(|i| {
            hmul(
                src[i],
                half((self.main_color[i] * self.main_atten) * main_nd),
            )
        });
        let mut sum = [0.; 3];
        for l in &self.lights {
            let dir: [f32; 3] = std::array::from_fn(|i| (-world[i]).mul_add(l.pos[3], l.pos[i]));
            let d2 = dot(dir, dir).max(0.0000610351562);
            let unit = dir.map(|x| x * d2.sqrt().recip());
            let scaled = d2 * l.atten[0];
            let falloff = half((-scaled).mul_add(scaled, 1.)).max(0.);
            let mut attenuation = d2.recip() * hmul(falloff, falloff);
            let spot =
                hfma(half(dot(l.spot, unit)), half(l.atten[2]), half(l.atten[3])).clamp(0., 1.);
            attenuation *= hmul(spot, spot);
            let nd = half(dot(n, unit)).clamp(0., 1.);
            for i in 0..3 {
                let contribution = half((attenuation * l.color[i]) * nd);
                sum[i] = hfma(contribution, src[i], sum[i]);
            }
        }
        let mut out = [0.; 4];
        for i in 0..3 {
            out[i] = half(sum[i] + hfma(sh[i], src[i], main[i]));
        }
        out[3] = if self.surface == 1. { src[3] } else { 1. };
        out.iter().all(|x| x.is_finite()).then_some(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn put(dst: &mut [u8], start: usize, vals: &[f32]) {
        for (i, v) in vals.iter().enumerate() {
            dst[start + 4 * i..start + 4 * i + 4].copy_from_slice(&v.to_le_bytes());
        }
    }
    const ID: [f32; 16] = [
        1., 0., 0., 0., 0., 1., 0., 0., 0., 0., 1., 0., 0., 0., 0., 1.,
    ];
    #[test]
    fn exact_captured_shadow_vertex_has_real_shadow_coordinates() {
        let mut vp = [0; 64];
        put(&mut vp, 0, &ID);
        let mut draw = [0; 544];
        put(&mut draw, 0, &ID);
        put(&mut draw, 64, &ID);
        let mut mat = [0; 16];
        put(&mut mat, 0, &[2., 3., 0.125, 0.25]);
        let mut shadow = [0; 64];
        put(&mut shadow, 0, &ID);
        put(&mut shadow, 48, &[0.125, 0.25, 0.5, 1.]);
        let t = Transform::read_variant(&vp, &draw, &mat, Some(&shadow)).unwrap();
        let v = t
            .shade(
                [0.25, 0.5, 0.125, 1.],
                [0., 0., 1., 0.],
                [0.25, 0.5, 0., 0.],
            )
            .unwrap();
        assert_eq!(v.field, [0.375, 0.75, 0.625, 0.]);
        assert_eq!(v.uv, [0.625, 1.75]);
        if let Some(path) = std::env::var_os("WINEGLASS_DIFFUSE_FIXTURE_LOG") {
            let log = std::fs::read_to_string(path).unwrap().replace("\r\n", "\n");
            let src = log
                .split_once("[wineglass:msl-rejected] id=eb0517fdf8095f1c ")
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
                Stage::SimpleLitShadowVertex
            );
        }
    }
    #[test]
    fn exact_simple_lit_signature_only() {
        assert_eq!(stage(VERTEX), Some(Stage::SimpleLitVertex));
        assert_eq!(stage(FRAGMENT), Some(Stage::SimpleLitFragment));
        assert!(stage((VERTEX.0, VERTEX.1 ^ 1)).is_none());
        assert!(classify("vertex O xlatMtlMain(){return o;}").is_none());
    }
    #[test]
    fn inverse_model_normal_sh_and_uv_transform_are_real() {
        let mut vp = [0; 64];
        put(&mut vp, 0, &ID);
        let mut draw = [0; 544];
        put(&mut draw, 0, &ID);
        put(&mut draw, 64, &ID);
        // Translation + nonuniform normal transform, no assumptions about world W.
        put(&mut draw, 48, &[2., 3., 4., 99.]);
        put(&mut draw, 64, &[0.5, 0., 0.]);
        put(&mut draw, 432, &[0., 0., 0., 0.002]);
        put(&mut draw, 448, &[0., 0., 0., 0.5]);
        let mut mat = [0; 16];
        put(&mut mat, 0, &[2., 3., 0.25, -0.5]);
        let t = Transform::read(&vp, &draw, &mat).unwrap();
        let out = t
            .shade([1., 2., 3., 99.], [1., 1., 0., 0.], [0.25, 0.5, 0., 0.])
            .unwrap();
        assert_eq!(out.pos, [3., 5., 7., 1.]);
        assert_eq!(out.uv, [0.75, 1.]);
        assert_eq!(out.color[3], half(1. / 5f32.sqrt()));
        assert_eq!(out.mask[0], half(2. / 5f32.sqrt()));
        assert!((out.mask[2] - 0.0258).abs() < 0.0001);
        assert!((out.mask[3] - 0.7354).abs() < 0.0005);
        assert_eq!(out.extra, 0.);
        assert!(t.shade([0.; 4], [0.; 4], [0.; 4]).is_none());
        assert!(Transform::read(&vp, &draw[..539], &mat).is_none());
    }
    #[test]
    fn invalid_normals_still_fail_without_fabricated_fallback() {
        let mut vp = [0; 64];
        put(&mut vp, 0, &ID);
        let mut draw = [0; 544];
        put(&mut draw, 0, &ID);
        put(&mut draw, 64, &ID);
        let mat = [0; 16];
        let t = Transform::read(&vp, &draw, &mat).unwrap();
        let zero = [0., 0., 0., 1.];
        let nonfinite = [f32::NAN, 1., 0., 1.];
        assert!(t.shade([0.; 4], zero, [0.; 4]).is_none());
        assert_eq!(normal_failure_rule(zero), "zero-input-normal");
        assert!(t.shade([0.; 4], nonfinite, [0.; 4]).is_none());
        assert_eq!(normal_failure_rule(nonfinite), "nonfinite-input-normal");
        let valid = [1., 0., 0., 1.];
        assert!(t.shade([0.; 4], valid, [0.; 4]).is_some());
        // A finite input can still be degenerate after the actual inverse matrix.
        put(&mut draw, 64, &[0.; 16]);
        let t = Transform::read(&vp, &draw, &mat).unwrap();
        assert!(t.shade([0.; 4], valid, [0.; 4]).is_none());
        assert_eq!(normal_failure_rule(valid), "nonfinite-transformed-normal");
    }
    #[test]
    fn main_and_indexed_point_spot_light_with_material_and_alpha() {
        let mut glob = [0; 64];
        put(&mut glob, 16, &[0., 0., 1.5, 0.]);
        put(&mut glob, 32, &[0.5, 1., 2., 0.]);
        put(&mut glob, 48, &[1., 0., 0., 0.]);
        let mut draw = [0; 224];
        put(&mut draw, 176, &[0., 1., 0.5, 0.]);
        put(&mut draw, 192, &[7.]);
        let mut mat = [0; 88];
        put(&mut mat, 32, &[1., 0.5, 0.25, 0.5]);
        put(&mut mat, 84, &[1.]);
        let mut b = [0; 2048];
        let i = 16 * 7;
        put(&mut b, i, &[0., 0., 2., 1.]);
        put(&mut b, 512 + i, &[1., 2., 4., 0.]);
        put(&mut b, 1024 + i, &[0., 0., 1., 0.]);
        put(&mut b, 1536 + i, &[0., 0., 1., 0.]);
        let u = Lighting::read(&glob, Some(&b), &draw, &mat).unwrap();
        let c = u
            .shade(
                [0., 0., 0., 0.],
                [0., 1., 0.25, 0.],
                0.,
                [0.5, 0.5, 0.5, 0.8],
            )
            .unwrap();
        // Direct main: [0.125,0.125,0.125], point at distance 2:
        // [0.125,0.125,0.125], SH red adds 0.125.
        assert_eq!(c, [0.375, 0.25, 0.25, half(half(0.8) * 0.5)]);
        put(&mut draw, 192, &[32.]);
        assert!(Lighting::read(&glob, Some(&b), &draw, &mat).is_none());
        assert!(Lighting::read(&glob, None, &draw, &mat).is_none());
    }
    #[test]
    fn independent_source_order_reference_with_two_nontrivial_lights() {
        // Reference values independently computed from the actual local stage
        // using Python struct binary16/binary32 rounding, then stored only as
        // synthetic test vectors. Exercises nonzero falloff/spot, two light
        // indices, normal normalization, colored SH, and half accumulation.
        let l = Lighting {
            main_pos: [0.2, 0.3, 0.9],
            main_color: [0.9, 0.7, 0.5],
            base: [0.8, 0.6, 0.5, 0.75].map(half),
            main_atten: 0.73,
            surface: 1.,
            lights: vec![
                Light {
                    pos: [1.5, -0.3, 3.2, 1.],
                    color: [0.9, 1.2, 0.4],
                    atten: [0.08, 0., 0.75, 0.4],
                    spot: [0., 0., 1.],
                },
                Light {
                    pos: [0., 0.6, 0.8, 0.],
                    color: [0.12, 0.18, 0.22],
                    atten: [0., 0., 1., 0.1],
                    spot: [0., 0.6, 0.8],
                },
            ],
        };
        for (sample, expected) in [
            (
                [0.3, 0.53, 0.81, 0.9],
                [0.231201171875, 0.25537109375, 0.361328125, 0.6748046875],
            ),
            (
                [0.16, 0.27, 0.39, 0.45],
                [0.12347412109375, 0.130126953125, 0.173828125, 0.33740234375],
            ),
            (
                [0.9, 0.2, 0.1, 0.7],
                [0.693359375, 0.096435546875, 0.044586181640625, 0.525390625],
            ),
            (
                [0.02, 0.08, 0.56, 1.0],
                [0.01543426513671875, 0.03857421875, 0.249755859375, 0.75],
            ),
        ] {
            let got = l
                .shade(
                    [0.25, -0.5, 1., half(0.2)],
                    [half(0.4), half(0.8), half(0.15), half(0.05)],
                    half(0.3),
                    sample,
                )
                .unwrap();
            assert_eq!(got, expected);
        }
    }
    #[test]
    fn locally_captured_vertex_matches_if_fixture_supplied() {
        let Some(path) = std::env::var_os("WINEGLASS_DIFFUSE_FIXTURE_LOG") else {
            return;
        };
        let log = std::fs::read_to_string(path).unwrap().replace("\r\n", "\n");
        let body = log
            .split_once("[wineglass:msl-rejected] id=d24c989a2d9e35be ")
            .unwrap()
            .1;
        let src = body
            .split_once('\n')
            .unwrap()
            .1
            .split_once("\n[wineglass:msl-end]")
            .unwrap()
            .0;
        assert_eq!(classify(src), Some(Stage::SimpleLitVertex));
    }
}
