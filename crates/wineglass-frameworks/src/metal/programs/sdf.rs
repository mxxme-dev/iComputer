//! Exact TMP screen-space distance field face/outline variants.
mod uniforms;
use super::{mesh, Stage};
use crate::metal::ui_shader::{half, signature, Vertex};
pub(super) fn classify(source: &str) -> Option<Stage> {
    match signature(source) {
        (4838, 0x127fdd9b6e899e8a4376cc12da07794c) => Some(Stage::TextCoreVertex),
        (1806, 0x92ec2c8d7cc14452ba9ed8d36d5685c6) => Some(Stage::TextCoreFragment),
        (5209, 0x700d68412aeaf41ea7f2e1d0ebaf4f20) => Some(Stage::UnderlayVertex),
        (5437, 0xbd8ad482e891333ffbeda3e55b28e586) => Some(Stage::UnderlayFragment),
        (7155, 0x35763148eef2aa44d109beba0626c5bf) => Some(Stage::DistanceVertex),
        (4205, 0x398e0e8867e916af49dea913f2173eb0) => Some(Stage::DistanceFragment(false)),
        (4591, 0x1c9088742c49dfa39bdeab359e1f0749) => Some(Stage::DistanceFragment(true)),
        (4475, 0x1c5fbad58a1497193d5a81c88d67ed6c) => Some(Stage::SdfVertex),
        (4568, 0xf4d0b546ba6fa443b9c9a52dd5b4dc50) => Some(Stage::SdfFragment(false)),
        (5457, 0x16cc3f2eb0daf124e52e2d36716dd510) => Some(Stage::SdfFragment(true)),
        _ => None,
    }
}
fn f(b: &[u8], i: usize) -> Option<f32> {
    let x = f32::from_le_bytes(b.get(i..i + 4)?.try_into().ok()?);
    x.is_finite().then_some(x)
}
fn v(b: &[u8], i: usize) -> Option<[f32; 4]> {
    mesh::vector(b.get(i..i + 16)?)
}
fn mat(b: &[u8], i: usize) -> Option<[[f32; 4]; 4]> {
    Some([v(b, i)?, v(b, i + 16)?, v(b, i + 32)?, v(b, i + 48)?])
}
pub(super) struct Transform {
    dilate: f32,
    weight: [f32; 2],
    ratio: f32,
    offset: [f32; 2],
    clip: [f32; 4],
    face: [f32; 4],
    outline: [f32; 4],
    object: [[f32; 4]; 4],
    vp: [[f32; 4]; 4],
}
impl Transform {
    pub(super) fn read(g: &[u8], d: &[u8], frame: &[u8]) -> Option<Self> {
        Self::checked(g, d, frame).ok()
    }
    pub(super) fn checked(g: &[u8], d: &[u8], frame: &[u8]) -> Result<Self, uniforms::Error> {
        let g = uniforms::Block(g, 0);
        Ok(Self {
            dilate: g.scalar(0, "face-dilate")?,
            weight: [g.scalar(80, "normal-weight")?, g.scalar(84, "bold-weight")?],
            ratio: g.scalar(88, "scale-ratio-a")?,
            offset: [
                g.scalar(92, "vertex-offset-x")?,
                g.scalar(96, "vertex-offset-y")?,
            ],
            clip: g.clip(112)?,
            face: g.vec4(128, "face-uv-transform")?,
            outline: g.vec4(144, "outline-uv-transform")?,
            object: uniforms::Block(d, 2).mat(0, "object-to-world")?,
            vp: uniforms::Block(frame, 3).mat(272, "view-projection")?,
        })
    }
    pub(super) fn shade(
        &self,
        p: [f32; 4],
        color: [f32; 4],
        uv: [f32; 4],
        material_uv: [f32; 4],
    ) -> Option<Vertex> {
        let xy = [p[0] + self.offset[0], p[1] + self.offset[1]];
        let m = &self.object;
        let world: [f32; 4] = std::array::from_fn(|i| {
            m[2][i].mul_add(p[2], m[0][i].mul_add(xy[0], xy[1] * m[1][i])) + m[3][i]
        });
        let m = &self.vp;
        let pos: [f32; 4] = std::array::from_fn(|i| {
            m[3][i].mul_add(
                world[3],
                m[2][i].mul_add(world[2], m[0][i].mul_add(world[0], world[1] * m[1][i])),
            )
        });
        let bold = if uv[3] <= 0. { 1_f32 } else { 0. };
        let weight = bold
            .mul_add(self.weight[1] - self.weight[0], self.weight[0])
            .mul_add(0.25, self.dilate)
            * self.ratio
            * 0.5;
        let tx = |st: [f32; 4]| {
            [
                material_uv[0].mul_add(st[0], st[2]),
                material_uv[1].mul_add(st[1], st[3]),
            ]
        };
        let outline = tx(self.outline);
        let mask = [
            xy[0].mul_add(2., -self.clip[0]) - self.clip[2],
            xy[1].mul_add(2., -self.clip[1]) - self.clip[3],
            outline[0],
            outline[1],
        ];
        if !pos.iter().chain(mask.iter()).all(|x| x.is_finite()) || !weight.is_finite() {
            return None;
        }
        Some(Vertex {
            pos,
            color,
            uv: [uv[0], uv[1]],
            uv2: tx(self.face),
            mask,
            extra: weight,
            aux: [0.; 6],
            field: [0.; 4],
        })
    }
}
pub(super) struct TextCoreTransform {
    face: [f32; 4],
    dilate: f32,
    weight: [f32; 2],
    ratio: f32,
    offset: [f32; 2],
    scale: f32,
    gui: [[f32; 4]; 4],
    object: [[f32; 4]; 4],
    view: [[f32; 4]; 4],
    vp: [[f32; 4]; 4],
}
impl TextCoreTransform {
    pub(super) fn read(g: &[u8], d: &[u8], fr: &[u8]) -> Option<Self> {
        let scale = (f(g, 76)? + 1.) * (f(g, 72)? * 1.33329999) / f(g, 156)?;
        if !scale.is_finite() || scale <= 0. {
            return None;
        }
        Some(Self {
            face: v(g, 0)?,
            dilate: f(g, 16)?,
            weight: [f(g, 52)?, f(g, 56)?],
            ratio: f(g, 60)?,
            offset: [f(g, 64)?, f(g, 68)?],
            scale,
            gui: mat(g, 80)?,
            object: mat(d, 0)?,
            view: mat(fr, 144)?,
            vp: mat(fr, 272)?,
        })
    }
    pub(super) fn shade(
        &self,
        p: [f32; 4],
        color: [f32; 4],
        uv: [f32; 4],
        style: [f32; 4],
    ) -> Option<Vertex> {
        let point = |xy: [f32; 2]| -> [f32; 4] {
            let m = &self.object;
            std::array::from_fn(|i| {
                m[2][i].mul_add(p[2], m[0][i].mul_add(xy[0], xy[1] * m[1][i])) + m[3][i]
            })
        };
        let apply = |m: &[[f32; 4]; 4], a: [f32; 4]| -> [f32; 4] {
            std::array::from_fn(|i| {
                m[3][i].mul_add(
                    a[3],
                    m[2][i].mul_add(a[2], m[0][i].mul_add(a[0], a[1] * m[1][i])),
                )
            })
        };
        let pos = apply(
            &self.vp,
            point([p[0] + self.offset[0], p[1] + self.offset[1]]),
        );
        // GUI clipping uses unshifted original position, unlike raster position.
        let view = apply(&self.view, point([p[0], p[1]]));
        let uv2 = std::array::from_fn(|i| {
            self.gui[0][i].mul_add(view[0], view[1] * self.gui[1][i]) + self.gui[3][i]
        });
        let mut color: [f32; 4] = std::array::from_fn(|i| color[i] * self.face[i]);
        for i in 0..3 {
            color[i] *= color[3];
        }
        let bold = if style[1] <= 0. { 1_f32 } else { 0. };
        let weight = bold
            .mul_add(self.weight[1] - self.weight[0], self.weight[0])
            .mul_add(0.25, self.dilate)
            * self.ratio;
        let extra = (-weight).mul_add(0.5, 0.5);
        Some(Vertex {
            pos,
            color,
            uv: [uv[0], uv[1]],
            uv2,
            mask: [0.; 4],
            extra,
            aux: [0.; 6],
            field: [self.scale, 0., 0., 0.],
        })
    }
}
pub(super) fn textcore_softness(g: &[u8]) -> Option<f32> {
    Some(f(g, 0)? * f(g, 4)?)
}
pub(in crate::metal) fn shade_textcore(
    color: [f32; 4],
    bias: f32,
    scale: f32,
    delta: f32,
    soft: f32,
    main: [f32; 4],
    clip: [f32; 4],
) -> Option<[f32; 4]> {
    let scale = scale / delta;
    let scale = scale / soft.mul_add(scale, 1.);
    if !scale.is_finite() || scale <= 0. {
        return None;
    }
    let amount = (half(main[3]) - bias).mul_add(scale, 0.5).clamp(0., 1.);
    Some(color.map(|x| (amount * x) * half(clip[3])))
}
pub(super) struct UnderlayTransform {
    base: Transform,
    offset: [f32; 2],
    pub color: [f32; 4],
}
impl UnderlayTransform {
    pub(super) fn read(g: &[u8], d: &[u8], frame: &[u8]) -> Option<Self> {
        let base = Transform {
            dilate: f(g, 0)?,
            weight: [f(g, 104)?, f(g, 108)?],
            ratio: f(g, 112)?,
            offset: [f(g, 120)?, f(g, 124)?],
            clip: v(g, 128)?.map(|x| x.clamp(-2e10, 2e10)),
            face: v(g, 160)?,
            outline: v(g, 176)?,
            object: mat(d, 0)?,
            vp: mat(frame, 272)?,
        };
        let ratio = f(g, 116)?;
        let gradient = f(g, 152)?;
        let raw = v(g, 80)?;
        let color = [
            raw[0] * raw[3],
            raw[1] * raw[3],
            raw[2] * raw[3],
            half(raw[3]),
        ];
        let offset = [
            -(f(g, 96)? * ratio) * gradient / f(g, 144)?,
            -(f(g, 100)? * ratio) * gradient / f(g, 148)?,
        ];
        offset
            .iter()
            .chain(color.iter())
            .all(|x| x.is_finite())
            .then_some(Self {
                base,
                color,
                offset,
            })
    }
    pub(super) fn shade(
        &self,
        p: [f32; 4],
        color: [f32; 4],
        uv: [f32; 4],
        material_uv: [f32; 4],
    ) -> Option<Vertex> {
        let mut v = self.base.shade(p, color, uv, material_uv)?;
        v.field = [uv[0] + self.offset[0], uv[1] + self.offset[1], 0., 0.];
        Some(v)
    }
}
pub(super) struct DistanceTransform {
    base: Transform,
    softness: f32,
    width: f32,
    soft_clip: [f32; 2],
    gradient: f32,
    scale: [f32; 2],
    perspective: f32,
    sharp: f32,
    screen: [f32; 2],
    camera: [f32; 3],
    inverse: [[f32; 4]; 4],
    projection: [[f32; 4]; 4],
}
impl DistanceTransform {
    pub(super) fn read(g: &[u8], cam: &[u8], draw: &[u8], frame: &[u8]) -> Option<Self> {
        let mut base = Transform::read(g, draw, frame)?;
        // Unlike SSD, the ordinary field has distinct face and outline offsets.
        base.face = v(g, 160)?;
        base.outline = v(g, 176)?;
        Some(Self {
            base,
            softness: f(g, 4)?,
            width: f(g, 8)?,
            soft_clip: [f(g, 128)?.max(f(g, 192)?), f(g, 132)?.max(f(g, 196)?)],
            gradient: f(g, 136)?,
            scale: [f(g, 140)?, f(g, 144)?],
            perspective: f(g, 148)?,
            sharp: f(g, 152)?,
            screen: [f(cam, 96)?, f(cam, 100)?],
            camera: [f(cam, 64)?, f(cam, 68)?, f(cam, 72)?],
            inverse: mat(draw, 64)?,
            projection: mat(frame, 80)?,
        })
    }
    pub(super) fn shade(
        &self,
        p: [f32; 4],
        normal: [f32; 4],
        color: [f32; 4],
        uv: [f32; 4],
        material_uv: [f32; 4],
    ) -> Option<Vertex> {
        let mut v = self.base.shade(p, color.map(half), uv, material_uv)?;
        let proj = &self.projection;
        let pixel: [f32; 2] = std::array::from_fn(|i| {
            v.pos[3]
                / (proj[0][i]
                    .mul_add(self.screen[0], self.screen[1] * proj[1][i])
                    .abs()
                    * self.scale[i])
        });
        let inv = 1. / (pixel[0] * pixel[0] + pixel[1] * pixel[1]).sqrt();
        let scaled = (self.sharp + 1.) * (uv[3].abs() * self.gradient);
        let mut scale = inv * scaled;
        if proj[3][3] == 0. {
            let xy = [p[0] + self.base.offset[0], p[1] + self.base.offset[1]];
            let m = &self.base.object;
            let view: [f32; 3] = std::array::from_fn(|i| {
                self.camera[i]
                    - m[3][i].mul_add(
                        p[3],
                        m[2][i].mul_add(p[2], m[0][i].mul_add(xy[0], xy[1] * m[1][i])),
                    )
            });
            let dot =
                |a: [f32; 3], b: [f32; 3]| a[2].mul_add(b[2], a[1].mul_add(b[1], a[0] * b[0]));
            let norm = |a: [f32; 3]| -> Option<[f32; 3]> {
                let len = dot(a, a).sqrt();
                (len > 0. && len.is_finite()).then(|| a.map(|x| x / len))
            };
            let a = [normal[0], normal[1], normal[2]];
            let n = norm(std::array::from_fn(|i| {
                dot(a, self.inverse[i][..3].try_into().unwrap())
            }))?;
            let view = norm(view)?;
            let lower = (1. - self.perspective) * scale.abs();
            scale = dot(n, view)
                .abs()
                .mul_add(inv.mul_add(scaled, -lower), lower);
        }
        if scale <= 0. || !scale.is_finite() {
            return None;
        }
        let threshold = 0.5 / scale;
        // Extra lanes: outline UV and per-vertex alpha cutoff/bias. Mask retains clip softness.
        let bias = (-v.extra).mul_add(1., 0.5);
        let cutoff = (-self.width).mul_add(self.base.ratio, 1.);
        let cutoff = (-self.softness)
            .mul_add(self.base.ratio, cutoff)
            .mul_add(0.5, -threshold)
            - v.extra;
        v.field = [v.mask[2], v.mask[3], cutoff, threshold + bias];
        v.mask[2] = 0.25 / self.soft_clip[0].mul_add(0.25, pixel[0]);
        v.mask[3] = 0.25 / self.soft_clip[1].mul_add(0.25, pixel[1]);
        v.extra = scale;
        v.mask
            .iter()
            .chain(v.field.iter())
            .all(|x| x.is_finite())
            .then_some(v)
    }
}
#[derive(Clone, Debug)]
pub(in crate::metal) struct Material {
    pub face_speed: [f32; 2],
    pub outline_speed: [f32; 2],
    pub time: f32,
    face: [f32; 4],
    outline: [f32; 4],
    width: f32,
    softness: f32,
    ratio: f32,
    height: f32,
    gradient: f32,
    sharp: f32,
    clip: [f32; 4],
    clip_soft: [f32; 2],
    underlay: Option<UnderlayMaterial>,
}
#[derive(Clone, Debug)]
struct UnderlayMaterial {
    color: [f32; 4],
    dilate: f32,
    softness: f32,
}
impl Material {
    #[cfg(test)]
    pub(super) fn read(g: &[u8], camera: &[u8], clip: bool) -> Option<Self> {
        Self::checked(g, camera, clip).ok()
    }
    pub(super) fn checked(g: &[u8], camera: &[u8], clip: bool) -> Result<Self, uniforms::Error> {
        let g = uniforms::Block(g, 0);
        let (base, rect, soft) = if clip {
            (
                104,
                g.vec4(80, "clip-rect")?,
                [
                    g.scalar(96, "mask-softness-x")?
                        .max(g.scalar(116, "ui-softness-x")?),
                    g.scalar(100, "mask-softness-y")?
                        .max(g.scalar(120, "ui-softness-y")?),
                ],
            )
        } else {
            (72, [0.; 4], [0.; 2])
        };
        let out = Self {
            face_speed: [
                g.scalar(0, "face-uv-speed-x")?,
                g.scalar(4, "face-uv-speed-y")?,
            ],
            outline_speed: [
                g.scalar(36, "outline-uv-speed-x")?,
                g.scalar(40, "outline-uv-speed-y")?,
            ],
            time: uniforms::Block(camera, 1).scalar(4, "time-y")?,
            face: g.vec4(16, "face-color")?,
            outline: g.vec4(48, "outline-color")?,
            width: g.scalar(64, "outline-width")?,
            softness: g.scalar(32, "outline-softness")?,
            ratio: g.scalar(68, "scale-ratio-a")?,
            height: g.scalar(base, "texture-height")?,
            gradient: g.scalar(base + 4, "gradient-scale")?,
            sharp: g.scalar(base + 8, "sharpness")?,
            clip: rect,
            clip_soft: soft,
            underlay: None,
        };
        // Unsupported domains stay rejected; do not silently substitute a
        // font atlas size, sharpness or transform from another material.
        if out.height <= 0. {
            return Err(g.err(base, "texture-height", "not-positive"));
        }
        if out.gradient <= 0. {
            return Err(g.err(base + 4, "gradient-scale", "not-positive"));
        }
        if out.sharp <= -1. {
            return Err(g.err(base + 8, "sharpness", "not-above-minus-one"));
        }
        if !(out.width * out.ratio >= 0.) {
            return Err(g.err(64, "outline-width*scale-ratio-a", "not-nonnegative"));
        }
        if !(out.softness * out.ratio >= 0.) {
            return Err(g.err(32, "outline-softness*scale-ratio-a", "not-nonnegative"));
        }
        Ok(out)
    }
    pub(super) fn read_underlay(g: &[u8], cam: &[u8], color: [f32; 4]) -> Option<Self> {
        let ratio = f(g, 80)?;
        let out = Self {
            face_speed: [f(g, 0)?, f(g, 4)?],
            outline_speed: [f(g, 36)?, f(g, 40)?],
            time: f(cam, 4)?,
            face: v(g, 16)?,
            outline: v(g, 48)?,
            width: f(g, 64)?,
            softness: f(g, 32)?,
            ratio: f(g, 76)?,
            height: f(g, 84)?,
            gradient: f(g, 88)?,
            sharp: f(g, 92)?,
            clip: [0.; 4],
            clip_soft: [0.; 2],
            underlay: Some(UnderlayMaterial {
                color,
                dilate: f(g, 68)? * ratio,
                softness: f(g, 72)? * ratio,
            }),
        };
        (out.height > 0.
            && out.gradient > 0.
            && out.sharp > -1.
            && out.width * out.ratio >= 0.
            && out.softness * out.ratio >= 0.
            && out.underlay.as_ref()?.softness >= 0.)
            .then_some(out)
    }
    pub(super) fn read_distance(g: &[u8], cam: &[u8], clip: bool) -> Option<Self> {
        let out = Self {
            face_speed: [f(g, 0)?, f(g, 4)?],
            outline_speed: [f(g, 36)?, f(g, 40)?],
            time: f(cam, 4)?,
            face: v(g, 16)?,
            outline: v(g, 48)?,
            width: f(g, 64)?,
            softness: f(g, 32)?,
            ratio: f(g, 68)?,
            height: 0.,
            gradient: 0.,
            sharp: 0.,
            clip: if clip { v(g, 80)? } else { [0.; 4] },
            clip_soft: [0.; 2],
            underlay: None,
        };
        (out.width * out.ratio >= 0. && out.softness * out.ratio >= 0.).then_some(out)
    }
    pub(in crate::metal) fn shade_distance(
        &self,
        clip: bool,
        color: [f32; 4],
        mask: [f32; 4],
        scale: f32,
        field: [f32; 4],
        main: [f32; 4],
        face: [f32; 4],
        outline: [f32; 4],
    ) -> Option<[f32; 4]> {
        let alpha = half(main[3]);
        if alpha < field[2] || scale <= 0. || !scale.is_finite() {
            return None;
        }
        self.shade_core(
            clip,
            true,
            color.map(half),
            mask,
            scale,
            field[3] - alpha,
            face,
            outline,
            None,
        )
    }
    pub(in crate::metal) fn shade(
        &self,
        clip: bool,
        color: [f32; 4],
        mask: [f32; 4],
        weight: f32,
        delta: f32,
        main: [f32; 4],
        face: [f32; 4],
        outline: [f32; 4],
    ) -> Option<[f32; 4]> {
        let scale = (self.sharp + 1.) * ((1. / ((delta * self.height) * 0.75)) * self.gradient);
        if !scale.is_finite() || scale <= 0. {
            return None;
        }
        let d = (0.5 / scale + (0.5 - weight)) - half(main[3]);
        self.shade_core(clip, false, color, mask, scale, d, face, outline, None)
    }
    pub(in crate::metal) fn shade_underlay(
        &self,
        color: [f32; 4],
        weight: f32,
        delta: f32,
        main: [f32; 4],
        face: [f32; 4],
        outline: [f32; 4],
        underlay_alpha: f32,
    ) -> Option<[f32; 4]> {
        let scale = (self.sharp + 1.) * ((1. / ((delta * self.height) * 0.75)) * self.gradient);
        if !scale.is_finite() || scale <= 0. {
            return None;
        }
        let d = (0.5 / scale + (0.5 - weight)) - half(main[3]);
        self.shade_core(
            false,
            false,
            color,
            [0.; 4],
            scale,
            d,
            face,
            outline,
            Some((weight, half(underlay_alpha))),
        )
    }
    fn shade_core(
        &self,
        clip: bool,
        distance: bool,
        color: [f32; 4],
        mask: [f32; 4],
        scale: f32,
        d: f32,
        face: [f32; 4],
        outline: [f32; 4],
        underlay: Option<(f32, f32)>,
    ) -> Option<[f32; 4]> {
        let outline_width = scale * (self.width * self.ratio);
        let extent = half(outline_width * 0.5);
        let edge = half(d.mul_add(scale, -extent));
        let mix = half(
            half(half(outline_width.min(1.)).sqrt()) * half(d.mul_add(scale, extent)).clamp(0., 1.),
        );
        let softness = self.softness * self.ratio;
        let smoothing = half((scale * softness).mul_add(0.5, edge));
        let coverage = half(1. - half(smoothing / half(softness.mul_add(scale, 1.))).clamp(0., 1.));
        let face = face.map(half);
        let outline = outline.map(half);
        let outline_material: [f32; 4] = std::array::from_fn(|i| outline[i] * self.outline[i]);
        let face_alpha = face[3] * self.face[3];
        let base: [f32; 4] = std::array::from_fn(|i| {
            let v = if i < 3 {
                let tint = if distance {
                    half(color[i] * half(self.face[i]))
                } else {
                    color[i] * self.face[i]
                };
                let rgb = tint * face[i];
                let diff =
                    half(outline_material[i].mul_add(outline_material[3], -half(rgb * face_alpha)));
                half(rgb.mul_add(face_alpha, half(mix * diff)))
            } else {
                let diff = half(self.outline[3].mul_add(outline[3], -face_alpha));
                half(half(self.face[3]).mul_add(face[3], half(mix * diff)))
            };
            v
        });
        let mut out = base.map(|v| half(v * coverage));
        if let Some((weight, alpha)) = underlay {
            let u = self.underlay.as_ref()?;
            let remain = half((-base[3]).mul_add(coverage, 1.));
            let under_scale = scale / u.softness.mul_add(scale, 1.);
            let threshold = (0.5 - weight).mul_add(under_scale, -0.5);
            let threshold = (-(under_scale * u.dilate)).mul_add(0.5, threshold);
            let amount = alpha.mul_add(under_scale, -threshold).clamp(0., 1.);
            return Some(std::array::from_fn(|i| {
                half((amount * u.color[i]).mul_add(remain, out[i]) * color[3])
            }));
        }
        if clip {
            let mask_coverage: [f32; 2] = std::array::from_fn(|i| {
                let inv = if distance {
                    mask[2 + i]
                } else {
                    0.25 / self.clip_soft[i].mul_add(0.25, 1. / scale)
                };
                ((self.clip[i + 2] - self.clip[i] - mask[i].abs()) * inv).clamp(0., 1.)
            });
            let x = half(mask_coverage[0] * mask_coverage[1]);
            out = out.map(|v| half(v * x));
        }
        Some(out.map(|v| half(v * color[3])))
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
    fn textcore_real_view_clip_matrix_and_independent_alpha_sample() {
        use crate::metal::ui_geometry as geo;
        let mut g = [0; 160];
        put(&mut g, 0, &[1., 1., 1., 1.]);
        put(&mut g, 52, &[0., 0., 1., 0.125, 0., 6., 0.]);
        let gui = [
            0.5, 0., 0., 0., 0., 0.5, 0., 0., 0., 0., 1., 0., 0.5, 0.5, 0., 1.,
        ];
        put(&mut g, 80, &gui);
        put(&mut g, 156, &[2.]);
        let mut d = [0; 64];
        put(&mut d, 0, &ID);
        let mut fr = [0; 336];
        put(&mut fr, 144, &ID);
        put(&mut fr, 272, &ID);
        let t = TextCoreTransform::read(&g, &d, &fr).unwrap();
        let v = t
            .shade(
                [0., 0., 0.5, 1.],
                [1., 0.5, 0.25, 0.5],
                [0.2, 0.3, 0., 0.],
                [0., 1., 0., 0.],
            )
            .unwrap();
        assert_eq!(v.pos, [0.125, 0., 0.5, 1.]);
        assert_eq!(v.uv2, [0.5, 0.5]);
        assert_eq!(v.color, [0.5, 0.25, 0.125, 0.5]);
        assert_eq!(v.extra, 0.5);
        assert_eq!(
            shade_textcore(
                v.color,
                0.5,
                2.,
                0.25,
                0.,
                [0., 0., 0., 1.],
                [0., 0., 0., 0.5]
            ),
            Some([0.25, 0.125, 0.0625, 0.25])
        );
        // Render actual independently sampled GUI clip. Remove raster offset to cover the full viewport.
        put(&mut g, 64, &[0.]);
        let t = TextCoreTransform::read(&g, &d, &fr).unwrap();
        let verts = [[-1., 1.], [1., 1.], [-1., -1.], [1., -1.]].map(|xy| {
            t.shade(
                [xy[0], xy[1], 0.5, 1.],
                [1.; 4],
                [0.5, (xy[1] + 1.) * 0.5, 0., 0.],
                [0., 1., 0., 0.],
            )
            .unwrap()
        });
        let main = [geo::Mip {
            width: 1,
            height: 1,
            bytes: &[1, 2, 3, 255],
        }];
        let clip = [geo::Mip {
            width: 2,
            height: 1,
            bytes: &[1, 2, 3, 64, 1, 2, 3, 192],
        }];
        let uniform = crate::metal::ui_shader::FragUniforms {
            add: [0.; 4],
            clip: [0.; 4],
            outline: [0.; 4],
            lighting: None,
            sdf: None,
        };
        let mut out = [0; 16];
        geo::draw_two(
            &verts,
            &[0, 1, 2, 2, 1, 3],
            geo::Texture {
                format: 70,
                mips: &main,
            },
            geo::Sampler::default(),
            Some((
                geo::Texture {
                    format: 70,
                    mips: &clip,
                },
                geo::Sampler::default(),
            )),
            geo::Raster::default(),
            geo::FragmentOp::TextCore,
            &uniform,
            geo::Plane {
                width: 2,
                height: 2,
                format: 70,
                bytes: &mut out,
            },
            None,
            None,
        )
        .unwrap();
        assert_eq!(
            out,
            [64, 64, 64, 64, 192, 192, 192, 192, 64, 64, 64, 64, 192, 192, 192, 192]
        );
        if let Some(path) = std::env::var_os("WINEGLASS_DIFFUSE_FIXTURE_LOG") {
            let log = std::fs::read_to_string(path).unwrap().replace("\r\n", "\n");
            let src = log
                .split_once("[wineglass:msl-rejected] id=efb65631937cabf3 ")
                .unwrap()
                .1
                .split_once('\n')
                .unwrap()
                .1
                .split_once("\n[wineglass:msl-end]")
                .unwrap()
                .0;
            assert_eq!(classify(src), Some(Stage::TextCoreVertex));
        }
    }
    #[test]
    fn underlay_uses_offset_lookup_into_real_atlas() {
        use crate::metal::ui_geometry as geo;
        let mut g = [0; 192];
        put(&mut g, 80, &[0., 1., 0., 0.5]);
        put(&mut g, 96, &[-1., 0.]);
        put(&mut g, 112, &[1., 1., 0., 0.]);
        put(&mut g, 128, &[-100., -100., 100., 100.]);
        put(&mut g, 144, &[2., 2., 1.]);
        put(&mut g, 160, &[1., 1., 0., 0.]);
        put(&mut g, 176, &[1., 1., 0., 0.]);
        let mut d = [0; 64];
        put(&mut d, 0, &ID);
        let mut frame = [0; 336];
        put(&mut frame, 272, &ID);
        let t = UnderlayTransform::read(&g, &d, &frame).unwrap();
        assert_eq!(t.color, [0., 0.5, 0., 0.5]);
        let verts = [[-1., 1.], [1., 1.], [-1., -1.], [1., -1.]].map(|xy| {
            t.shade(
                [xy[0], xy[1], 0.5, 1.],
                [1.; 4],
                [0.25, (xy[1] + 1.) * 0.5, 0., 1.],
                [0.5, 0.5, 0., 0.],
            )
            .unwrap()
        });
        assert_eq!(verts[0].field[..2], [0.75, 1.]);
        let mut f = [0; 96];
        put(&mut f, 16, &[1.; 4]);
        put(&mut f, 48, &[1.; 4]);
        put(&mut f, 76, &[1., 1., 2., 6., 0.]);
        let m = Material::read_underlay(&f, &[0; 8], t.color).unwrap();
        let uniform = crate::metal::ui_shader::FragUniforms {
            add: [0.; 4],
            clip: [0.; 4],
            outline: [0.; 4],
            lighting: None,
            sdf: Some(m),
        };
        let main = [geo::Mip {
            width: 2,
            height: 1,
            bytes: &[0, 0, 0, 0, 0, 0, 0, 255],
        }];
        let face = [geo::Mip {
            width: 1,
            height: 1,
            bytes: &[255, 0, 0, 255],
        }];
        let outline = [geo::Mip {
            width: 1,
            height: 1,
            bytes: &[0, 0, 255, 255],
        }];
        let s = geo::Sampler::default();
        let mut out = [0; 16];
        geo::draw_three(
            &verts,
            &[0, 1, 2, 2, 1, 3],
            geo::Texture {
                format: 70,
                mips: &main,
            },
            s,
            Some((
                geo::Texture {
                    format: 70,
                    mips: &face,
                },
                s,
            )),
            Some((
                geo::Texture {
                    format: 70,
                    mips: &outline,
                },
                s,
            )),
            geo::Raster::default(),
            geo::FragmentOp::Underlay,
            &uniform,
            geo::Plane {
                width: 2,
                height: 2,
                format: 70,
                bytes: &mut out,
            },
            None,
            None,
        )
        .unwrap();
        assert_eq!(out, [0, 128, 0, 128].repeat(4).as_slice());
        if let Some(path) = std::env::var_os("WINEGLASS_DIFFUSE_FIXTURE_LOG") {
            let log = std::fs::read_to_string(path).unwrap().replace("\r\n", "\n");
            let src = log
                .split_once("[wineglass:msl-rejected] id=f97185e724ff0b32 ")
                .unwrap()
                .1
                .split_once('\n')
                .unwrap()
                .1
                .split_once("\n[wineglass:msl-end]")
                .unwrap()
                .0;
            assert_eq!(classify(src), Some(Stage::UnderlayVertex));
        }
    }
    #[test]
    fn ordinary_distance_orthographic_and_perspective_scale_cutoff_bias() {
        let mut g = [0; 200];
        put(&mut g, 4, &[0.125, 0.25]);
        put(&mut g, 80, &[0., 0., 1., 0., 0.]);
        put(&mut g, 112, &[-1., -1., 1., 1.]);
        put(&mut g, 136, &[1., 1., 1., 0.5, 0.]);
        put(&mut g, 160, &[1., 1., 0., 0.]);
        put(&mut g, 176, &[2., 3., 0.25, 0.5]);
        let mut cam = [0; 104];
        put(&mut cam, 64, &[0., 0., 2.]);
        put(&mut cam, 96, &[8., 8.]);
        let mut draw = [0; 128];
        put(&mut draw, 0, &ID);
        put(&mut draw, 64, &ID);
        let mut frame = [0; 336];
        put(&mut frame, 80, &ID);
        put(&mut frame, 272, &ID);
        let t = DistanceTransform::read(&g, &cam, &draw, &frame).unwrap();
        let uv = [0.2, 0.3, 0., 1.];
        let pos = [0., 0., 0.5, 1.];
        let normal = [0., 0., 1., 0.];
        let mat_uv = [0.25, 0.5, 0., 0.];
        let v = t.shade(pos, normal, [1.; 4], uv, mat_uv).unwrap();
        assert!((v.extra - 8. / 2f32.sqrt()).abs() < 1e-5);
        assert!((v.field[2] - (0.3125 - 0.5 / v.extra)).abs() < 1e-6);
        assert!((v.field[3] - (0.5 + 0.5 / v.extra)).abs() < 1e-6);
        assert_eq!(&v.field[..2], &[0.75, 2.0]);
        assert_eq!(v.mask, [0., 0., 2., 2.]);
        put(&mut frame, 80 + 60, &[0.]);
        let t = DistanceTransform::read(&g, &cam, &draw, &frame).unwrap();
        let front = t.shade(pos, normal, [1.; 4], uv, mat_uv).unwrap();
        let edge = t.shade(pos, [1., 0., 0., 0.], [1.; 4], uv, mat_uv).unwrap();
        assert!((front.extra - v.extra).abs() < 1e-5);
        assert!((edge.extra - v.extra * 0.5).abs() < 1e-5);
        if let Some(path) = std::env::var_os("WINEGLASS_DIFFUSE_FIXTURE_LOG") {
            let log = std::fs::read_to_string(path).unwrap().replace("\r\n", "\n");
            let src = log
                .split_once("[wineglass:msl-rejected] id=3af6f85930c84755 ")
                .unwrap()
                .1
                .split_once('\n')
                .unwrap()
                .1
                .split_once("\n[wineglass:msl-end]")
                .unwrap()
                .0;
            assert_eq!(classify(src), Some(Stage::DistanceVertex));
        }
    }
    #[test]
    fn ordinary_distance_uses_vertex_clip_softness_and_discard() {
        let mut g = [0; 96];
        put(&mut g, 16, &[1.; 4]);
        put(&mut g, 48, &[1.; 4]);
        put(&mut g, 64, &[0.125, 1.]);
        put(&mut g, 80, &[-1., -1., 1., 1.]);
        let m = Material::read_distance(&g, &[0; 8], true).unwrap();
        let face = [1., 0., 0., 1.];
        let outline = [0., 0., 1., 1.];
        let field = [0., 0., 0.25, 0.75];
        let mask = [0., 0., 0.25, 1.];
        assert_eq!(
            m.shade_distance(
                false,
                [1.; 4],
                mask,
                2.,
                field,
                [0., 0., 0., 0.2],
                face,
                outline
            ),
            None
        );
        assert_eq!(
            m.shade_distance(
                false,
                [1.; 4],
                mask,
                2.,
                field,
                [0., 0., 0., 0.5],
                face,
                outline
            ),
            Some([0.4296875, 0., 0.1953125, 0.625])
        );
        assert_eq!(
            m.shade_distance(
                true,
                [1.; 4],
                mask,
                2.,
                field,
                [0., 0., 0., 0.5],
                face,
                outline
            ),
            Some([0.21484375, 0., 0.09765625, 0.3125])
        );
    }
    #[test]
    fn sdf_checked_fields_preserve_shader_clip_clamp_and_classify_failures_without_values() {
        let mut g = [0u8; 160];
        put(&mut g, 112, &[f32::NEG_INFINITY, -50., f32::INFINITY, 50.]);
        put(&mut g, 128, &[1., 1., 0., 0.]);
        put(&mut g, 144, &[1., 1., 0., 0.]);
        let mut d = [0u8; 64];
        put(&mut d, 0, &ID);
        let mut fr = [0u8; 336];
        put(&mut fr, 272, &ID);
        let vs = Transform::checked(&g, &d, &fr).unwrap();
        assert_eq!(vs.clip, [-2e10, -50., 2e10, 50.]);
        let vert = vs
            .shade(
                [0., 0., 0.5, 1.],
                [1.; 4],
                [0.2, 0.3, 0., 1.],
                [0.4, 0.6, 0., 0.],
            )
            .unwrap();
        assert!(vert.mask.iter().all(|x| x.is_finite()));
        put(&mut g, 116, &[f32::NAN]);
        let e = Transform::checked(&g, &d, &fr).err().unwrap();
        assert_eq!(
            (e.slot, e.byte, e.field, e.rule),
            (0, 116, "clip-rect", "non-finite")
        );
        put(&mut g, 116, &[0.]);
        put(&mut fr, 300, &[f32::NAN]);
        let e = Transform::checked(&g, &d, &fr).err().unwrap();
        assert_eq!((e.slot, e.byte, e.field), (3, 300, "view-projection"));

        let mut f = [0u8; 84];
        let camera = [0; 8];
        put(&mut f, 72, &[1024., 5., 0.]);
        assert!(Material::checked(&f, &camera, false).is_ok());
        for (at, value, field, rule) in [
            (72, 0., "texture-height", "not-positive"),
            (76, -1., "gradient-scale", "not-positive"),
            (80, -1., "sharpness", "not-above-minus-one"),
            (36, f32::NAN, "outline-uv-speed-x", "non-finite"),
        ] {
            let mut bad = f;
            put(&mut bad, at, &[value]);
            let e = Material::checked(&bad, &camera, false).err().unwrap();
            assert_eq!((e.slot, e.byte, e.field, e.rule), (0, at, field, rule));
        }
    }
    #[test]
    fn captured_ssd_vertex_and_material_layout() {
        let mut g = [0; 160];
        put(&mut g, 0, &[0.125]);
        put(&mut g, 80, &[0.25, 0.75, 1., 0.125, -0.25]);
        put(&mut g, 112, &[-1., -1., 1., 1.]);
        put(&mut g, 128, &[2., 3., 0.125, 0.25]);
        put(&mut g, 144, &[4., 5., 0.25, 0.125]);
        let mut d = [0; 64];
        put(&mut d, 0, &ID);
        let mut frame = [0; 336];
        put(&mut frame, 272, &ID);
        let t = Transform::read(&g, &d, &frame).unwrap();
        let v = t
            .shade(
                [0.25, 0.5, 0.5, 1.],
                [1.; 4],
                [0.2, 0.3, 0., -1.],
                [0.25, 0.5, 0., 0.],
            )
            .unwrap();
        assert_eq!(v.pos, [0.375, 0.25, 0.5, 1.]);
        assert_eq!(v.uv, [0.2, 0.3]);
        assert_eq!(v.uv2, [0.625, 1.75]);
        assert_eq!(v.mask, [0.75, 0.5, 1.25, 2.625]);
        assert_eq!(v.extra, 0.15625);
        assert!(Transform::read(&g[..159], &d, &frame).is_none());
        if let Some(path) = std::env::var_os("WINEGLASS_DIFFUSE_FIXTURE_LOG") {
            let log = std::fs::read_to_string(path).unwrap().replace("\r\n", "\n");
            let source = log
                .split_once("[wineglass:msl-rejected] id=7c70cd0153a6395f ")
                .unwrap()
                .1
                .split_once('\n')
                .unwrap()
                .1
                .split_once("\n[wineglass:msl-end]")
                .unwrap()
                .0;
            assert_eq!(classify(source), Some(Stage::SdfVertex));
        }
    }
    #[test]
    fn sdf_uses_actual_atlas_alpha_derivatives_outline_and_clip() {
        let mut g = [0; 124];
        put(&mut g, 16, &[1.; 4]);
        put(&mut g, 48, &[1.; 4]);
        put(&mut g, 64, &[0.125, 1.]);
        put(&mut g, 80, &[-1., -1., 1., 1.]);
        put(&mut g, 104, &[4., 1.5, 0.]);
        let m = Material::read(&g, &[0; 8], true).unwrap();
        // delta .25 => scale 2, width .25, sqrt(width)=.5
        let face = [1., 0., 0., 1.];
        let outline = [0., 0., 1., 1.];
        let mask = [0.; 4];
        let fill = m
            .shade(
                false,
                [1.; 4],
                mask,
                0.,
                0.25,
                [0., 0., 0., 1.],
                face,
                outline,
            )
            .unwrap();
        assert_eq!(fill, [1., 0., 0., 1.]);
        let edge = m
            .shade(
                false,
                [1.; 4],
                mask,
                0.,
                0.25,
                [0., 0., 0., 0.5],
                face,
                outline,
            )
            .unwrap();
        assert_eq!(edge, [0.4296875, 0., 0.1953125, 0.625]);
        let other = m
            .shade(
                false,
                [1.; 4],
                mask,
                0.,
                0.5,
                [0., 0., 0., 0.5],
                face,
                outline,
            )
            .unwrap();
        assert_ne!(other, edge);
        assert_eq!(
            m.shade(
                true,
                [1.; 4],
                [2., 0., 0., 0.],
                0.,
                0.25,
                [0., 0., 0., 1.],
                face,
                outline
            ),
            Some([0.; 4])
        );
        assert!(Material::read(&g[..123], &[0; 8], true).is_none());
    }
}
