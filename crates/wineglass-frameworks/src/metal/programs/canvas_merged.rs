//! Source-verified Unity canvas vertex variant with a single Metal constant block.
//! Unlike the split-buffer canvas variant, this layout contains all matrices,
//! a binary16 tint, and mask/texture parameters at their declared MSL offsets.
use crate::metal::ui_shader::{half, signature, FragUniforms, Fragment, Vertex};

const SIGNATURE: (usize, u128) = (2647, 0x8b2131b67056c047fbcb4de6bfc945cc);
pub(super) const BUFFER_SIZE: usize = 264;

pub(super) fn classify(source: &str) -> bool {
    source.len() <= 8192 && signature(source) == SIGNATURE
}

/// The two captured fragment sources use the same canvas operations as the
/// split-buffer variant but `_TextureSampleAdd` is half4, followed by float4
/// clip rect at offset 16. Exact source fingerprints gate both stages.
pub(super) fn classify_fragment(source: &str) -> Option<Fragment> {
    if source.len() > 8192 {
        return None;
    }
    let (mask, cutout) = match signature(source) {
        (1740, 0x218e325223b27707990d12251caae353) => (true, false),
        (1947, 0x5b507f78bab05e7e09f34733e755a4ba) => (true, true),
        (1316, 0x743b14abda2774ac40bdff9047bfa7a8) => (false, false),
        (1538, 0xc305878c20fa52b6422b937e30e6a70) => (false, true),
        _ => return None,
    };
    Some(Fragment {
        premultiply: true,
        mask,
        cutout,
    })
}

pub(super) fn fragment_uniforms(buffer: &[u8], mask: bool) -> Option<FragUniforms> {
    if buffer.len() < if mask { 32 } else { 8 } {
        return None;
    }
    let add = std::array::from_fn(|i| {
        widen_half(u16::from_le_bytes(
            buffer[2 * i..2 * i + 2].try_into().unwrap(),
        ))
    });
    Some(FragUniforms {
        add,
        clip: if mask { floats(buffer, 16)? } else { [0.; 4] },
        outline: [0.; 4],
        lighting: None,
        sdf: None,
    })
}

fn floats<const N: usize>(bytes: &[u8], offset: usize) -> Option<[f32; N]> {
    let v = bytes.get(offset..offset.checked_add(N * 4)?)?;
    Some(std::array::from_fn(|i| {
        f32::from_le_bytes(v[i * 4..i * 4 + 4].try_into().unwrap())
    }))
}

fn columns(bytes: &[u8], offset: usize) -> Option<[[f32; 4]; 4]> {
    Some([
        floats(bytes, offset)?,
        floats(bytes, offset + 16)?,
        floats(bytes, offset + 32)?,
        floats(bytes, offset + 48)?,
    ])
}

fn widen_half(bits: u16) -> f32 {
    let sign = if bits & 0x8000 != 0 { -1. } else { 1. };
    let exp = (bits >> 10) & 31;
    let frac = bits & 1023;
    match exp {
        0 => sign * (frac as f32) * (1. / 16_777_216.),
        31 if frac == 0 => sign * f32::INFINITY,
        31 => f32::NAN,
        _ => sign * (1. + frac as f32 / 1024.) * 2f32.powi(exp as i32 - 15),
    }
}

#[derive(Clone, Copy, Debug)]
pub(super) struct Uniforms {
    tint: [f32; 4],
    clip: [f32; 4],
    st: [f32; 4],
    soft: [f32; 2],
    screen: [f32; 2],
    projection_xy: [[f32; 2]; 2],
    world: [[f32; 4]; 4],
    vp: [[f32; 4]; 4],
}

impl Uniforms {
    pub(super) fn read(buffer: &[u8]) -> Option<Self> {
        if buffer.len() < BUFFER_SIZE {
            return None;
        }
        let tint = std::array::from_fn(|i| {
            let at = 208 + i * 2;
            widen_half(u16::from_le_bytes(buffer[at..at + 2].try_into().unwrap()))
        });
        Some(Self {
            tint,
            clip: floats(buffer, 224)?,
            st: floats(buffer, 240)?,
            soft: floats(buffer, 256)?,
            screen: floats(buffer, 0)?,
            projection_xy: [floats(buffer, 80)?, floats(buffer, 96)?],
            world: columns(buffer, 16)?,
            vp: columns(buffer, 144)?,
        })
    }

