//! Source-verified merged-buffer TMP face/outline vertex stages.
//! Varyings are deliberately retained in their original lanes. A matching
//! fragment shader must explicitly consume them; no generic SDF pairing.
use crate::metal::ui_shader::{half, signature};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Variant {
    FaceOutline,
    Underlay,
}

impl Variant {
    pub(super) fn buffer_size(self) -> usize {
        match self {
            Self::FaceOutline => 376,
            Self::Underlay => 416,
        }
    }
}

pub(super) fn classify(source: &str) -> Option<Variant> {
    match signature(source) {
        (6118, 0x87101069bc41229d94d503df1a46cc67) => Some(Variant::FaceOutline),
        (7471, 0x2d361f3626ad3c1c20024e485cdf0a19) => Some(Variant::Underlay),
        _ => None,
    }
}

fn floats<const N: usize>(b: &[u8], at: usize) -> Option<[f32; N]> {
    let v = b.get(at..at.checked_add(N * 4)?)?;
    Some(std::array::from_fn(|i| {
        f32::from_le_bytes(v[i * 4..i * 4 + 4].try_into().unwrap())
    }))
}

fn scalar(b: &[u8], at: usize) -> Option<f32> {
    Some(floats::<1>(b, at)?[0])
}

type Matrix = [[f32; 4]; 4];
fn matrix(b: &[u8], at: usize) -> Option<Matrix> {
    Some([
        floats(b, at)?,
        floats(b, at + 16)?,
        floats(b, at + 32)?,
        floats(b, at + 48)?,
    ])
}

fn half4(b: &[u8], at: usize) -> Option<[f32; 4]> {
    let bytes = b.get(at..at + 8)?;
    Some(std::array::from_fn(|i| {
        let bits = u16::from_le_bytes(bytes[i * 2..i * 2 + 2].try_into().unwrap());
        let sign = if bits & 0x8000 != 0 { -1. } else { 1. };
        let exp = (bits >> 10) & 31;
        let frac = bits & 1023;
        match exp {
            0 => sign * frac as f32 * (1. / 16_777_216.),
            31 if frac == 0 => sign * f32::INFINITY,
            31 => f32::NAN,
            _ => sign * (1. + frac as f32 / 1024.) * 2f32.powi(exp as i32 - 15),
        }
    }))
}

fn dot3(a: [f32; 3], b: [f32; 3]) -> f32 {
    a[2].mul_add(b[2], a[1].mul_add(b[1], a[0] * b[0]))
}

fn normalize(a: [f32; 3]) -> [f32; 3] {
    let inv = dot3(a, a).sqrt().recip();
    a.map(|x| x * inv)
}

#[derive(Clone, Copy, Debug)]
struct Underlay {
    offset: [f32; 2],
    dilate: f32,
    softness: f32,
    ratio: f32,
    texture_size: [f32; 2],
}

#[derive(Clone, Copy, Debug)]
pub(super) struct Uniforms {
    variant: Variant,
    camera: [f32; 3],
    screen: [f32; 2],
    object: Matrix,
    inverse: Matrix,
    projection: Matrix,
    vp: Matrix,
    face: [f32; 4],
    outline: [f32; 4],
    dilate: f32,
    softness: f32,
    width: f32,
    weight: [f32; 2],
    ratio: f32,
    offset: [f32; 2],
    clip: [f32; 4],
    mask_softness: [f32; 2],
    gradient: f32,
    scale: [f32; 2],
    perspective: f32,
    underlay: Option<Underlay>,
}

#[derive(Clone, Copy, Debug)]
pub(super) struct Output {
    pub(super) position: [f32; 4],
    pub(super) color0: [f32; 4],
    pub(super) color1: [f32; 4],
    pub(super) texcoord0: [f32; 4],
    pub(super) texcoord1: [f32; 4],
    pub(super) texcoord2: [f32; 4],
    pub(super) underlay: Option<UnderlayOutput>,
}

#[derive(Clone, Copy, Debug)]
pub(super) struct UnderlayOutput {
    pub(super) texcoord3: [f32; 4],
    pub(super) texcoord4: [f32; 2],
}

