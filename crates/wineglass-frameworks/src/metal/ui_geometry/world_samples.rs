//! Sampled world lighting resources (separate from color targets).  The
//! forward graph binds a genuine six-face probe and a depth-comparison map.
//! Implement only the supported normalized color/depth formats.
#![allow(dead_code)] // consumed by the forward graph lowering
use super::{bytes_per, depth_fmt, lerp4, ok_dims, rgba, sample_fmt, Mip, Sampler};
#[derive(Clone, Copy)]
pub(in crate::metal) struct Cube<'a> {
    pub format: u64,
    pub faces: &'a [[Mip<'a>; 6]],
}
#[derive(Clone, Copy)]
pub(in crate::metal) struct DepthMap<'a> {
    pub format: u64,
    pub mip: Mip<'a>,
}
fn valid(m: Mip<'_>, format: u64) -> bool {
    ok_dims(m.width, m.height)
        && m.width
            .checked_mul(m.height)
            .and_then(|v| v.checked_mul(bytes_per(format)))
            == Some(m.bytes.len())
}
impl Cube<'_> {
    pub(in crate::metal) fn valid(self, s: Sampler) -> bool {
        sample_fmt(self.format)
            && !self.faces.is_empty()
            && self.faces.len() <= 15
            && s.min <= 1
            && s.mag <= 1
            && s.mip <= 2
            && s.lod_min.is_finite()
            && s.lod_max.is_finite()
            && s.lod_min >= 0.
            && s.lod_min <= s.lod_max
            && self.faces.iter().enumerate().all(|(level, faces)| {
                faces.iter().all(|&m| {
                    valid(m, self.format)
                        && m.width == m.height
                        && m.width == (self.faces[0][0].width >> level).max(1)
                })
            })
    }
    pub(in crate::metal) fn sample_level(
        self,
        s: Sampler,
        dir: [f32; 3],
        level: f32,
    ) -> Option<[f32; 4]> {
        if !dir.iter().all(|v| v.is_finite()) || dir == [0.; 3] || !level.is_finite() {
            return None;
        }
        let lod = level
            .clamp(s.lod_min, s.lod_max)
            .min((self.faces.len() - 1) as f32);
        let linear = if lod <= 0. { s.mag == 1 } else { s.min == 1 };
        let sample = |l: usize| cube_filter(self.faces.get(l)?, self.format, dir, linear);
        if s.mip == 0 {
            return sample(0);
        }
        if s.mip == 1 {
            return sample(lod.round() as usize);
        }
        let lo = lod.floor() as usize;
        let hi = (lo + 1).min(self.faces.len() - 1);
        Some(lerp4(sample(lo)?, sample(hi)?, lod - lo as f32))
    }
}
// Metal's slice order is +X,-X,+Y,-Y,+Z,-Z. The projected face coordinates
// use the standard top-left cube image orientation. At edges, remap a filter
// tap to its neighboring face rather than clamp it to the original face.
fn face_uv(d: [f32; 3]) -> (usize, [f32; 2]) {
    let [x, y, z] = d;
    let a = [x.abs(), y.abs(), z.abs()];
    let (face, sc, tc, ma) = if a[0] >= a[1] && a[0] >= a[2] {
        if x >= 0. {
            (0, -z, -y, a[0])
        } else {
            (1, z, -y, a[0])
        }
    } else if a[1] >= a[2] {
        if y >= 0. {
            (2, x, z, a[1])
        } else {
            (3, x, -z, a[1])
        }
    } else if z >= 0. {
        (4, x, -y, a[2])
    } else {
        (5, -x, -y, a[2])
    };
    (
        face,
        [(sc / ma).mul_add(0.5, 0.5), (tc / ma).mul_add(0.5, 0.5)],
    )
}
fn face_dir(face: usize, s: f32, t: f32) -> [f32; 3] {
    let x = s.mul_add(2., -1.);
    let y = t.mul_add(2., -1.);
    match face {
        0 => [1., -y, -x],
        1 => [-1., -y, x],
        2 => [x, 1., y],
        3 => [x, -1., -y],
        4 => [x, -y, 1.],
        _ => [-x, -y, -1.],
    }
}
fn cube_filter(faces: &[Mip<'_>; 6], format: u64, dir: [f32; 3], linear: bool) -> Option<[f32; 4]> {
    let (face, uv) = face_uv(dir);
    let n = faces[face].width as i64;
    let bpp = bytes_per(format);
    let texel = |f: usize, x: i64, y: i64| -> Option<[f32; 4]> {
        let m = faces[f];
        let x = x.clamp(0, n - 1) as usize;
        let y = y.clamp(0, n - 1) as usize;
        let at = (y * m.width + x).checked_mul(bpp)?;
        Some(rgba(format, m.bytes.get(at..at + bpp)?))
    };
    let map_neighbor = |x: i64, y: i64| -> Option<[f32; 4]> {
        let dir = face_dir(
            face,
            (x as f32 + 0.5) / n as f32,
            (y as f32 + 0.5) / n as f32,
        );
        let (f, st) = face_uv(dir);
        texel(
            f,
            (st[0] * n as f32).floor() as i64,
            (st[1] * n as f32).floor() as i64,
        )
    };
    let tap = |x: i64, y: i64| -> Option<[f32; 4]> {
        let ox = x < 0 || x >= n;
        let oy = y < 0 || y >= n;
        if !ox && !oy {
            return texel(face, x, y);
        }
        if ox && oy {
            // The cube corner has three adjacent texels and no unique fourth.
            let a = texel(face, x, y)?;
            let b = map_neighbor(x, y.clamp(0, n - 1))?;
            let c = map_neighbor(x.clamp(0, n - 1), y)?;
            return Some(std::array::from_fn(|i| (a[i] + b[i] + c[i]) / 3.));
        }
        map_neighbor(x, y)
    };
    let s = uv[0] * n as f32;
    let t = uv[1] * n as f32;
    if !linear {
        return texel(face, s.floor() as i64, t.floor() as i64);
    }
    let x = s - 0.5;
    let y = t - 0.5;
    let ix = x.floor() as i64;
    let iy = y.floor() as i64;
    Some(lerp4(
        lerp4(tap(ix, iy)?, tap(ix + 1, iy)?, x - x.floor()),
        lerp4(tap(ix, iy + 1)?, tap(ix + 1, iy + 1)?, x - x.floor()),
        y - y.floor(),
    ))
}
impl DepthMap<'_> {
    pub(in crate::metal) fn valid(self) -> bool {
        depth_fmt(self.format) && valid(self.mip, self.format)
    }
    fn texel(self, x: i64, y: i64) -> Option<f32> {
        let m = self.mip;
        let x = x.clamp(0, m.width as i64 - 1) as usize;
        let y = y.clamp(0, m.height as i64 - 1) as usize;
        let bpp = bytes_per(self.format);
        let at = (y * m.width + x).checked_mul(bpp)?;
        let b = m.bytes.get(at..at + bpp)?;
        let v = match self.format {
            250 => u16::from_le_bytes(b.try_into().ok()?) as f32 / 65535.,
            255 => (u32::from_le_bytes(b.try_into().ok()?) & 0x00ff_ffff) as f32 / 16777215.,
            252 | 260 => f32::from_le_bytes(b[..4].try_into().ok()?),
            _ => return None,
        };
        v.is_finite().then_some(v)
    }
    /// The captured shader's constexpr sampler is normalized, clamp-to-edge,
    /// linear and greater_equal. Compare each depth tap BEFORE filtering.
    pub(in crate::metal) fn compare_ge(self, uv: [f32; 2], reference: f32) -> Option<f32> {
        if !uv.iter().all(|v| v.is_finite()) || !reference.is_finite() {
            return None;
        }
        let sample = |x, y| -> Option<f32> {
            Some(if reference >= self.texel(x, y)? {
                1.
            } else {
                0.
            })
        };
        let x = uv[0].clamp(0., 1.) * self.mip.width as f32 - 0.5;
        let y = uv[1].clamp(0., 1.) * self.mip.height as f32 - 0.5;
        let ix = x.floor() as i64;
        let iy = y.floor() as i64;
        let lerp = |a: f32, b: f32, t: f32| (b - a).mul_add(t, a);
        Some(lerp(
            lerp(sample(ix, iy)?, sample(ix + 1, iy)?, x - x.floor()),
            lerp(sample(ix, iy + 1)?, sample(ix + 1, iy + 1)?, x - x.floor()),
            y - y.floor(),
        ))
    }
}

