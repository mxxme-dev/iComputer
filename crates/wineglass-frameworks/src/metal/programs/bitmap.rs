//! Verified keyword-free and UI-clip TextMeshPro bitmap variants. Two actual
//! independent texture/sampler resources are mandatory; the glyph atlas is
//! not replaced with the face texture nor a synthetic glyph.
use super::{mesh, Stage};
use crate::metal::ui_shader::{half, signature, Vertex};
#[derive(Clone, Copy, Debug, PartialEq)]
pub(in crate::metal) enum Variant {
    Regular,
    Custom,
}
const REGULAR_V: (usize, u128) = (4413, 0x092782a5c963fac40e41a940734d8089);
const REGULAR_F: (usize, u128) = (1176, 0xc66317c6f11f0d987664adee65e532f9);
const REGULAR_CLIP: (usize, u128) = (1716, 0x817bc02fbd5caafec67ef1657f53c077);
const CUSTOM_V: (usize, u128) = (4361, 0x3c14a40248c4d22b32a64585f17dbdb2);
const CUSTOM_F: (usize, u128) = (1689, 0xdf71ab5c2ff137942fc275dcde6d2061);
const CUSTOM_CLIP: (usize, u128) = (2145, 0xd4144b38731d4acfb655c22b7e52d6aa);
fn stage(id: (usize, u128)) -> Option<Stage> {
    match id {
        REGULAR_V => Some(Stage::BitmapVertex(Variant::Regular)),
        REGULAR_F => Some(Stage::BitmapFragment(Variant::Regular, false)),
        REGULAR_CLIP => Some(Stage::BitmapFragment(Variant::Regular, true)),
        CUSTOM_V => Some(Stage::BitmapVertex(Variant::Custom)),
        CUSTOM_F => Some(Stage::BitmapFragment(Variant::Custom, false)),
        CUSTOM_CLIP => Some(Stage::BitmapFragment(Variant::Custom, true)),
        _ => None,
    }
}
pub(super) fn classify(source: &str) -> Option<Stage> {
    stage(signature(source))
}
fn f32_at(b: &[u8], start: usize) -> Option<f32> {
    let x = f32::from_le_bytes(b.get(start..start + 4)?.try_into().ok()?);
    x.is_finite().then_some(x)
}
fn vec2(b: &[u8], start: usize) -> Option<[f32; 2]> {
    Some([f32_at(b, start)?, f32_at(b, start + 4)?])
}
fn vec4(b: &[u8], start: usize) -> Option<[f32; 4]> {
    mesh::vector(b.get(start..start + 16)?)
}
fn matrix(b: &[u8], start: usize) -> Option<[[f32; 4]; 4]> {
    Some([
        vec4(b, start)?,
        vec4(b, start + 16)?,
        vec4(b, start + 32)?,
        vec4(b, start + 48)?,
    ])
}
pub(super) struct Transform {
    variant: Variant,
    st: [f32; 4],
    face: [f32; 4],
    offset: [f32; 2],
    clip: [f32; 4],
    soft: [f32; 2],
    screen: [f32; 2],
    project: [f32; 2],
    object: [[f32; 4]; 4],
    vp: [[f32; 4]; 4],
}
impl Transform {
    pub(super) fn read(
        variant: Variant,
        global: &[u8],
        camera: &[u8],
        object: &[u8],
        frame: &[u8],
    ) -> Option<Self> {
        let (base, face) = if variant == Variant::Regular {
            (16, vec4(global, 16)?)
        } else {
            (0, [1.; 4])
        };
        let screen = vec2(camera, 96)?;
        if screen.iter().any(|&v| v <= 0.) {
            return None;
        }
        let project = [f32_at(frame, 80)?, f32_at(frame, 100)?];
        if project
            .iter()
            .zip(screen)
            .any(|(&p, s)| p * s == 0. || !(p * s).is_finite())
        {
            return None;
        }
        let a = vec2(global, 48 + base)?;
        let b = vec2(global, 56 + base)?;
        Some(Self {
            variant,
            st: vec4(global, 0)?,
            face,
            offset: vec2(global, 16 + base)?,
            clip: vec4(global, 32 + base)?.map(|x| x.clamp(-2.0e10, 2.0e10)),
            soft: std::array::from_fn(|i| a[i].max(b[i])),
            screen,
            project,
            object: matrix(object, 0)?,
            vp: matrix(frame, 272)?,
        })
    }
    pub(super) fn shade(
        &self,
        p: [f32; 4],
        color: [f32; 4],
        uv: [f32; 4],
        uv2: [f32; 4],
    ) -> Option<Vertex> {
        let adjusted: [f32; 2] =
            std::array::from_fn(|i| (p[3] * 0.5) / self.screen[i] + (p[i] + self.offset[i]));
        let m = &self.object;
        let world: [f32; 4] = std::array::from_fn(|i| {
            m[2][i].mul_add(p[2], m[0][i].mul_add(adjusted[0], adjusted[1] * m[1][i])) + m[3][i]
        });
        let m = &self.vp;
        let mut pos: [f32; 4] = std::array::from_fn(|i| {
            m[3][i].mul_add(
                world[3],
                m[2][i].mul_add(world[2], m[0][i].mul_add(world[0], world[1] * m[1][i])),
            )
        });
        if pos[3] == 0. || !pos.iter().all(|v| v.is_finite()) {
            return None;
        }
        for i in 0..2 {
            let screen = self.screen[i] * 0.5;
            pos[i] = pos[3] * (((pos[i] / pos[3]) * screen).round_ties_even() / screen);
        }
        let mask = [
            adjusted[0].mul_add(2., -self.clip[0]) - self.clip[2],
            adjusted[1].mul_add(2., -self.clip[1]) - self.clip[3],
            0.25 / self.soft[0].mul_add(0.25, pos[3] / (self.screen[0] * self.project[0]).abs()),
            0.25 / self.soft[1].mul_add(0.25, pos[3] / (self.screen[1] * self.project[1]).abs()),
        ];
        if !pos.iter().chain(mask.iter()).all(|v| v.is_finite()) {
            return None;
        }
        let color = std::array::from_fn(|i| {
            if self.variant == Variant::Regular {
                half(half(color[i]) * half(self.face[i]))
            } else {
                half(color[i])
            }
        });
        Some(Vertex {
            pos,
            color,
            uv: [uv[0], uv[1]],
            uv2: [
                uv2[0].mul_add(self.st[0], self.st[2]),
                uv2[1].mul_add(self.st[1], self.st[3]),
            ],
            mask,
            extra: 0.,
            aux: [0.; 6],
            field: [0.; 4],
        })
    }
}
pub(in crate::metal) fn shade(
    variant: Variant,
    clip: bool,
    color: [f32; 4],
    mask: [f32; 4],
    main: [f32; 4],
    face: [f32; 4],
    uniforms: &crate::metal::ui_shader::FragUniforms,
) -> [f32; 4] {
    let c = color.map(half);
    let a = main.map(half);
    let b = face.map(half);
    let coverage = if clip {
        let q: [f32; 2] = std::array::from_fn(|i| {
            ((uniforms.clip[i + 2] - uniforms.clip[i] - mask[i].abs()) * mask[i + 2]).clamp(0., 1.)
        });
        half(q[0] * q[1])
    } else {
        1.
    };
    match variant {
        Variant::Regular => std::array::from_fn(|i| {
            if i == 3 {
                half(half(a[3] * c[3]) * coverage)
            } else {
                half((b[i] * c[i]) * coverage)
            }
        }),
        Variant::Custom => std::array::from_fn(|i| {
            let p = a[i] * b[i];
            if i == 3 {
                return half(p * coverage);
            }
            let inv = half((-a[i]).mul_add(b[i], 1.));
            let x = half(half(p * uniforms.add[i]) * c[i]);
            let q = half(inv.mul_add(half(uniforms.outline[i]), -x));
            let out = half(inv.mul_add(q, x));
            half(out * coverage)
        }),
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    fn put(dst: &mut [u8], start: usize, v: &[f32]) {
        for (i, x) in v.iter().enumerate() {
            dst[start + 4 * i..start + 4 * i + 4].copy_from_slice(&x.to_le_bytes());
        }
    }
    const ID: [f32; 16] = [
        1., 0., 0., 0., 0., 1., 0., 0., 0., 0., 1., 0., 0., 0., 0., 1.,
    ];
    #[test]
    fn exact_bitmap_pairs_and_capture_signatures() {
        assert_eq!(
            stage(REGULAR_V),
            Some(Stage::BitmapVertex(Variant::Regular))
        );
        assert_eq!(
            stage(REGULAR_CLIP),
            Some(Stage::BitmapFragment(Variant::Regular, true))
        );
        assert_eq!(stage(CUSTOM_V), Some(Stage::BitmapVertex(Variant::Custom)));
        assert_eq!(
            stage(CUSTOM_F),
            Some(Stage::BitmapFragment(Variant::Custom, false))
        );
        assert!(stage((REGULAR_F.0, REGULAR_F.1 ^ 1)).is_none());
        let Some(path) = std::env::var_os("WINEGLASS_DIFFUSE_FIXTURE_LOG") else {
            return;
        };
        let log = std::fs::read_to_string(path).unwrap().replace("\r\n", "\n");
        for (id, want) in [
            ("8616a9a8ea1fe1ca", Stage::BitmapVertex(Variant::Regular)),
            ("9f78334bbad583a3", Stage::BitmapVertex(Variant::Custom)),
        ] {
            let marker = format!("[wineglass:msl-rejected] id={id} ");
            let body = log.split_once(&marker).unwrap().1;
            let source = body
                .split_once('\n')
                .unwrap()
                .1
                .split_once("\n[wineglass:msl-end]")
                .unwrap()
                .0;
            assert_eq!(classify(source), Some(want));
        }
    }
    #[test]
    fn pixel_snap_uses_position_w_and_both_uvs_and_clip_softness() {
        let mut g = [0; 80];
        put(&mut g, 0, &[2., 3., 0.25, -0.5]);
        put(&mut g, 16, &[0.5, 1., 1., 0.5]);
        put(&mut g, 32, &[0.125, -0.125]);
        put(&mut g, 48, &[-1., -1., 1., 1.]);
        put(&mut g, 64, &[0.5, 0.]);
        put(&mut g, 72, &[0., 0.5]);
        let mut cam = [0; 104];
        put(&mut cam, 96, &[8., 8.]);
        let mut d = [0; 64];
        put(&mut d, 0, &ID);
        let mut f = [0; 336];
        put(&mut f, 80, &[1.]);
        put(&mut f, 100, &[1.]);
        put(&mut f, 272, &ID);
        let t = Transform::read(Variant::Regular, &g, &cam, &d, &f).unwrap();
        let v = t
            .shade(
                [0.125, 0.125, 0.5, 1.],
                [1.; 4],
                [0.2, 0.3, 1., 1.],
                [0.25, 0.5, 0., 0.],
            )
            .unwrap();
        // p.w=1 contributes half pixel, adjusted x=.3125 and y=.0625.
        assert_eq!(v.pos, [0.25, 0., 0.5, 1.]);
        assert_eq!(v.mask, [0.625, 0.125, 1., 1.]);
        assert_eq!(v.color, [0.5, 1., 1., 0.5]);
        assert_eq!(v.uv, [0.2, 0.3]);
        assert_eq!(v.uv2, [0.75, 1.]);
        assert!(Transform::read(Variant::Regular, &g[..79], &cam, &d, &f).is_none());
    }
    #[test]
    fn real_two_sample_regular_and_custom_coverage() {
        let u = crate::metal::ui_shader::FragUniforms {
            add: [0.5; 4],
            outline: [1., 0., 0.5, 0.],
            clip: [-1., -1., 1., 1.],
            lighting: None,
            sdf: None,
        };
        let main = [0.25, 0.5, 1., 0.5];
        let face = [1., 0.5, 0.25, 0.5];
        let color = [0.5, 0.75, 1., 0.5];
        let mask = [1., 1., 0.5, 1.];
        assert_eq!(
            shade(Variant::Regular, false, color, mask, main, face, &u),
            [0.5, 0.375, 0.25, 0.25]
        );
        assert_eq!(
            shade(Variant::Regular, true, color, mask, main, face, &u),
            [0.25, 0.1875, 0.125, 0.125]
        );
        assert_eq!(
            shade(Variant::Custom, false, color, mask, main, face, &u),
            [0.578125, 0.0234375, 0.3125, 0.25]
        );
        assert_eq!(
            shade(Variant::Custom, true, color, mask, main, face, &u),
            [0.2890625, 0.01171875, 0.15625, 0.125]
        );
    }
}