impl Uniforms {
    pub(super) fn read(variant: Variant, b: &[u8]) -> Option<Self> {
        if b.len() < variant.buffer_size() {
            return None;
        }
        let (weight, ratio, offset, clip, mask_softness, gradient, scale, perspective, underlay) =
            match variant {
                Variant::FaceOutline => (316, 324, 328, 336, 352, 360, 364, 372, None),
                Variant::Underlay => (
                    332,
                    340,
                    348,
                    368,
                    384,
                    400,
                    404,
                    412,
                    Some(Underlay {
                        offset: floats(b, 316)?,
                        dilate: scalar(b, 324)?,
                        softness: scalar(b, 328)?,
                        ratio: scalar(b, 344)?,
                        texture_size: floats(b, 392)?,
                    }),
                ),
            };
        Some(Self {
            variant,
            camera: floats(b, 0)?,
            screen: floats(b, 16)?,
            object: matrix(b, 32)?,
            inverse: matrix(b, 96)?,
            projection: matrix(b, 160)?,
            vp: matrix(b, 224)?,
            face: half4(b, 288)?,
            dilate: scalar(b, 296)?,
            softness: scalar(b, 300)?,
            outline: half4(b, 304)?,
            width: scalar(b, 312)?,
            weight: floats(b, weight)?,
            ratio: scalar(b, ratio)?,
            offset: floats(b, offset)?,
            clip: floats(b, clip)?,
            mask_softness: floats(b, mask_softness)?,
            gradient: scalar(b, gradient)?,
            scale: floats(b, scale)?,
            perspective: scalar(b, perspective)?,
            underlay,
        })
    }

    /// Map the captured TMP varyings to independent raster lanes.
    pub(super) fn shade_raster_vertex(
        &self,
        p: [f32; 4],
        normal: [f32; 3],
        color: [f32; 4],
        uv: [f32; 2],
        style: [f32; 2],
    ) -> Option<crate::metal::ui_shader::Vertex> {
        if self.variant == Variant::FaceOutline {
            return self.shade_face_vertex(p, normal, color, uv, style);
        }
        let o = self.shade(p, normal, color, uv, style);
        let underlay = o.underlay?;
        let v = crate::metal::ui_shader::Vertex {
            pos: o.position,
            color: o.color0,
            uv: [o.texcoord0[0], o.texcoord0[1]],
            uv2: [underlay.texcoord3[0], underlay.texcoord3[1]],
            field: o.texcoord1,
            mask: o.texcoord2,
            extra: underlay.texcoord3[2],
            aux: [
                o.color1[0],
                o.color1[1],
                o.color1[2],
                o.color1[3],
                underlay.texcoord4[0],
                underlay.texcoord4[1],
            ],
        };
        v.pos
            .iter()
            .chain(&v.color)
            .chain(&v.uv)
            .chain(&v.uv2)
            .chain(&v.field)
            .chain(&v.mask)
            .chain(&v.aux)
            .chain(std::iter::once(&v.extra))
            .all(|x| x.is_finite())
            .then_some(v)
    }

    pub(super) fn shade_face_vertex(
        &self,
        p: [f32; 4],
        normal: [f32; 3],
        color: [f32; 4],
        uv: [f32; 2],
        style: [f32; 2],
    ) -> Option<crate::metal::ui_shader::Vertex> {
        if self.variant != Variant::FaceOutline {
            return None;
        }
        let o = self.shade(p, normal, color, uv, style);
        let v = crate::metal::ui_shader::Vertex {
            pos: o.position,
            color: o.color0,
            uv: [o.texcoord0[0], o.texcoord0[1]],
            uv2: [0.; 2],
            aux: [0.; 6],
            field: o.texcoord1,
            mask: o.texcoord2,
            extra: 0.,
        };
        v.pos
            .iter()
            .chain(&v.color)
            .chain(&v.uv)
            .chain(&v.field)
            .chain(&v.mask)
            .all(|x| x.is_finite())
            .then_some(v)
    }