pub(in crate::metal) fn valid_cookie(tex: super::Texture<'_>, sampler: Sampler) -> bool {
    super::valid_tex(tex, sampler)
}
pub(in crate::metal) fn base_sample(
    tex: super::Texture<'_>,
    sampler: Sampler,
    uv: [f32; 2],
    dx: [f32; 2],
    dy: [f32; 2],
    bias: f32,
) -> [f32; 4] {
    let mut sampler = sampler;
    sampler.lod_bias += bias;
    super::sample(
        tex,
        sampler,
        uv.map(f64::from),
        dx.map(f64::from),
        dy.map(f64::from),
    )
    .map(crate::metal::ui_shader::half)
}
pub(in crate::metal) fn cookie_sample(
    tex: super::Texture<'_>,
    sampler: Sampler,
    uv: [f32; 2],
    dx: [f32; 2],
    dy: [f32; 2],
    bias: f32,
    format: f32,
) -> [f32; 3] {
    let mut sampler = sampler;
    sampler.lod_bias += bias;
    channel(
        super::sample(
            tex,
            sampler,
            uv.map(f64::from),
            dx.map(f64::from),
            dy.map(f64::from),
        ),
        format,
    )
}
pub(in crate::metal) fn atlas_cookie_sample(
    tex: super::Texture<'_>,
    uv: [f32; 2],
    format: f32,
) -> [f32; 3] {
    let s = Sampler {
        min: 1,
        mag: 1,
        ..Default::default()
    };
    channel(
        super::sample_level(tex, s, 0, uv.map(f64::from), true),
        format,
    )
}
fn channel(raw: [f32; 4], format: f32) -> [f32; 3] {
    let h = raw.map(crate::metal::ui_shader::half);
    if format == 0. {
        [h[0], h[1], h[2]]
    } else if format == 1. {
        [h[3]; 3]
    } else {
        [h[0]; 3]
    }
}
pub(in crate::metal) fn project_cookie(
    m: [[f32; 4]; 4],
    world: [f32; 3],
    rect: [f32; 4],
    kind: Option<i32>,
) -> Option<[f32; 2]> {
    let v: [f32; 4] = std::array::from_fn(|i| {
        m[2][i].mul_add(world[2], m[0][i].mul_add(world[0], world[1] * m[1][i])) + m[3][i]
    });
    let map = |x: f32| x.mul_add(0.5, 0.5);
    let uv = match kind {
        None => [map(v[0]), map(v[1])],
        Some(0) => [
            map(v[0] / v[3]).clamp(0., 1.),
            map(v[1] / v[3]).clamp(0., 1.),
        ],
        Some(1) => [map(v[0]) - map(v[0]).floor(), map(v[1]) - map(v[1]).floor()],
        Some(_) => {
            let p = [v[0] / v[3], v[1] / v[3], v[2] / v[3]];
            let len = (p[0] * p[0] + p[1] * p[1] + p[2] * p[2]).sqrt();
            if len <= 0. || !len.is_finite() {
                return None;
            }
            let p = p.map(|x| x / len);
            let inv = 1. / (p[0].abs() + p[1].abs() + p[2].abs()).max(0.000001);
            let fold = (-p[2] * inv).clamp(0., 1.);
            std::array::from_fn(|i| {
                let a = if p[i] * inv >= 0. { fold } else { -fold };
                map(p[i].mul_add(inv, a)).clamp(0., 1.)
            })
        }
    };
    let uv = if kind.is_some() {
        std::array::from_fn(|i| rect[i].mul_add(uv[i], rect[2 + i]))
    } else {
        uv
    };
    uv.iter().all(|v| v.is_finite()).then_some(uv)
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn directional_spot_point_cookie_projection_and_real_format_channels() {
        let id = [
            [1., 0., 0., 0.],
            [0., 1., 0., 0.],
            [0., 0., 1., 0.],
            [0., 0., 0., 1.],
        ];
        let rect = [0.5, 0.5, 0.25, 0.25];
        assert_eq!(
            project_cookie(id, [0., 0., 1.], rect, None),
            Some([0.5, 0.5])
        );
        assert_eq!(
            project_cookie(id, [3., -3., 1.], rect, Some(0)),
            Some([0.75, 0.25])
        );
        assert_eq!(
            project_cookie(id, [2., -2., 1.], rect, Some(1)),
            Some([0.5, 0.5])
        );
        assert_eq!(
            project_cookie(id, [1., 0., 0.], rect, Some(2)),
            Some([0.75, 0.5])
        );
        assert_eq!(
            project_cookie(id, [0., 0., -1.], rect, Some(2)),
            Some([0.75, 0.75])
        );
        assert_eq!(project_cookie(id, [0.; 3], rect, Some(2)), None);
        let m = [Mip {
            width: 2,
            height: 1,
            bytes: &[255, 0, 0, 64, 0, 255, 128, 192],
        }];
        let t = super::super::Texture {
            format: 70,
            mips: &m,
        };
        let s = Sampler::default();
        assert_eq!(
            cookie_sample(t, s, [0.25, 0.5], [0.; 2], [0.; 2], 0., 0.),
            [1., 0., 0.]
        );
        let alpha = crate::metal::ui_shader::half(192. / 255.);
        assert_eq!(
            cookie_sample(t, s, [0.75, 0.5], [0.; 2], [0.; 2], 0., 1.),
            [alpha; 3]
        );
        assert_eq!(
            cookie_sample(t, s, [0.75, 0.5], [0.; 2], [0.; 2], 0., 2.),
            [0.; 3]
        );
        let c = atlas_cookie_sample(t, [0.5, 0.5], 0.);
        assert_eq!(c, [0.5, 0.5, crate::metal::ui_shader::half(64. / 255.)]);
    }
    #[test]
    fn six_faces_explicit_mip_and_linear_seam() {
        let faces = [
            [255, 0, 0, 255],
            [0, 255, 0, 255],
            [0, 0, 255, 255],
            [255, 255, 0, 255],
            [0, 255, 255, 255],
            [255, 0, 255, 255],
        ];
        let mips = [std::array::from_fn(|i| Mip {
            width: 1,
            height: 1,
            bytes: &faces[i],
        })];
        let cube = Cube {
            format: 70,
            faces: &mips,
        };
        let nearest = Sampler::default();
        assert!(cube.valid(nearest));
        for (i, dir) in [
            [1., 0., 0.],
            [-1., 0., 0.],
            [0., 1., 0.],
            [0., -1., 0.],
            [0., 0., 1.],
            [0., 0., -1.],
        ]
        .into_iter()
        .enumerate()
        {
            assert_eq!(
                cube.sample_level(nearest, dir, 6.),
                Some(faces[i].map(|v| v as f32 / 255.))
            );
        }
        let linear = Sampler {
            min: 1,
            mag: 1,
            ..nearest
        };
        assert_eq!(
            cube.sample_level(linear, [1., 0., 1.], 0.),
            Some([0.5, 0.5, 0.5, 1.])
        );
        // +X/+Y/+Z corner has all three participating, not arbitrary edge padding.
        let corner = cube.sample_level(linear, [1., 1., 1.], 0.).unwrap();
        for (v, w) in corner.into_iter().zip([1. / 3., 1. / 3., 2. / 3., 1.]) {
            assert!((v - w).abs() < 1e-6)
        }
        let full = [42u8; 16];
        let one = [0u8, 100, 200, 255];
        let levels = [
            [Mip {
                width: 2,
                height: 2,
                bytes: &full,
            }; 6],
            [Mip {
                width: 1,
                height: 1,
                bytes: &one,
            }; 6],
        ];
        let cube = Cube {
            format: 70,
            faces: &levels,
        };
        let s = Sampler { mip: 2, ..linear };
        assert!(cube.valid(s));
        let a = cube.sample_level(s, [1., 0., 0.], 0.5).unwrap();
        assert!((a[1] - 71. / 255.).abs() < 1e-6);
        assert_eq!(
            cube.sample_level(s, [1., 0., 0.], 6.),
            Some(one.map(|v| v as f32 / 255.))
        );
    }
    #[test]
    fn depth_greater_equal_compares_before_linear_filter() {
        let encoded = [0u8, 0, 255, 255, 255, 255, 0, 0];
        let m = Mip {
            width: 2,
            height: 2,
            bytes: &encoded,
        };
        let d = DepthMap {
            format: 250,
            mip: m,
        };
        assert!(d.valid());
        assert_eq!(d.compare_ge([0.5, 0.5], 0.5), Some(0.5));
        assert_eq!(d.compare_ge([0.25, 0.25], 0.), Some(1.));
        assert_eq!(d.compare_ge([0.75, 0.25], 0.5), Some(0.));
        assert_eq!(d.compare_ge([1.5, 1.5], 0.5), Some(1.));
        let f32s = [0.25f32, 0.75, 0.75, 0.25]
            .into_iter()
            .flat_map(f32::to_le_bytes)
            .collect::<Vec<_>>();
        let d = DepthMap {
            format: 252,
            mip: Mip {
                width: 2,
                height: 2,
                bytes: &f32s,
            },
        };
        assert_eq!(d.compare_ge([0.5, 0.5], 0.5), Some(0.5));
    }
}
