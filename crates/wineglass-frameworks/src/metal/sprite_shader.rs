//! Pure evaluators for the observed unskinned splash sprite Metal stages.
//! No default bindings, texture substitutes, or skinned fallbacks. The caller
//! supplies the true texture sample (including sampler state + mip bias),
//! stage-in attributes, correct render-target remap, rasterization and blend.
use super::ui_shader::{half, signature, Vertex};

const VERTEX: (usize, u128) = (3024, 0x0aca6a26ee003839c6334fbe14615834);
const FRAGMENT: (usize, u128) = (1005, 0x67c667b33a31a5365f454b737ec7db4f);

fn stage(id: (usize, u128)) -> Option<bool> {
    match id {
        VERTEX => Some(true),
        FRAGMENT => Some(false),
        _ => None,
    }
}

/// SHA-checked offline against the packaged Metal stages. Match the complete
/// normalized source, not a few attribute names common to unrelated shaders.
pub(super) fn classify(source: &str) -> Option<bool> {
    stage(signature(source))
}

fn f32_at(bytes: &[u8], o: usize) -> Option<f32> {
    let v = f32::from_le_bytes(bytes.get(o..o + 4)?.try_into().ok()?);
    v.is_finite().then_some(v)
}
fn vec4(bytes: &[u8], o: usize) -> Option<[f32; 4]> {
    Some([
        f32_at(bytes, o)?,
        f32_at(bytes, o + 4)?,
        f32_at(bytes, o + 8)?,
        f32_at(bytes, o + 12)?,
    ])
}
fn columns(bytes: &[u8]) -> Option<[[f32; 4]; 4]> {
    Some([
        vec4(bytes, 0)?,
        vec4(bytes, 16)?,
        vec4(bytes, 32)?,
        vec4(bytes, 48)?,
    ])
}

#[derive(Clone, Copy, Debug)]
pub(super) struct SpriteUniforms {
    vp: [[f32; 4]; 4],
    model: [[f32; 4]; 4],
    flip: [f32; 2],
    tint: [f32; 4],
    material: [f32; 4],
}
impl SpriteUniforms {
    /// Vertex buffers 0/1/2, in guest little-endian Metal layout.
    pub(super) fn read(glob: &[u8], draw: &[u8], mat: &[u8]) -> Option<Self> {
        // Declared UnityPerDraw layout: SpriteColor is float4 #45, SpriteProps
        // float4 #46. Only SpriteProps.xy is consumed; never guess missing data.
        if draw.len() < 752 {
            return None;
        }
        Some(Self {
            vp: columns(glob)?,
            model: columns(draw)?,
            flip: [f32_at(draw, 736)?, f32_at(draw, 740)?],
            tint: vec4(draw, 720)?,
            material: vec4(mat, 0)?,
        })
    }

    /// The shader uses float3 position, float2 UV and float4 RGBA. The extra
    /// position lane supplied by descriptor expansion is deliberately ignored.
    pub(super) fn shade(&self, pos: [f32; 4], color: [f32; 4], uv: [f32; 2]) -> Vertex {
        let x = pos[0] * self.flip[0];
        let y = pos[1] * self.flip[1];
        let z = pos[2];
        let m = &self.model;
        let world: [f32; 4] =
            std::array::from_fn(|i| m[2][i].mul_add(z, m[0][i].mul_add(x, y * m[1][i])) + m[3][i]);
        let p = &self.vp;
        let clip = std::array::from_fn(|i| {
            p[3][i].mul_add(
                world[3],
                p[2][i].mul_add(world[2], p[0][i].mul_add(world[0], world[1] * p[1][i])),
            )
        });
        let color = std::array::from_fn(|i| {
            half(half(half(color[i]) * half(self.material[i])) * self.tint[i])
        });
        Vertex {
            pos: clip,
            color,
            uv,
            mask: [0.; 4],
            uv2: [0.; 2],
            extra: 0.,
            aux: [0.; 6],
            field: [0.; 4],
        }
    }
}

/// Fragment buffer 0 is a float2, but only its first component biases implicit LOD.
pub(super) fn bias(values: &[u8]) -> Option<f32> {
    if values.len() < 8 {
        return None;
    }
    f32_at(values, 0)
}