    pub(super) fn shade(
        &self,
        p: [f32; 4],
        normal: [f32; 3],
        color: [f32; 4],
        uv: [f32; 2],
        style: [f32; 2],
    ) -> Output {
        let xy = [p[0] + self.offset[0], p[1] + self.offset[1]];
        let model = &self.object;
        let no_translation: [f32; 4] = std::array::from_fn(|i| {
            model[2][i].mul_add(p[2], model[0][i].mul_add(xy[0], xy[1] * model[1][i]))
        });
        let world: [f32; 4] = std::array::from_fn(|i| no_translation[i] + model[3][i]);
        let vp = &self.vp;
        let position: [f32; 4] = std::array::from_fn(|i| {
            vp[3][i].mul_add(
                world[3],
                vp[2][i].mul_add(world[2], vp[0][i].mul_add(world[0], world[1] * vp[1][i])),
            )
        });
        let color = color.map(half);
        let mut face_input = color;
        if self.variant == Variant::Underlay {
            face_input[3] = 1.;
        }
        let face_raw: [f32; 4] = std::array::from_fn(|i| half(face_input[i] * self.face[i]));
        let color0 = [
            half(face_raw[0] * face_raw[3]),
            half(face_raw[1] * face_raw[3]),
            half(face_raw[2] * face_raw[3]),
            face_raw[3],
        ];

        let projection = &self.projection;
        let pixel: [f32; 2] = std::array::from_fn(|i| {
            position[3]
                / (projection[0][i]
                    .mul_add(self.screen[0], self.screen[1] * projection[1][i])
                    .abs()
                    * self.scale[i])
        });
        let inv_pixel = pixel[0]
            .mul_add(pixel[0], pixel[1] * pixel[1])
            .sqrt()
            .recip();
        let base_scale = inv_pixel * (style[1].abs() * self.gradient);
        let nominal = base_scale * 1.5;
        let lower = (1. - self.perspective) * nominal.abs();
        let perspective_scale = if projection[3][3] == 0. {
            let view = normalize(std::array::from_fn(|i| {
                self.camera[i] - model[3][i].mul_add(p[3], no_translation[i])
            }));
            let n = normalize(std::array::from_fn(|i| {
                dot3(normal, self.inverse[i][..3].try_into().unwrap())
            }));
            dot3(n, view)
                .abs()
                .mul_add(base_scale.mul_add(1.5, -lower), lower)
        } else {
            nominal
        };
        let scale = perspective_scale / (self.softness * self.ratio).mul_add(perspective_scale, 1.);
        let width = scale * (self.width * self.ratio);
        let mix = width.min(1.).sqrt();
        let color1 = match self.variant {
            Variant::FaceOutline => {
                let outline_a = color[3] * self.outline[3];
                std::array::from_fn(|i| {
                    let delta = if i == 3 {
                        self.outline[3].mul_add(color[3], -color0[3])
                    } else {
                        self.outline[i].mul_add(outline_a, -color0[i])
                    };
                    half(mix.mul_add(delta, color0[i]))
                })
            }
            Variant::Underlay => {
                let outline: [f32; 4] = std::array::from_fn(|i| {
                    if i == 3 {
                        self.outline[3]
                    } else {
                        half(self.outline[i] * self.outline[3])
                    }
                });
                std::array::from_fn(|i| {
                    let delta = (outline[i] - color0[i]) * mix;
                    half(if i == 3 {
                        face_input[3].mul_add(self.face[3], delta)
                    } else {
                        face_raw[i].mul_add(face_raw[3], delta)
                    })
                })
            }
        };
        let rect = self.clip.map(|x| x.clamp(-2e10, 2e10));
        let texcoord0 = [
            uv[0],
            uv[1],
            (xy[0] - rect[0]) / (rect[2] - rect[0]),
            (xy[1] - rect[1]) / (rect[3] - rect[1]),
        ];
        let texcoord2 = [
            half(-rect[2] + xy[0].mul_add(2., -rect[0])),
            half(-rect[3] + xy[1].mul_add(2., -rect[1])),
            half(0.25 / self.mask_softness[0].mul_add(0.25, pixel[0])),
            half(0.25 / self.mask_softness[1].mul_add(0.25, pixel[1])),
        ];
        let bold: f32 = if style[1] <= 0. { 1. } else { 0. };
        let weight = bold
            .mul_add(self.weight[1] - self.weight[0], self.weight[0])
            .mul_add(0.25, self.dilate)
            * self.ratio;
        let center = (-weight).mul_add(0.5, 0.5);
        let bias = center.mul_add(scale, -0.5);
        let texcoord1 = [
            half(scale),
            half((-width).mul_add(0.5, bias)),
            half(width.mul_add(0.5, bias)),
            half(bias),
        ];
        let underlay = self.underlay.map(|u| {
            let under_scale =
                perspective_scale / (u.softness * u.ratio).mul_add(perspective_scale, 1.);
            let under_bias = center.mul_add(under_scale, -0.5);
            let d = u.dilate * u.ratio * under_scale;
            UnderlayOutput {
                texcoord3: [
                    uv[0] - (u.offset[0] * u.ratio) * self.gradient / u.texture_size[0],
                    uv[1] - (u.offset[1] * u.ratio) * self.gradient / u.texture_size[1],
                    color[3],
                    0.,
                ],
                texcoord4: [half(under_scale), half((-d).mul_add(0.5, under_bias))],
            }
        });
        Output {
            position,
            color0,
            color1,
            texcoord0,
            texcoord1,
            texcoord2,
            underlay,
        }
    }
}

