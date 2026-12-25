//! Executable software lowerings for the Unity canvas vertex stage and the two
//! fragment families packaged alongside it. Unknown programs are not compiled.
//! The dispatcher fingerprints the complete source, not a few entry-point names;
//! the guest's shader text does not need to be copied into this repository.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Fragment {
    pub premultiply: bool,
    pub mask: bool,
    pub cutout: bool,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Program {
    Vertex,
    Fragment(Fragment),
}
pub(super) fn signature(s: &str) -> (usize, u128) {
    // Normalize only line endings and trailing whitespace. Interior comments, literals,
    // type layouts, indices and operations are all part of the key.
    let mut h = 0x6c62272e07bb014262b821756295c58du128;
    let mut n = 0usize;
    for line in s.trim_end().lines() {
        for b in line.bytes().chain([b'\n']) {
            h = (h ^ u128::from(b)).wrapping_mul(0x0000000001000000000000000000013b);
            n += 1;
        }
    }
    (n, h)
}
pub(super) fn classify(source: &str) -> Option<Program> {
    if source.len() > 8192 || !source.contains("xlatMtlMain(") {
        return None;
    }
    let (premultiply, mask, cutout) = match signature(source) {
        (3656, 0x42472cc186603961dfb050839dc89d77) => return Some(Program::Vertex),
        (1022, 0x3c7c7102cabb479f3acde62f89170ef7) => (false, false, false),
        (1246, 0xfbc355948e3feeb09e7c126a40aecbd6) => (false, false, true),
        (1398, 0x609a1b261772d1d042950199874724a5) => (false, true, false),
        (1647, 0xeb186ebcc57b593f2635ad78fbd8528d) => (false, true, true),
        (1309, 0x7192b86b8507d825372d6f6296c66a16) => (true, false, false),
        (1531, 0xd9fab6523159282505e84781e715ba86) => (true, false, true),
        (1733, 0x4d7249d52a608749577d7c9bfcd79799) => (true, true, false),
        (1940, 0xba89debec5d202767f7d8aa5c9d3da00) => (true, true, true),
        _ => return None,
    };
    Some(Program::Fragment(Fragment {
        premultiply,
        mask,
        cutout,
    }))
}
fn floats<const N: usize>(bytes: &[u8], offset: usize) -> Option<[f32; N]> {
    let v = bytes.get(offset..offset.checked_add(N * 4)?)?;
    Some(std::array::from_fn(|i| {
        f32::from_le_bytes(v[i * 4..i * 4 + 4].try_into().unwrap())
    }))
}
fn columns(bytes: &[u8], base: usize) -> Option<[[f32; 4]; 4]> {
    Some([
        floats(bytes, base)?,
        floats(bytes, base + 16)?,
        floats(bytes, base + 32)?,
        floats(bytes, base + 48)?,
    ])
}
// Binary32 -> nearest-even binary16 -> binary32, with binary16 subnormals.
// All shader 'half' assignments go through this, not an 8-bit clamp.
pub(super) fn half(x: f32) -> f32 {
    let bits = x.to_bits();
    let sign = bits & 0x80000000;
    let mag = bits & 0x7fffffff;
    if mag >= 0x7f800000 {
        return x;
    }
    if mag < 0x38800000 {
        return (x * 16777216.).round_ties_even() * (1. / 16777216.);
    }
    let r = (mag + 0xfff + ((mag >> 13) & 1)) & !0x1fff;
    f32::from_bits(sign | if r >= 0x47800000 { 0x7f800000 } else { r })
}
#[derive(Clone, Copy, Debug)]
pub(super) struct Vertex {
    pub pos: [f32; 4],
    pub color: [f32; 4],
    pub uv: [f32; 2],
    pub uv2: [f32; 2],
    pub mask: [f32; 4],
    pub field: [f32; 4],
    pub aux: [f32; 6], // TMP underlay COLOR1 and TEXCOORD4, zero for other stages.
    pub extra: f32,    // the independent third SH lane for SimpleLit
}
#[derive(Clone, Copy, Debug)]
pub(super) struct VertexUniforms {
    tint: [f32; 4],
    clip: [f32; 4],
    st: [f32; 4],
    soft: [f32; 2],
    screen: [f32; 2],
    projection_xy: [[f32; 2]; 2],
    world: [[f32; 4]; 4],
    vp: [[f32; 4]; 4],
}
impl VertexUniforms {
    pub(super) fn read(globals: &[u8], camera: &[u8], draw: &[u8], frame: &[u8]) -> Option<Self> {
        Some(Self {
            tint: floats(globals, 0)?,
            clip: floats(globals, 16)?,
            st: floats(globals, 32)?,
            soft: floats(globals, 48)?,
            screen: floats(camera, 96)?,
            projection_xy: [floats(frame, 80)?, floats(frame, 96)?],
            world: columns(draw, 0)?,
            vp: columns(frame, 272)?,
        })
    }
    pub(super) fn shade(&self, pos: [f32; 4], color: [f32; 4], uv: [f32; 2]) -> Vertex {
        // The guest explicitly adds the translation column (ignoring attribute w).
        // Matrix arrays are columns. Preserve the guest's order of fused operations.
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
            aux: [0.; 6],
            field: [0.; 4],
        }
    }
}
#[derive(Clone, Debug)]
pub(super) struct FragUniforms {
    pub add: [f32; 4],
    pub clip: [f32; 4],
    pub lighting: Option<super::programs::simple_lit::Lighting>,
    pub outline: [f32; 4],
    pub sdf: Option<super::programs::sdf::Material>,
}
impl Fragment {
    pub(super) fn uniforms(self, globals: &[u8]) -> Option<FragUniforms> {
        Some(FragUniforms {
            add: floats(globals, 0)?,
            lighting: None,
            sdf: None,
            outline: [0.; 4],
            clip: if self.mask {
                floats(globals, 16)?
            } else {
                [0.; 4]
            },
        })
    }
    // 'sampled' is the real bound texture and sampler's linear-space RGBA.
    // None means the particular fragment was discarded, not a black output.
    pub(super) fn shade(
        self,
        color: [f32; 4],
        mask: [f32; 4],
        sampled: [f32; 4],
        u: &FragUniforms,
    ) -> Option<[f32; 4]> {
        let factor = if self.mask {
            let axis = |i: usize| {
                ((-u.clip[i] + u.clip[i + 2] - mask[i].abs()) * mask[i + 2]).clamp(0., 1.)
            };
            half(axis(1) * axis(0))
        } else {
            1.
        };
        let mut c = color.map(half);
        if self.premultiply {
            // The builtin version snaps interpolated alpha to an 8-bit step using half ops.
            c[3] = half(half(c[3] * 255.).round_ties_even() * half(0.00392156886));
        }
        let tex: [f32; 4] = std::array::from_fn(|i| half(sampled[i]) + u.add[i]);
        let raw: [f32; 4] = std::array::from_fn(|i| c[i] * tex[i]);
        if self.cutout {
            let test = if self.mask {
                raw[3].mul_add(factor, -0.00100000005)
            } else {
                tex[3].mul_add(c[3], -0.00100000005)
            };
            if half(test) < 0. {
                return None;
            }
        }
        if self.premultiply {
            let a = if self.mask {
                half(raw[3] * factor)
            } else {
                raw[3]
            };
            Some([
                half(raw[0] * a),
                half(raw[1] * a),
                half(raw[2] * a),
                half(a),
            ])
        } else {
            Some(raw.map(|v| half(factor * v)))
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    fn put(dst: &mut [u8], offset: usize, values: &[f32]) {
        for (i, v) in values.iter().enumerate() {
            dst[offset + i * 4..offset + i * 4 + 4].copy_from_slice(&v.to_le_bytes());
        }
    }
    fn identity(dst: &mut [u8], base: usize) {
        for i in 0..4 {
            put(dst, base + i * 20, &[1.]);
        }
    }
    #[test]
    fn actual_uniform_layout_transform_and_mask() {
        let mut gl = [0; 56];
        let mut cam = [0; 112];
        let mut draw = [0; 64];
        let mut frame = [0; 336];
        put(&mut gl, 0, &[0.5, 1., 0.25, 1.]);
        put(&mut gl, 16, &[-1., -1., 1., 1.]);
        put(&mut gl, 32, &[2., 3., 0.25, 0.25]);
        put(&mut cam, 96, &[100., 50.]);
        identity(&mut draw, 0);
        put(&mut draw, 48, &[0.25, -0.5, 0., 1.]);
        identity(&mut frame, 80);
        identity(&mut frame, 272);
        assert!(VertexUniforms::read(&gl, &cam, &draw, &frame[..335]).is_none());
        let u = VertexUniforms::read(&gl, &cam, &draw, &frame).unwrap();
        let v = u.shade([0.5, 0.25, 0.75, 9.], [1., 0.5, 1., 0.5], [0.5, 0.25]);
        assert_eq!(v.pos, [0.75, -0.25, 0.75, 1.]);
        assert_eq!(v.color, [0.5, 0.5, 0.25, 0.5]);
        assert_eq!(v.uv, [1.25, 1.]);
        assert_eq!(v.mask, [1., 0.5, 25., 12.5]);
    }
    #[test]
    fn sampled_tinted_masked_cutout_and_premultiplied_results() {
        let rgba = [0.25, 0.5, 0.75, 1.];
        let color = [0.5, 0.5, 1., 1.];
        let mask = [0., 0., 0.5, 0.25];
        let u = FragUniforms {
            add: [0.25, 0., 0., -0.5],
            clip: [-1., -1., 1., 1.],
            lighting: None,
            sdf: None,
            outline: [0.; 4],
        };
        for (pre, masked, want) in [
            (false, false, [0.25, 0.25, 0.75, 0.5]),
            (true, false, [0.125, 0.125, 0.375, 0.5]),
            (false, true, [0.125, 0.125, 0.375, 0.25]),
            (true, true, [0.0625, 0.0625, 0.1875, 0.25]),
        ] {
            let f = Fragment {
                premultiply: pre,
                mask: masked,
                cutout: true,
            };
            assert_eq!(f.shade(color, mask, rgba, &u), Some(want));
            assert_eq!(f.shade([1., 1., 1., 0.], mask, rgba, &u), None);
            assert_eq!(f.uniforms(&[0; 16]).is_some(), !masked);
        }
    }
    #[test]
    fn half_rounds_ties_subnormals_and_finite_overflow() {
        assert_eq!(half(1. + 1. / 2048.), 1.);
        assert_eq!(half(1. + 3. / 2048.), 1. + 1. / 512.);
        assert_eq!(half(1. / 33554432.), 0.);
        assert_eq!(half(3. / 33554432.), 2. / 16777216.);
        assert_eq!(half(-0.).to_bits(), (-0.0f32).to_bits());
        assert_eq!(half(65519.), 65504.);
        assert!(half(65520.).is_infinite());
    }
    #[test]
    fn unknown_or_modified_input_is_not_a_supported_canvas_program() {
        assert_eq!(signature("x\r\ny\r\n"), signature("x\ny\n"));
        assert_ne!(signature("x y"), signature("xy"));
        assert!(classify("vertex O xlatMtlMain(){ return o; }").is_none());
    }
    // A real locally captured source can be checked without copying a game's shader
    // into the test suite. Set WINEGLASS_UI_FIXTURE_LOG to the opted-in Unity log.
    #[test]
    fn actual_captured_canvas_vertex_if_fixture_supplied() {
        let Some(path) = std::env::var_os("WINEGLASS_UI_FIXTURE_LOG") else {
            return;
        };
        let text = std::fs::read_to_string(path).unwrap().replace("\r\n", "\n");
        let text = text
            .split_once("[wineglass:msl-rejected] id=ae3705dfc46a223c ")
            .unwrap()
            .1;
        let source = text
            .split_once('\n')
            .unwrap()
            .1
            .split_once("\n[wineglass:msl-end]")
            .unwrap()
            .0;
        assert_eq!(classify(source), Some(Program::Vertex));
        assert!(classify(&source.replace("0.25", "0.125")).is_none());
    }
}