/// Called *after* normal perspective-correct interpolation and actual sampling.
/// Metal's half4 varying/sample and half4 output round independently; no clamp.
pub(super) fn shade(color: [f32; 4], sample: [f32; 4]) -> [f32; 4] {
    std::array::from_fn(|i| half(half(color[i]) * half(sample[i])))
}

#[cfg(test)]
mod tests {
    use super::*;
    fn put(dst: &mut [u8], o: usize, v: &[f32]) {
        for (i, x) in v.iter().enumerate() {
            dst[o + 4 * i..o + 4 * i + 4].copy_from_slice(&x.to_le_bytes());
        }
    }
    fn fixture() -> ([u8; 64], [u8; 752], [u8; 16]) {
        let mut v = [0; 64];
        let mut d = [0; 752];
        let mut m = [0; 16];
        put(
            &mut v,
            0,
            &[
                1., 0., 0., 0., 0., 1., 0., 0., 0., 0., 0.5, 0., 10., 0., -1., 1.,
            ],
        );
        put(
            &mut d,
            0,
            &[
                2., 0., 0.5, 0., 0., 3., 0., 0., 0., 0., 4., 0.5, 1., -2., 5., 1.,
            ],
        );
        put(&mut d, 720, &[4., 0.5, 3., 1.]);
        put(&mut d, 736, &[-1., 0.5, f32::NAN, f32::NAN]);
        put(&mut m, 0, &[0.25, 2., 0.5, 2.]);
        (v, d, m)
    }
    #[test]
    fn exact_family_only_excludes_skinned_vertex_and_unrelated_fragment() {
        assert_eq!(stage(VERTEX), Some(true));
        assert_eq!(stage(FRAGMENT), Some(false));
        // Skinned sibling in the same shader object has a different ABI.
        assert_eq!(stage((9959, 0x20279e4e501c611227fbf4b88d344ff0)), None);
        assert!(classify("fragment half4 sprite(texture2d<half> _MainTex);").is_none());
    }
    #[test]
    fn affine_flip_and_homogeneous_vp_use_distinct_matrices_and_full_world_w() {
        let (v, d, m) = fixture();
        let u = SpriteUniforms::read(&v, &d, &m).unwrap();
        let r = u.shade([2., 4., 2., 99.], [1., 0.5, 2., -0.5], [0.2, 0.8]);
        assert_eq!(r.pos, [17., 4., 4., 2.]);
        assert_eq!(r.uv, [0.2, 0.8]);
        assert_eq!(r.color, [1., 0.5, 3., -1.]);
        assert_eq!(r.mask, [0.; 4]);
    }
    #[test]
    fn tint_and_sample_follow_the_real_half_conversions() {
        let (v, mut d, mut m) = fixture();
        put(&mut d, 720, &[0.12345; 4]);
        put(&mut m, 0, &[0.3333; 4]);
        let r = SpriteUniforms::read(&v, &d, &m)
            .unwrap()
            .shade([0.; 4], [0.3333; 4], [0.; 2]);
        assert_eq!(r.color, [0.013_710_022; 4]);
        assert_eq!(
            shade([0.12345, 1.0, 2.0, -0.5], [0.9989, 0.25, 3., 0.5]),
            [0.123_352_05, 0.25, 6., -0.25]
        );
    }
    #[test]
    fn reads_bound_uniforms_and_preserves_signed_mip_bias() {
        let (v, mut d, m) = fixture();
        assert!(SpriteUniforms::read(&v[..63], &d, &m).is_none());
        assert!(SpriteUniforms::read(&v, &d[..751], &m).is_none());
        assert!(SpriteUniforms::read(&v, &d, &m[..15]).is_none());
        put(&mut d, 740, &[f32::NAN]);
        assert!(SpriteUniforms::read(&v, &d, &m).is_none());
        let mut b = [0; 8];
        put(&mut b, 0, &[-1.25, f32::NAN]);
        assert_eq!(bias(&b), Some(-1.25));
        assert_eq!(bias(&b[..7]), None);
        put(&mut b, 0, &[f32::INFINITY]);
        assert_eq!(bias(&b), None);
    }
}