/// Precisely captured mobile distance-field fragment variants. The face-only
/// fragments must not consume the underlay vertex's alpha-independent COLOR0.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(in crate::metal) struct Fragment {
    pub(in crate::metal) underlay: bool,
    pub(in crate::metal) mask: bool,
    pub(in crate::metal) cutout: bool,
}

pub(super) fn classify_fragment(source: &str) -> Option<Fragment> {
    let (underlay, mask, cutout) = match signature(source) {
        (989, 0x175c077c3903fd98bf7ec8f0eb09f694) => (false, false, false),
        (1241, 0xf84428b0e5c9006e1298eeb6d652c6d7) => (false, false, true),
        (1514, 0x3bb1fb6920983b91038a38dcd84eeda7) => (false, true, false),
        (1738, 0x8bd2474299d9fd1e6460d67e7f81c862) => (false, true, true),
        (2025, 0x26f5dfede26bc8982c04183fd3b2eeb9) => (true, false, false),
        (2228, 0x5c9200050345241fa64745299c409756) => (true, false, true),
        (2466, 0x84d84ba28fa48d76c8632c26cda5de75) => (true, true, false),
        (2679, 0x9c2d16f478765716d6ab805f294bd59d) => (true, true, true),
        _ => return None,
    };
    Some(Fragment {
        underlay,
        mask,
        cutout,
    })
}

#[derive(Clone, Copy, Debug)]
pub(super) struct FragmentUniforms {
    clip: Option<[f32; 4]>,
    underlay_color: Option<[f32; 4]>,
}

impl Fragment {
    pub(super) fn compatible(self, vertex: Variant) -> bool {
        self.underlay == (vertex == Variant::Underlay)
    }

    pub(super) fn buffer_size(self) -> usize {
        match (self.underlay, self.mask) {
            (false, false) => 0,
            (false, true) => 16,
            (true, false) => 8,
            (true, true) => 32,
        }
    }

    /// Reuse existing four-lane fragment uniforms for the face-only route.
    pub(super) fn face_clip(self, buf: &[u8]) -> Option<[f32; 4]> {
        if self.underlay {
            return None;
        }
        Some(self.read(buf)?.clip.unwrap_or([0.; 4]))
    }

