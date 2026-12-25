//! Exact keyword-free mobile additive/alpha-blended and legacy additive
//! Metal particle stages. Blending itself is supplied by the actual PSO.
use super::{mesh, Stage};
use crate::metal::ui_shader::{half, signature, Vertex};
#[derive(Clone, Copy, Debug, PartialEq)]
pub(in crate::metal) enum Variant {
    Mobile,
    Legacy,
}
const MOBILE_V: (usize, u128) = (2351, 0xbc101d2dc511bbdeb2daa49489d555c3);
const MOBILE_F: (usize, u128) = (793, 0xad0eaa7f042b7c1153dbafe42bf274f0);
const LEGACY_V: (usize, u128) = (2297, 0x178c56f20279560bdd30e0a9dfd2e14e);
const LEGACY_F: (usize, u128) = (1171, 0x6d3cbe3414e25b76830389eb01666739);
fn stage(id: (usize, u128)) -> Option<Stage> {
    match id {
        MOBILE_V => Some(Stage::ParticleVertex(Variant::Mobile)),
        MOBILE_F => Some(Stage::ParticleFragment(Variant::Mobile)),
        LEGACY_V => Some(Stage::ParticleVertex(Variant::Legacy)),
        LEGACY_F => Some(Stage::ParticleFragment(Variant::Legacy)),
        _ => None,
    }
}
pub(super) fn classify(source: &str) -> Option<Stage> {
    stage(signature(source))
}
fn matrix(b: &[u8]) -> Option<[[f32; 4]; 4]> {
    Some([
        mesh::vector(b)?,
        mesh::vector(b.get(16..)?)?,
        mesh::vector(b.get(32..)?)?,
        mesh::vector(b.get(48..)?)?,
    ])
}
pub(super) struct Transform {
    variant: Variant,
    st: [f32; 4],
    object: [[f32; 4]; 4],
    vp: [[f32; 4]; 4],
}
impl Transform {
    pub(super) fn read(
        variant: Variant,
        global: &[u8],
        object: &[u8],
        camera: &[u8],
    ) -> Option<Self> {
        Some(Self {
            variant,
            st: mesh::vector(global)?,
            object: matrix(object)?,
            vp: matrix(camera)?,
        })
    }
    pub(super) fn shade(&self, p: [f32; 4], color: [f32; 4], uv: [f32; 4]) -> Vertex {
        let m = &self.object;
        let world: [f32; 4] = std::array::from_fn(|i| {
            m[2][i].mul_add(p[2], m[0][i].mul_add(p[0], p[1] * m[1][i])) + m[3][i]
        });
        let m = &self.vp;
        let pos = std::array::from_fn(|i| {
            m[3][i].mul_add(
                world[3],
                m[2][i].mul_add(world[2], m[0][i].mul_add(world[0], world[1] * m[1][i])),
            )
        });
        let color = color.map(|x| match self.variant {
            Variant::Mobile => half(x).clamp(0., 1.),
            Variant::Legacy => half(x),
        });
        Vertex {
            pos,
            color,
            uv: [
                uv[0].mul_add(self.st[0], self.st[2]),
                uv[1].mul_add(self.st[1], self.st[3]),
            ],
            mask: [0.; 4],
            uv2: [0.; 2],
            extra: 0.,
            aux: [0.; 6],
            field: [0.; 4],
        }
    }
}
pub(in crate::metal) fn shade(
    variant: Variant,
    color: [f32; 4],
    sample: [f32; 4],
    tint: [f32; 4],
) -> [f32; 4] {
    match variant {
        Variant::Mobile => crate::metal::sprite_shader::shade(color, sample),
        Variant::Legacy => std::array::from_fn(|i| {
            let c = half(color[i]);
            let o = half(((c + c) * tint[i]) * half(sample[i]));
            if i == 3 {
                o.clamp(0., 1.)
            } else {
                o
            }
        }),
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    fn bytes(x: &[f32]) -> Vec<u8> {
        x.iter().flat_map(|x| x.to_le_bytes()).collect()
    }
    #[test]
    fn exact_variants_do_not_alias_other_particles() {
        assert_eq!(
            stage(MOBILE_V),
            Some(Stage::ParticleVertex(Variant::Mobile))
        );
        assert_eq!(
            stage(MOBILE_F),
            Some(Stage::ParticleFragment(Variant::Mobile))
        );
        assert_eq!(
            stage(LEGACY_V),
            Some(Stage::ParticleVertex(Variant::Legacy))
        );
        assert_eq!(
            stage(LEGACY_F),
            Some(Stage::ParticleFragment(Variant::Legacy))
        );
        assert!(stage((MOBILE_V.0, MOBILE_V.1 ^ 1)).is_none());
        assert!(classify("vertex O xlatMtlMain(){return o;}").is_none());
    }
    #[test]
    fn projection_full_world_w_uv_st_and_vertex_color_are_variant_specific() {
        let st = bytes(&[2., 3., 0.25, -0.5]);
        let obj = bytes(&[
            1., 0., 0., 0., 0., 1., 0., 0., 0., 0., 1., 0.5, 2., 3., 4., 1.,
        ]);
        let vp = bytes(&[
            1., 0., 0., 0., 0., 1., 0., 0., 0., 0., 1., 0., 10., 0., 0., 1.,
        ]);
        let mut v = Transform::read(Variant::Mobile, &st, &obj, &vp).unwrap();
        let pos = [0.25, 0.5, 2., 99.];
        let clr = [-0.1, 0.3333, 2., 0.5];
        let uv = [0.25, 0.5, 0., 0.];
        let out = v.shade(pos, clr, uv);
        assert_eq!(out.pos, [22.25, 3.5, 6., 2.]);
        assert_eq!(out.uv, [0.75, 1.]);
        assert_eq!(out.color, [0., half(0.3333), 1., 0.5]);
        v.variant = Variant::Legacy;
        assert_eq!(v.shade(pos, clr, uv).color, clr.map(half));
        assert!(Transform::read(Variant::Mobile, &st[..15], &obj, &vp).is_none());
    }
    #[test]
    fn sampled_tint_is_real_and_alpha_clamp_only_legacy() {
        assert_eq!(
            shade(
                Variant::Mobile,
                [0.5, 0.25, 1., 1.],
                [0.2, 0.4, 0.8, 0.5],
                [0.; 4]
            ),
            [
                half(half(0.2) * 0.5),
                half(half(0.4) * 0.25),
                half(0.8),
                0.5
            ]
        );
        assert_eq!(
            shade(
                Variant::Legacy,
                [0.5, 0.25, 1., 1.],
                [0.5, 0.5, 0.5, 1.],
                [1., 2., 3., 2.]
            ),
            [0.5, 0.5, 3., 1.]
        );
    }
    #[test]
    fn captured_actual_vertices_if_fixture_supplied() {
        let Some(path) = std::env::var_os("WINEGLASS_DIFFUSE_FIXTURE_LOG") else {
            return;
        };
        let log = std::fs::read_to_string(path).unwrap().replace("\r\n", "\n");
        for (id, want) in [
            ("13679a3126ff9199", Stage::ParticleVertex(Variant::Mobile)),
            ("8d37e8d524cfc820", Stage::ParticleVertex(Variant::Legacy)),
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
}
