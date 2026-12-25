//! Exact, keyword-free Diffuse+Color Universal 2D stage pair verified against
//! the packaged Metal subprogram indices 33 and 35. This is not ForwardLit.
use super::{mesh, Stage};
use crate::metal::ui_shader::{half, signature, Vertex};

const VERTEX: (usize, u128) = (2582, 0x367e508d59c612ff53594a247a35303d);
const FRAGMENT: (usize, u128) = (1766, 0x082f718e31a8394c5c8b64c93921b6860);

fn stage(id: (usize, u128)) -> Option<Stage> {
    match id {
        VERTEX => Some(Stage::Diffuse2dVertex),
        FRAGMENT => Some(Stage::Diffuse2dFragment),
        _ => None,
    }
}

pub(super) fn classify(source: &str) -> Option<Stage> {
    stage(signature(source))
}

pub(super) struct Transform {
    vp: [[f32; 4]; 4],
    object: [[f32; 3]; 4],
}
impl Transform {
    pub(super) fn read(vp: &[u8], object: &[u8]) -> Option<Self> {
        let mut v = [[0.; 4]; 4];
        let mut m = [[0.; 3]; 4];
        for i in 0..4 {
            v[i] = mesh::vector(vp.get(16 * i..16 * i + 16)?)?;
            let col = object.get(16 * i..16 * i + 12)?;
            for j in 0..3 {
                m[i][j] = f32::from_le_bytes(col[4 * j..4 * j + 4].try_into().ok()?);
                if !m[i][j].is_finite() {
                    return None;
                }
            }
        }
        // Model column W is not consumed. Still require the complete matrix binding.
        if object.len() < 64 {
            return None;
        }
        Some(Self { vp: v, object: m })
    }
    pub(super) fn shade(&self, p: [f32; 4], uv: [f32; 4]) -> Vertex {
        let m = &self.object;
        let world: [f32; 3] = std::array::from_fn(|i| {
            m[2][i].mul_add(p[2], m[0][i].mul_add(p[0], p[1] * m[1][i])) + m[3][i]
        });
        let v = &self.vp;
        let pos = std::array::from_fn(|i| {
            v[2][i].mul_add(world[2], v[0][i].mul_add(world[0], world[1] * v[1][i])) + v[3][i]
        });
        // Only the first two lanes of the float4 interpolant are consumed.
        Vertex {
            pos,
            uv: [uv[0], uv[1]],
            color: [0.; 4],
            mask: [0.; 4],
            uv2: [0.; 2],
            extra: 0.,
            aux: [0.; 6],
            field: [0.; 4],
        }
    }
}

/// Actual sampled RGB is half precision; the material's float alpha weights
/// its tint against the sample without clamping. Output is half RGB, alpha 1.
pub(in crate::metal) fn shade(sample: [f32; 4], material: [f32; 4]) -> [f32; 4] {
    std::array::from_fn(|i| {
        if i == 3 {
            return 1.;
        }
        let src = half(sample[i]);
        half(material[3].mul_add(material[i] - src, src))
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    fn bytes(values: [f32; 16]) -> Vec<u8> {
        values.into_iter().flat_map(f32::to_le_bytes).collect()
    }
    #[test]
    fn exact_stage_match_does_not_accept_forward_or_arbitrary_graph() {
        assert_eq!(stage(VERTEX), Some(Stage::Diffuse2dVertex));
        assert_eq!(stage(FRAGMENT), Some(Stage::Diffuse2dFragment));
        assert!(stage((VERTEX.0, VERTEX.1 ^ 1)).is_none());
        assert!(classify("vertex O xlatMtlMain(){return o;}").is_none());
    }
    #[test]
    fn affine_projection_uses_world_xyz_only_and_passes_uv() {
        let v = bytes([
            2., 0., 0., 0., 0., 1., 0., 0., 0., 0., 0.5, 0., 10., 0., -1., 1.,
        ]);
        let m = bytes([
            1.,
            0.,
            0.,
            f32::NAN,
            0.,
            2.,
            0.,
            f32::NAN,
            0.,
            0.,
            4.,
            f32::NAN,
            3.,
            -2.,
            5.,
            f32::NAN,
        ]);
        let t = Transform::read(&v, &m).unwrap();
        let out = t.shade([2., 3., 1., 99.], [0.2, 0.8, 13., 14.]);
        assert_eq!(out.pos, [20., 4., 3.5, 1.]);
        assert_eq!(out.uv, [0.2, 0.8]);
        assert!(Transform::read(&v[..63], &m).is_none());
        assert!(Transform::read(&v, &m[..63]).is_none());
    }
    #[test]
    fn tint_weight_is_unclamped_and_half_rounds_sample_and_output() {
        assert_eq!(
            shade([0.25, 0.5, 0.75, 0.], [1., 0., 0.5, 2.]),
            [1.75, -0.5, 0.25, 1.]
        );
        assert_eq!(
            shade([0.3333, 0., 1., 0.], [0., 1., 1., 0.]),
            [0.33325195, 0., 1., 1.]
        );
    }
    #[test]
    fn locally_captured_vertex_matches_if_fixture_supplied() {
        let Some(path) = std::env::var_os("WINEGLASS_DIFFUSE_FIXTURE_LOG") else {
            return;
        };
        let log = std::fs::read_to_string(path).unwrap().replace("\r\n", "\n");
        let body = log
            .split_once("[wineglass:msl-rejected] id=3390d2fd0d0860ff ")
            .unwrap()
            .1;
        let src = body
            .split_once('\n')
            .unwrap()
            .1
            .split_once("\n[wineglass:msl-end]")
            .unwrap()
            .0;
        assert_eq!(classify(src), Some(Stage::Diffuse2dVertex));
    }
}