    /// The existing raster's packed lanes represent these face-only varyings
    /// exactly; the underlay stage must instead use a wider separate path.
    pub(in crate::metal) fn shade_face_packed(
        self,
        color: [f32; 4],
        field: [f32; 4],
        mask: [f32; 4],
        clip: [f32; 4],
        sampled_alpha: f32,
    ) -> Option<[f32; 4]> {
        if self.underlay {
            return None;
        }
        let input = Output {
            position: [0.; 4],
            color0: color,
            color1: [0.; 4],
            texcoord0: [0.; 4],
            texcoord1: field,
            texcoord2: mask,
            underlay: None,
        };
        let uniforms = FragmentUniforms {
            clip: self.mask.then_some(clip),
            underlay_color: None,
        };
        self.shade(&input, &uniforms, sampled_alpha, None)
    }

    /// Pack exactly the constant values used by the merged fragment into
    /// existing fragment uniform slots without changing other shaders.
    pub(super) fn raster_uniforms(self, buf: &[u8]) -> Option<([f32; 4], [f32; 4])> {
        let u = self.read(buf)?;
        Some((
            u.underlay_color.unwrap_or([0.; 4]),
            u.clip.unwrap_or([0.; 4]),
        ))
    }

    pub(in crate::metal) fn shade_underlay_packed(
        self,
        color: [f32; 4],
        field: [f32; 4],
        mask: [f32; 4],
        aux: [f32; 6],
        vertex_alpha: f32,
        clip: [f32; 4],
        under_color: [f32; 4],
        sampled_alpha: f32,
        sampled_underlay_alpha: f32,
    ) -> Option<[f32; 4]> {
        if !self.underlay {
            return None;
        }
        let input = Output {
            position: [0.; 4],
            color0: color,
            color1: aux[..4].try_into().unwrap(),
            texcoord0: [0.; 4],
            texcoord1: field,
            texcoord2: mask,
            underlay: Some(UnderlayOutput {
                // Both UVs were sampled by the raster; only vertex alpha is
                // consumed after sampling. Never substitute one UV for another.
                texcoord3: [0., 0., vertex_alpha, 0.],
                texcoord4: [aux[4], aux[5]],
            }),
        };
        let uniforms = FragmentUniforms {
            clip: self.mask.then_some(clip),
            underlay_color: Some(under_color),
        };
        self.shade(
            &input,
            &uniforms,
            sampled_alpha,
            Some(sampled_underlay_alpha),
        )
    }

    /// The no-mask/no-underlay fragment has no constant buffer at all.
    pub(super) fn read(self, buf: &[u8]) -> Option<FragmentUniforms> {
        if buf.len() < self.buffer_size() {
            return None;
        }
        Some(FragmentUniforms {
            clip: if self.mask {
                Some(floats(buf, if self.underlay { 16 } else { 0 })?)
            } else {
                None
            },
            underlay_color: if self.underlay {
                Some(half4(buf, 0)?)
            } else {
                None
            },
        })
    }