    pub(super) fn shade(&self, pos: [f32; 4], color: [f32; 4], uv: [f32; 2]) -> Vertex {
        // The shader adds model translation directly, not multiplied by input.w.
        let m = &self.world;
        let world: [f32; 4] = std::array::from_fn(|i| {
            m[2][i].mul_add(pos[2], m[0][i].mul_add(pos[0], pos[1] * m[1][i])) + m[3][i]
        });
        let m = &self.vp;
        let p: [f32; 4] = std::array::from_fn(|i| {
            m[3][i].mul_add(
                world[3],
                m[2][i].mul_add(world[2], m[0][i].mul_add(world[0], world[1] * m[1][i])),
            )
        });
        let clip = self.clip.map(|x| x.clamp(-2.0e10, 2.0e10));
        let denom: [f32; 2] = std::array::from_fn(|i| {
            self.projection_xy[0][i]
                .mul_add(self.screen[0], self.screen[1] * self.projection_xy[1][i])
                .abs()
        });
        let mask = [
            -clip[2] + pos[0].mul_add(2., -clip[0]),
            -clip[3] + pos[1].mul_add(2., -clip[1]),
            0.25 / self.soft[0].mul_add(0.25, (p[3] / denom[0]).abs()),
            0.25 / self.soft[1].mul_add(0.25, (p[3] / denom[1]).abs()),
        ];
        Vertex {
            pos: p,
            color: std::array::from_fn(|i| half(color[i] * self.tint[i])),
            uv: std::array::from_fn(|i| uv[i].mul_add(self.st[i], self.st[i + 2])),
            uv2: [0.; 2],
            mask,
            extra: 0.,
            // TEXCOORD1 is the unmodified position attribute; use field when a
            // paired fragment consumes it rather than silently dropping it.
            aux: [0.; 6],
            field: pos,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn put(buf: &mut [u8], offset: usize, values: &[f32]) {
        for (i, value) in values.iter().enumerate() {
            buf[offset + 4 * i..offset + 4 * i + 4].copy_from_slice(&value.to_le_bytes());
        }
    }

    fn identity(buf: &mut [u8], offset: usize) {
        for i in 0..4 {
            put(buf, offset + i * 20, &[1.]);
        }
    }

    #[test]
    fn merged_canvas_reads_packed_half_color_and_single_buffer() {
        let mut bytes = [0; BUFFER_SIZE];
        put(&mut bytes, 0, &[100., 100., 0., 0.]);
        for offset in [16, 80, 144] {
            identity(&mut bytes, offset);
        }
        put(&mut bytes, 16 + 48, &[1., 2., 3., 1.]);
        for (i, bits) in [0x3800u16, 0x3c00, 0x4000, 0x3400].into_iter().enumerate() {
            bytes[208 + i * 2..210 + i * 2].copy_from_slice(&bits.to_le_bytes());
        }
        // Padding after half4 is not interpreted as another uniform.
        bytes[216..224].fill(0xff);
        put(&mut bytes, 224, &[-10., -20., 10., 20.]);
        put(&mut bytes, 240, &[2., 3., 0.25, 0.5]);
        put(&mut bytes, 256, &[0., 0.]);
        assert!(Uniforms::read(&bytes[..263]).is_none());
        let v = Uniforms::read(&bytes).unwrap().shade(
            [2., 3., 4., 7.],
            [0.5, 0.5, 0.5, 0.5],
            [0.25, 0.5],
        );
        assert_eq!(v.pos, [3., 5., 7., 1.]);
        assert_eq!(v.color, [0.25, 0.5, 1., 0.125]);
        assert_eq!(v.uv, [0.75, 2.]);
        assert_eq!(v.field, [2., 3., 4., 7.]);
        assert_eq!(&v.mask[..2], &[4., 6.]);
        assert_eq!(&v.mask[2..], &[25., 25.]);
    }

    #[test]
    fn half_uniforms_preserve_subnormal_and_signed_values() {
        assert_eq!(widen_half(1), 1. / 16_777_216.);
        assert_eq!(widen_half(0xbc00), -1.);
        assert_eq!(widen_half(0x8000).to_bits(), (-0.0f32).to_bits());
    }

    #[test]
    fn merged_canvas_fragment_reads_half4_and_float_clip_and_shades() {
        let mut bytes = [0u8; 32];
        for (i, bits) in [0x3800u16, 0, 0, 0x3400].into_iter().enumerate() {
            bytes[i * 2..i * 2 + 2].copy_from_slice(&bits.to_le_bytes());
        }
        bytes[8..16].fill(0xff);
        put(&mut bytes, 16, &[-1., -1., 1., 1.]);
        assert!(fragment_uniforms(&bytes[..31], true).is_none());
        let u = fragment_uniforms(&bytes, true).unwrap();
        assert_eq!(u.add, [0.5, 0., 0., 0.25]);
        assert_eq!(u.clip, [-1., -1., 1., 1.]);
        let plain = fragment_uniforms(&bytes[..8], false).unwrap();
        assert_eq!(plain.add, u.add);
        assert_eq!(plain.clip, [0.; 4]);
        let f = Fragment {
            premultiply: true,
            mask: true,
            cutout: false,
        };
        let color = f
            .shade(
                [0.5, 1., 1., 1.],
                [0., 0., 1., 1.],
                [0.5, 0.5, 0.25, 0.25],
                &u,
            )
            .unwrap();
        assert_eq!(color, [0.25, 0.25, 0.125, 0.5]);
    }

    #[test]
    fn unknown_sources_are_not_accepted() {
        assert!(!classify("vertex A xlatMtlMain(){return A();}"));
    }
}
