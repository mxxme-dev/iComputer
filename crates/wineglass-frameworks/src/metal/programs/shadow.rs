//! Exact directional, keyword-free opaque ShadowCaster variants using the
//! real guest object and inverse matrices, directional light and shader bias.
//! No instancing, punctually computed direction, alpha clip, or LOD fade.
use super::{mesh, Stage};
use crate::metal::ui_shader::{signature, Vertex};
#[derive(Clone, Copy, Debug, PartialEq)]
pub(in crate::metal) enum Layout {
    Graph,
    GraphInstanced(Option<bool>),
    Urp,
    Legacy,
}
const GRAPH: (usize, u128) = (3828, 0x634fe50a61ac48594880fde0e35236c8);
const URP: (usize, u128) = (3750, 0xe6a2d6c79524aa01e17c380ed4e3701c);
const FRAG: (usize, u128) = (438, 0x3fda8048189b1a602792e3c691e56100);
fn stage(id: (usize, u128)) -> Option<Stage> {
    match id {
        (3850, 0x213535c4424086f2a25f692cf06774dd) => {
            Some(Stage::ShadowVertex(Layout::GraphInstanced(None)))
        }
        (4499, 0x9e8fbf3f961fc3b77d8e103c6ff957c0) => Some(Stage::ShadowVertex(Layout::Legacy)),
        (440, 0x2611b1f3f3e5b4360c0a8f1936be7df4) => Some(Stage::ShadowLegacyFragment),
        GRAPH => Some(Stage::ShadowVertex(Layout::Graph)),
        URP => Some(Stage::ShadowVertex(Layout::Urp)),
        FRAG => Some(Stage::ShadowFragment),
        _ => None,
    }
}
pub(super) fn classify(source: &str) -> Option<Stage> {
    stage(signature(source))
}
fn xyz(b: &[u8], start: usize) -> Option<[f32; 3]> {
    let v = b.get(start..start + 12)?;
    let v = std::array::from_fn(|i| f32::from_le_bytes(v[4 * i..4 * i + 4].try_into().unwrap()));
    v.iter().all(|n| n.is_finite()).then_some(v)
}
fn dot(a: [f32; 3], b: [f32; 3]) -> f32 {
    a.into_iter().zip(b).map(|(x, y)| x * y).sum()
}
pub(super) struct Transform {
    vp: [[f32; 4]; 4],
    object: [[f32; 3]; 4],
    inv: [[f32; 3]; 3],
    bias: [f32; 3],
    light: [f32; 3],
}
/// The guest adds its signed Unity base to the API instance ID after
/// specialization optionally removes the Metal base instance.
pub(super) fn instance_offset(
    info: &[u8],
    api_base: u64,
    local: u64,
    has_base: bool,
) -> Option<u64> {
    let unity_base = i32::from_le_bytes(info.get(..4)?.try_into().ok()?) as i64;
    let actual = api_base.checked_add(local)?;
    if actual > u32::MAX as u64 {
        return None;
    }
    let id = if has_base { local } else { actual };
    let index = (id as i64).checked_add(unity_base)?;
    // The source shifts the signed index left 3 before selecting a 128-byte matrix record.
    if !(0..=i32::MAX as i64 / 8).contains(&index) {
        return None;
    }
    (index as u64).checked_mul(128)
}
impl Transform {
    pub(super) fn read(glob: &[u8], draw: &[u8]) -> Option<Self> {
        let v = |p| mesh::vector(glob.get(p..p + 16)?);
        Some(Self {
            vp: [v(0)?, v(16)?, v(32)?, v(48)?],
            object: [
                xyz(draw, 0)?,
                xyz(draw, 16)?,
                xyz(draw, 32)?,
                xyz(draw, 48)?,
            ],
            inv: [xyz(draw, 64)?, xyz(draw, 80)?, xyz(draw, 96)?],
            bias: xyz(glob, 64)?,
            light: xyz(glob, 80)?,
        })
    }
    pub(super) fn shade(&self, position: [f32; 4], normal: [f32; 4]) -> Option<Vertex> {
        let [x, y, z, _] = position;
        let m = &self.object;
        let mut world: [f32; 3] =
            std::array::from_fn(|i| m[2][i].mul_add(z, m[0][i].mul_add(x, y * m[1][i])) + m[3][i]);
        for i in 0..3 {
            world[i] = self.light[i].mul_add(self.bias[0], world[i]);
        }
        let raw = [normal[0], normal[1], normal[2]];
        let raw = self.inv.map(|m| dot(raw, m));
        let n = raw.map(|v| v * dot(raw, raw).max(f32::MIN_POSITIVE).sqrt().recip());
        let grazing = (1. - dot(self.light, n).clamp(0., 1.)) * self.bias[1];
        for i in 0..3 {
            world[i] = n[i].mul_add(grazing, world[i]);
        }
        let p = &self.vp;
        let mut pos: [f32; 4] = std::array::from_fn(|i| {
            p[2][i].mul_add(world[2], p[0][i].mul_add(world[0], world[1] * p[1][i])) + p[3][i]
        });
        // Both actual vertices use rint (ties-even) of _ShadowBias.z to
        // select the reversed-Z near-plane clamp. Keep the final FMA.
        let clamp: f32 = if self.bias[2].round_ties_even() == 1. {
            1.
        } else {
            0.
        };
        pos[2] = clamp.mul_add(pos[3].min(pos[2]) - pos[2], pos[2]);
        if !pos.iter().chain(n.iter()).all(|n| n.is_finite()) {
            return None;
        }
        // Graph writes an unused normal varying; neither constant fragment
        // reads it. This pair's only raster-relevant output is position.
        Some(Vertex {
            pos,
            color: [0.; 4],
            uv: [0.; 2],
            mask: [0.; 4],
            uv2: [0.; 2],
            extra: 0.,
            aux: [0.; 6],
            field: [0.; 4],
        })
    }
}
pub(super) struct LegacyTransform {
    light: [f32; 4],
    bias: [f32; 3],
    object: [[f32; 4]; 4],
    inv: [[f32; 3]; 3],
    vp: [[f32; 4]; 4],
}
impl LegacyTransform {
    pub(super) fn read(light: &[u8], shadows: &[u8], draw: &[u8], frame: &[u8]) -> Option<Self> {
        let mat = |b: &[u8], start: usize| -> Option<[[f32; 4]; 4]> {
            Some([
                mesh::vector(b.get(start..)?)?,
                mesh::vector(b.get(start + 16..)?)?,
                mesh::vector(b.get(start + 32..)?)?,
                mesh::vector(b.get(start + 48..)?)?,
            ])
        };
        Some(Self {
            light: mesh::vector(light)?,
            bias: xyz(shadows, 80)?,
            object: mat(draw, 0)?,
            inv: [xyz(draw, 64)?, xyz(draw, 80)?, xyz(draw, 96)?],
            vp: mat(frame, 272)?,
        })
    }
    pub(super) fn shade(&self, p: [f32; 4], normal: [f32; 4]) -> Option<Vertex> {
        let m = &self.object;
        let world: [f32; 4] = std::array::from_fn(|i| {
            m[3][i].mul_add(
                p[3],
                m[2][i].mul_add(p[2], m[0][i].mul_add(p[0], p[1] * m[1][i])),
            )
        });
        let mut adjusted = [world[0], world[1], world[2]];
        if self.bias[2] != 0. {
            let n = self.inv.map(|m| dot([normal[0], normal[1], normal[2]], m));
            let len = dot(n, n).sqrt();
            if len == 0. || !len.is_finite() {
                return None;
            }
            let n = n.map(|x| x / len);
            let l: [f32; 3] =
                std::array::from_fn(|i| (-world[i]).mul_add(self.light[3], self.light[i]));
            let len = dot(l, l).sqrt();
            if len == 0. || !len.is_finite() {
                return None;
            }
            let l = l.map(|x| x / len);
            let nd = dot(n, l);
            let amount = (-nd).mul_add(nd, 1.).sqrt() * self.bias[2];
            adjusted = std::array::from_fn(|i| (-n[i]).mul_add(amount, world[i]));
        }
        let m = &self.vp;
        let mut pos: [f32; 4] = std::array::from_fn(|i| {
            m[3][i].mul_add(
                world[3],
                m[2][i].mul_add(
                    adjusted[2],
                    m[0][i].mul_add(adjusted[0], adjusted[1] * m[1][i]),
                ),
            )
        });
        if pos[3] == 0. {
            return None;
        }
        let z = pos[2] + (self.bias[0] / pos[3]).clamp(-1., 0.);
        pos[2] = self.bias[1].mul_add(pos[3].min(z) - z, z);
        if !pos.iter().all(|v| v.is_finite()) {
            return None;
        }
        Some(Vertex {
            pos,
            color: [0.; 4],
            uv: [0.; 2],
            mask: [0.; 4],
            uv2: [0.; 2],
            extra: 0.,
            aux: [0.; 6],
            field: [0.; 4],
        })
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
    fn exact_directional_pair_only_and_remap_fragment() {
        assert_eq!(stage(GRAPH), Some(Stage::ShadowVertex(Layout::Graph)));
        assert_eq!(stage(URP), Some(Stage::ShadowVertex(Layout::Urp)));
        assert_eq!(stage(FRAG), Some(Stage::ShadowFragment));
        assert!(stage((URP.0, URP.1 ^ 1)).is_none());
        assert!(classify("fragment half4 xlatMtlMain(){return half4(0);}").is_none());
    }
    #[test]
    fn legacy_live_pair_full_world_w_positional_bias_and_near_clamp() {
        let mut l = [0; 16];
        put(&mut l, 0, &[0., 0., 1., 0.]);
        let mut b = [0; 92];
        put(&mut b, 80, &[-0.125, 1., 0.25]);
        let mut d = [0; 108];
        put(&mut d, 0, &ID);
        put(&mut d, 64, &[1., 0., 0., 0., 0., 1., 0., 0., 0., 0., 1.]);
        let mut frame = [0; 336];
        put(&mut frame, 272, &ID);
        let t = LegacyTransform::read(&l, &b, &d, &frame).unwrap();
        let v = t.shade([0.25, 0.5, 0.75, 2.], [0., 1., 0., 0.]).unwrap();
        assert_eq!(v.pos, [0.25, 0.25, 0.6875, 2.]);
        put(&mut l, 0, &[0.25, 1.5, 0.75, 1.]);
        let t = LegacyTransform::read(&l, &b, &d, &frame).unwrap();
        assert_eq!(
            t.shade([0.25, 0.5, 0.75, 2.], [0., 1., 0., 0.])
                .unwrap()
                .pos,
            [0.25, 0.5, 0.6875, 2.]
        );
        put(&mut b, 88, &[0.]);
        let t = LegacyTransform::read(&l, &b, &d, &frame).unwrap();
        assert_eq!(
            t.shade([0., 0., 2.25, 2.], [0.; 4]).unwrap().pos,
            [0., 0., 2., 2.]
        );
        if let Some(path) = std::env::var_os("WINEGLASS_INSTANCE_FIXTURE_LOG") {
            let log = std::fs::read_to_string(path).unwrap().replace("\r\n", "\n");
            for (id, stage) in [
                ("a84347c2382b09f0", Stage::ShadowVertex(Layout::Legacy)),
                ("48a766aeb97449c0", Stage::ShadowLegacyFragment),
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
                assert_eq!(super::super::compile(src).unwrap().1, stage);
            }
        }
    }
    #[test]
    fn actual_instance_selection_and_captured_shader() {
        let mut info = [0u8; 8];
        info[..4].copy_from_slice(&2i32.to_le_bytes());
        assert_eq!(instance_offset(&info, 3, 1, true), Some(3 * 128));
        assert_eq!(instance_offset(&info, 3, 1, false), Some(6 * 128));
        info[..4].copy_from_slice(&(-2i32).to_le_bytes());
        assert!(instance_offset(&info, 0, 1, true).is_none());
        assert_eq!(instance_offset(&info, 2, 1, false), Some(128));
        assert!(instance_offset(&info, u32::MAX as u64, 1, false).is_none());
        if let Some(path) = std::env::var_os("WINEGLASS_INSTANCE_FIXTURE_LOG") {
            let log = std::fs::read_to_string(path).unwrap().replace("\r\n", "\n");
            let src = log
                .split_once("[wineglass:msl-rejected] id=fa5909c18cd60188 ")
                .unwrap()
                .1
                .split_once('\n')
                .unwrap()
                .1
                .split_once("\n[wineglass:msl-end]")
                .unwrap()
                .0;
            assert_eq!(
                classify(src),
                Some(Stage::ShadowVertex(Layout::GraphInstanced(None)))
            );
        }
    }
    #[test]
    fn guest_direction_normal_bias_and_reversed_depth_clamp() {
        let mut g = [0; 92];
        put(&mut g, 0, &ID);
        put(&mut g, 64, &[0.125, 0.25, 1.]);
        put(&mut g, 80, &[0., 0., 1.]);
        let mut d = [0; 108];
        put(&mut d, 0, &ID);
        put(&mut d, 64, &[1., 0., 0., 0., 0., 2., 0., 0., 0., 0., 1.]);
        put(&mut d, 48, &[0.125, 0., 0., 99.]);
        let t = Transform::read(&g, &d).unwrap();
        let v = t
            .shade([0.125, 0.25, 1.25, 99.], [0., 1., 0., 99.])
            .unwrap();
        assert_eq!(v.pos, [0.25, 0.5, 1., 1.]);
        // rint(0.5)==0, so no reversed-depth clamping. The depth
        // remains outside clip and is rejected by the normal raster.
        put(&mut g, 72, &[0.5]);
        let t = Transform::read(&g, &d).unwrap();
        let v = t
            .shade([0.125, 0.25, 1.25, 99.], [0., 1., 0., 99.])
            .unwrap();
        assert_eq!(v.pos, [0.25, 0.5, 1.375, 1.]);
        let v = t.shade([0., 0., 0.25, 1.], [0., 0., 1., 0.]).unwrap();
        assert_eq!(v.pos, [0.125, 0., 0.375, 1.]);
        assert!(Transform::read(&g[..91], &d).is_none());
        assert!(Transform::read(&g, &d[..107]).is_none());
    }
    #[test]
    fn captured_actual_shadow_signatures_if_fixture_supplied() {
        let Some(path) = std::env::var_os("WINEGLASS_SHADOW_FIXTURE_LOG") else {
            return;
        };
        let log = std::fs::read_to_string(path).unwrap().replace("\r\n", "\n");
        for (id, want) in [
            ("ab7d193185a6ac9c", Stage::ShadowVertex(Layout::Graph)),
            ("314cbed1e2bd942b", Stage::ShadowVertex(Layout::Urp)),
            ("0482653a3bcbb17e", Stage::ShadowFragment),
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