    /// Inputs are perspective-correct interpolated vertex varyings. Sample
    /// alpha values are from the actual bound texture/sampler at TEXCOORD0.xy
    /// and TEXCOORD3.xy respectively; this function never fabricates samples.
    /// None means discarded fragment or a rejected incompatible input.
    pub(super) fn shade(
        self,
        input: &Output,
        uniforms: &FragmentUniforms,
        main_alpha: f32,
        underlay_alpha: Option<f32>,
    ) -> Option<[f32; 4]> {
        const THRESHOLD: f32 = -0.00100000005;
        let main = half(main_alpha);
        let color0 = input.color0.map(half);
        let t1 = input.texcoord1.map(half);
        let t2 = input.texcoord2.map(half);
        let mask_factor = if self.mask {
            let rect = uniforms.clip?;
            let a = ((-rect[0] + rect[2] - t2[0].abs()) * t2[2]).clamp(0., 1.);
            let b = ((-rect[1] + rect[3] - t2[1].abs()) * t2[3]).clamp(0., 1.);
            half(b * a)
        } else {
            1.
        };

        if !self.underlay {
            if input.underlay.is_some() {
                return None;
            }
            let coverage = half(main.mul_add(t1[0], -t1[3])).clamp(0., 1.);
            let mut out = color0.map(|x| half(coverage * x));
            if self.cutout {
                let test = if self.mask {
                    half(out[3].mul_add(mask_factor, half(THRESHOLD)))
                } else {
                    half(color0[3].mul_add(coverage, half(THRESHOLD)))
                };
                if test < 0. {
                    return None;
                }
            }
            if self.mask {
                out = out.map(|x| half(mask_factor * x));
            }
            return Some(out);
        }

        let underlay = input.underlay?;
        let under = half(underlay_alpha?);
        let t4 = underlay.texcoord4.map(half);
        let under_color = uniforms.underlay_color?;
        let under_coverage = half(under.mul_add(t4[0], -t4[1])).clamp(0., 1.);
        let premul_under = [
            half(under_color[0] * under_color[3]),
            half(under_color[1] * under_color[3]),
            half(under_color[2] * under_color[3]),
            under_color[3],
        ];
        let color1 = input.color1.map(half);
        // z is the face/outline boundary and y the outside edge.
        let face_mix = half(main.mul_add(t1[0], -t1[2])).clamp(0., 1.);
        let fill = half(main.mul_add(t1[0], -t1[1])).clamp(0., 1.);
        let face_outline: [f32; 4] =
            std::array::from_fn(|i| half(face_mix.mul_add(half(color0[i] - color1[i]), color1[i])));
        let main_color = face_outline.map(|x| half(fill * x));
        let remaining = half((-face_outline[3]).mul_add(fill, 1.));
        let mut out: [f32; 4] = std::array::from_fn(|i| {
            (under_coverage * premul_under[i]).mul_add(remaining, main_color[i])
        });
        if self.mask {
            out = out.map(|x| half(x * mask_factor));
        }
        let vertex_alpha = underlay.texcoord3[2];
        if self.cutout && half(out[3].mul_add(vertex_alpha, THRESHOLD)) < 0. {
            return None;
        }
        Some(out.map(|x| half(x * vertex_alpha)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn put(b: &mut [u8], p: usize, v: &[f32]) {
        for (i, &x) in v.iter().enumerate() {
            b[p + i * 4..p + i * 4 + 4].copy_from_slice(&x.to_le_bytes());
        }
    }
    fn identity(b: &mut [u8], p: usize) {
        for i in 0..4 {
            put(b, p + 20 * i, &[1.]);
        }
    }
    fn uniform_data(variant: Variant) -> Vec<u8> {
        let mut b = vec![0; variant.buffer_size()];
        put(&mut b, 0, &[1., 2., 10.]);
        put(&mut b, 16, &[100., 100.]);
        for offset in [32, 96, 160, 224] {
            identity(&mut b, offset);
        }
        for (i, bits) in [0x3800u16, 0x3c00, 0x3c00, 0x3800].into_iter().enumerate() {
            b[288 + i * 2..290 + i * 2].copy_from_slice(&bits.to_le_bytes());
        }
        let (ratio, clip, gradient, scale) = match variant {
            Variant::FaceOutline => (324, 336, 360, 364),
            Variant::Underlay => (340, 368, 400, 404),
        };
        put(&mut b, ratio, &[1.]);
        put(&mut b, clip, &[-10., -10., 10., 10.]);
        put(&mut b, gradient, &[1.]);
        put(&mut b, scale, &[1., 1.]);
        if variant == Variant::Underlay {
            put(&mut b, 316, &[1., -2.]);
            put(&mut b, 344, &[1.]);
            put(&mut b, 392, &[100., 100.]);
        }
        b
    }
    fn vertex(variant: Variant) -> Output {
        let b = uniform_data(variant);
        assert!(Uniforms::read(variant, &b[..b.len() - 1]).is_none());
        Uniforms::read(variant, &b).unwrap().shade(
            [1., 2., 3., 1.],
            [0., 0., 1.],
            [0.5; 4],
            [0.25, 0.5],
            [0., 1.],
        )
    }

    #[test]
    fn mobile_face_outline_preserves_varyings_and_half_tint() {
        let o = vertex(Variant::FaceOutline);
        assert_eq!(o.position, [1., 2., 3., 1.]);
        assert_eq!(o.color0, [0.0625, 0.125, 0.125, 0.25]);
        assert_eq!(o.color1, o.color0);
        assert_eq!(o.texcoord0, [0.25, 0.5, 0.55, 0.6]);
        assert_eq!(o.texcoord2, [2., 4., 25., 25.]);
        let scale = 1.5 / (0.01f32.mul_add(0.01, 0.01 * 0.01)).sqrt();
        assert_eq!(
            o.texcoord1,
            [
                half(scale),
                half(0.5 * scale - 0.5),
                half(0.5 * scale - 0.5),
                half(0.5 * scale - 0.5)
            ]
        );
        assert!(o.underlay.is_none());
    }

    #[test]
    fn underlay_preserves_separate_vertex_alpha_and_offset() {
        let o = vertex(Variant::Underlay);
        assert_eq!(o.color0, [0.125, 0.25, 0.25, 0.5]);
        assert_eq!(o.color0, o.color1);
        let u = o.underlay.unwrap();
        assert!((u.texcoord3[0] - 0.24).abs() < 1e-6);
        assert!((u.texcoord3[1] - 0.52).abs() < 1e-6);
        assert_eq!(&u.texcoord3[2..], &[0.5, 0.]);
        assert_eq!(u.texcoord4, [o.texcoord1[0], o.texcoord1[3]]);
    }

    #[test]
    fn rejects_unrecognized_programs() {
        assert_eq!(classify("vertex A xlatMtlMain(){return A();}"), None);
    }
    fn fragment_input(with_underlay: bool) -> Output {
        Output {
            position: [0., 0., 0., 1.],
            color0: [0.5, 0., 0., 0.5],
            color1: [0., 0.5, 0., 0.5],
            texcoord0: [0.25, 0.5, 0., 0.],
            texcoord1: [2., 0., 1., 0.5],
            texcoord2: [0., 0., 0.25, 0.5],
            underlay: with_underlay.then_some(UnderlayOutput {
                texcoord3: [0.2, 0.5, 0.5, 0.],
                texcoord4: [2., 0.5],
            }),
        }
    }

    #[test]
    fn face_fragment_uses_real_distance_and_optional_clip() {
        let v = fragment_input(false);
        let plain = Fragment {
            underlay: false,
            mask: false,
            cutout: false,
        };
        let empty = plain.read(&[]).unwrap();
        assert_eq!(
            plain.shade(&v, &empty, 0.5, None),
            Some([0.25, 0., 0., 0.25])
        );
        assert!(Fragment {
            cutout: true,
            ..plain
        }
        .shade(&v, &empty, 0., None)
        .is_none());
        let clipped = Fragment {
            mask: true,
            ..plain
        };
        let mut b = [0; 16];
        put(&mut b, 0, &[0., 0., 2., 1.]);
        assert_eq!(
            clipped.shade(&v, &clipped.read(&b).unwrap(), 0.5, None),
            Some([0.0625, 0., 0., 0.0625])
        );
        assert!(plain.compatible(Variant::FaceOutline));
        assert!(!plain.compatible(Variant::Underlay));
        assert!(plain
            .shade(&fragment_input(true), &empty, 0.5, None)
            .is_none());
    }

    #[test]
    fn underlay_fragment_samples_twice_and_composites_before_vertex_alpha() {
        let v = fragment_input(true);
        let plain = Fragment {
            underlay: true,
            mask: false,
            cutout: false,
        };
        let mut b = [0; 32];
        for (i, bits) in [0x0000u16, 0x0000, 0x3c00, 0x3c00].into_iter().enumerate() {
            b[i * 2..i * 2 + 2].copy_from_slice(&bits.to_le_bytes());
        }
        // Main alpha .5 -> full green outline, remaining .5. Underlay
        // alpha .5 -> coverage .5 blue, composited .25 then vertex alpha .5.
        let u = plain.read(&b[..8]).unwrap();
        assert_eq!(
            plain.shade(&v, &u, 0.5, Some(0.5)),
            Some([0., 0.25, 0.125, 0.375])
        );
        assert!(plain.shade(&v, &u, 0.5, None).is_none());
        assert!(plain
            .shade(&fragment_input(false), &u, 0.5, Some(0.5))
            .is_none());
        assert!(plain.compatible(Variant::Underlay));
        assert!(!plain.compatible(Variant::FaceOutline));
        let clipped = Fragment {
            mask: true,
            ..plain
        };
        put(&mut b, 16, &[0., 0., 2., 1.]);
        assert!(clipped.read(&b[..31]).is_none());
        assert_eq!(
            clipped.shade(&v, &clipped.read(&b).unwrap(), 0.5, Some(0.5)),
            Some([0., 0.0625, 0.03125, 0.09375])
        );
        assert!(Fragment {
            cutout: true,
            ..plain
        }
        .shade(&v, &u, 0., Some(0.))
        .is_none());
    }

    #[test]
    fn face_raster_packing_matches_full_varyings_without_underlay_aliasing() {
        let b = uniform_data(Variant::FaceOutline);
        let u = Uniforms::read(Variant::FaceOutline, &b).unwrap();
        let args = (
            [1., 2., 3., 1.],
            [0., 0., 1.],
            [0.5; 4],
            [0.25, 0.5],
            [0., 1.],
        );
        let v = u
            .shade_face_vertex(args.0, args.1, args.2, args.3, args.4)
            .unwrap();
        let full = u.shade(args.0, args.1, args.2, args.3, args.4);
        assert_eq!(v.field, full.texcoord1);
        assert_eq!(v.mask, full.texcoord2);
        let f = Fragment {
            underlay: false,
            mask: true,
            cutout: false,
        };
        let mut b = [0; 16];
        put(&mut b, 0, &[-10., -10., 10., 10.]);
        let clip = f.face_clip(&b).unwrap();
        let a = f.shade(&full, &f.read(&b).unwrap(), 0.8, None);
        let p = f.shade_face_packed(v.color, v.field, v.mask, clip, 0.8);
        assert_eq!(a, p);
        let u = Uniforms::read(Variant::Underlay, &uniform_data(Variant::Underlay)).unwrap();
        assert!(u
            .shade_face_vertex(args.0, args.1, args.2, args.3, args.4)
            .is_none());
    }

    #[test]
    fn underlay_raster_packing_matches_full_fragment_and_both_uvs() {
        let b = uniform_data(Variant::Underlay);
        let u = Uniforms::read(Variant::Underlay, &b).unwrap();
        let args = (
            [1., 2., 3., 1.],
            [0., 0., 1.],
            [0.5; 4],
            [0.25, 0.5],
            [0., 1.],
        );
        let v = u
            .shade_raster_vertex(args.0, args.1, args.2, args.3, args.4)
            .unwrap();
        let full = u.shade(args.0, args.1, args.2, args.3, args.4);
        let uv3 = full.underlay.unwrap().texcoord3;
        assert_eq!(v.uv2, [uv3[0], uv3[1]]);
        assert_eq!(v.extra, uv3[2]);
        assert_eq!(&v.aux[..4], &full.color1);
        assert_eq!(&v.aux[4..], &full.underlay.unwrap().texcoord4);
        let f = Fragment {
            underlay: true,
            mask: true,
            cutout: false,
        };
        let mut b = [0; 32];
        for i in 0..4 {
            b[i * 2..i * 2 + 2].copy_from_slice(&0x3800u16.to_le_bytes());
        }
        put(&mut b, 16, &[-10., -10., 10., 10.]);
        let (under, clip) = f.raster_uniforms(&b).unwrap();
        let a = f.shade(&full, &f.read(&b).unwrap(), 0.55, Some(0.7));
        let p = f.shade_underlay_packed(
            v.color, v.field, v.mask, v.aux, v.extra, clip, under, 0.55, 0.7,
        );
        assert_eq!(a, p);
    }
}
