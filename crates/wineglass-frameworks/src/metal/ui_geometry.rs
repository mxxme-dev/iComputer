//! Bounded single-sample Metal UI triangle rasterization. Coordinates are
//! Metal clip coordinates (z in [0,w]); row zero of every plane is the top.
use super::ui_shader::{FragUniforms, Fragment, Vertex};
mod depth_bias;
mod row_bands;
pub(super) use depth_bias::validate as validate_depth_bias;
pub(super) mod world_samples;

#[derive(Clone, Copy)]
pub(super) struct Mip<'a> {
    pub width: usize,
    pub height: usize,
    pub bytes: &'a [u8],
}
#[derive(Clone, Copy)]
pub(super) struct Texture<'a> {
    pub format: u64,
    pub mips: &'a [Mip<'a>],
}
pub(super) struct Plane<'a> {
    pub width: usize,
    pub height: usize,
    pub format: u64,
    pub bytes: &'a mut [u8],
}
#[derive(Clone, Copy, Debug)]
pub(super) struct Sampler {
    pub min: u64,
    pub mag: u64,
    pub mip: u64,
    pub s: u64,
    pub t: u64,
    pub lod_min: f32,
    pub lod_max: f32,
    pub lod_bias: f32,
}
impl Default for Sampler {
    fn default() -> Self {
        Self {
            min: 0,
            mag: 0,
            mip: 0,
            s: 0,
            t: 0,
            lod_min: 0.,
            lod_max: f32::MAX,
            lod_bias: 0.,
        }
    }
}
#[derive(Clone, Copy, Debug)]
pub(super) struct Blend {
    pub enabled: bool,
    pub src_rgb: u64,
    pub dst_rgb: u64,
    pub rgb_op: u64,
    pub src_alpha: u64,
    pub dst_alpha: u64,
    pub alpha_op: u64,
}
impl Default for Blend {
    fn default() -> Self {
        Self {
            enabled: false,
            src_rgb: 1,
            dst_rgb: 0,
            rgb_op: 0,
            src_alpha: 1,
            dst_alpha: 0,
            alpha_op: 0,
        }
    }
}
#[derive(Clone, Copy, Debug)]
pub(super) struct Stencil {
    pub compare: u64,
    pub fail: u64,
    pub depth_fail: u64,
    pub pass: u64,
    pub read_mask: u32,
    pub write_mask: u32,
    pub reference: u32,
}
impl Default for Stencil {
    fn default() -> Self {
        Self {
            compare: 7,
            fail: 0,
            depth_fail: 0,
            pass: 0,
            read_mask: u32::MAX,
            write_mask: u32::MAX,
            reference: 0,
        }
    }
}
#[derive(Clone, Copy, Debug)]
pub(super) struct Raster {
    pub viewport: Option<[f64; 6]>,
    pub scissor: Option<[u64; 4]>,
    pub winding: u64,
    pub cull: u64,
    pub write_mask: u8,
    pub blend: Blend,
    pub blend_color: [f32; 4],
    pub depth_compare: u64,
    pub depth_bias: [f32; 3],
    pub depth_write: bool,
    pub front_stencil: Stencil,
    pub back_stencil: Stencil,
}
impl Default for Raster {
    fn default() -> Self {
        Self {
            viewport: None,
            scissor: None,
            winding: 0,
            cull: 0,
            write_mask: 15,
            blend: Blend::default(),
            blend_color: [0.; 4],
            depth_compare: 7,
            depth_bias: [0.; 3],
            depth_write: false,
            front_stencil: Stencil::default(),
            back_stencil: Stencil::default(),
        }
    }
}
const MAX_TRI: usize = 65_536;
const MAX_PIXEL_TESTS: usize = 64 * 1024 * 1024;
type ResultT<T> = Result<T, &'static str>;
const fn bytes_per(f: u64) -> usize {
    match f {
        1 | 10 | 11 | 253 => 1,
        30 | 31 | 250 => 2,
        70 | 71 | 80 | 81 | 92 | 252 | 255 => 4,
        260 => 8,
        _ => 0,
    }
}
fn ok_dims(w: usize, h: usize) -> bool {
    (1..=16_384).contains(&w) && (1..=16_384).contains(&h)
}
fn valid_plane(p: &Plane<'_>, wh: [usize; 2]) -> bool {
    let b = bytes_per(p.format);
    b != 0
        && [p.width, p.height] == wh
        && p.width.checked_mul(p.height).and_then(|v| v.checked_mul(b)) == Some(p.bytes.len())
}
fn color_fmt(f: u64) -> bool {
    matches!(f, 70 | 71 | 80 | 81 | 92)
}
fn sample_fmt(f: u64) -> bool {
    matches!(f, 1 | 10 | 11 | 30 | 31 | 70 | 71 | 80 | 81 | 92)
}
fn depth_fmt(f: u64) -> bool {
    matches!(f, 250 | 252 | 255 | 260)
}
fn stencil_fmt(f: u64) -> bool {
    matches!(f, 253 | 255 | 260)
}
fn uses_stencil(s: Stencil) -> bool {
    s.compare != 7 || (s.write_mask & 255 != 0 && (s.fail != 0 || s.depth_fail != 0 || s.pass != 0))
}
fn valid_stencil(s: Stencil) -> bool {
    s.compare < 8 && s.fail < 8 && s.depth_fail < 8 && s.pass < 8
}
fn srgb_decode(v: f32) -> f32 {
    if v <= 0.04045 {
        v / 12.92
    } else {
        ((v + 0.055) / 1.055).powf(2.4)
    }
}
fn srgb_encode(v: f32) -> f32 {
    if v <= 0.0031308 {
        12.92 * v
    } else {
        1.055 * v.powf(1. / 2.4) - 0.055
    }
}
fn un8(v: f32) -> u8 {
    (v.clamp(0., 1.) * 255.).round_ties_even() as u8
}
fn uf_decode(v: u32, m: u32) -> f32 {
    let e = v >> m;
    let frac = v & ((1 << m) - 1);
    match e {
        0 => (frac as f32) * 2f32.powi(-14 - m as i32),
        31 => {
            if frac == 0 {
                f32::INFINITY
            } else {
                f32::NAN
            }
        }
        _ => f32::from_bits(((e + 112) << 23) | (frac << (23 - m))),
    }
}
fn uf_encode(v: f32, m: u32) -> u32 {
    if v.is_nan() {
        return (31 << m) | (1 << (m - 1));
    }
    if v <= 0. {
        return 0;
    }
    if v.is_infinite() {
        return 31 << m;
    }
    let bits = v.to_bits();
    let e = ((bits >> 23) & 255) as i32 - 127;
    if e < -14 {
        return ((v as f64) * 2f64.powi(14 + m as i32)).round_ties_even() as u32;
    }
    if e > 15 {
        return 31 << m;
    }
    let frac = bits & 0x7f_ffff;
    let shift = 23 - m;
    let even = (frac + ((1 << (shift - 1)) - 1) + ((frac >> shift) & 1)) >> shift;
    ((e + 15) as u32 * (1 << m) + even).min(31 << m)
}
fn rgba(f: u64, b: &[u8]) -> [f32; 4] {
    if f == 92 {
        let word = u32::from_le_bytes(b[..4].try_into().unwrap());
        return [
            uf_decode(word & 0x7ff, 6),
            uf_decode((word >> 11) & 0x7ff, 6),
            uf_decode(word >> 22, 5),
            1.,
        ];
    }
    let un = |i: usize| b[i] as f32 / 255.;
    let mut v = match f {
        1 => [0., 0., 0., un(0)],
        10 | 11 => [un(0), 0., 0., 1.],
        30 | 31 => [un(0), un(1), 0., 1.],
        70 | 71 => [un(0), un(1), un(2), un(3)],
        80 | 81 => [un(2), un(1), un(0), un(3)],
        _ => unreachable!(),
    };
    if matches!(f, 11 | 31 | 71 | 81) {
        static LUT: std::sync::OnceLock<[f32; 256]> = std::sync::OnceLock::new();
        let lut = LUT.get_or_init(|| std::array::from_fn(|i| srgb_decode(i as f32 / 255.)));
        for c in &mut v[..3] {
            *c = lut[(*c * 255.).round() as usize]
        }
    }
    v
}
fn put_rgba(f: u64, b: &mut [u8], c: [f32; 4], mask: u8) {
    if f == 92 {
        let mut p = u32::from_le_bytes(b[..4].try_into().unwrap());
        for (k, shift, m) in [(0, 0, 6), (1, 11, 6), (2, 22, 5)] {
            if mask & (8 >> k) != 0 {
                let field = ((1u32 << (m + 5)) - 1) << shift;
                p = (p & !field) | (uf_encode(c[k], m) << shift)
            }
        }
        b[..4].copy_from_slice(&p.to_le_bytes());
        return;
    }
    for i in 0..4 {
        if mask & (8 >> i) != 0 {
            let j = if (f == 80 || f == 81) && i < 3 {
                2 - i
            } else {
                i
            };
            let x = if (f == 71 || f == 81) && i < 3 {
                srgb_encode(c[i].clamp(0., 1.))
            } else {
                c[i]
            };
            b[j] = un8(x)
        }
    }
}
fn compare<T: PartialOrd + PartialEq>(f: u64, a: T, b: T) -> bool {
    match f {
        0 => false,
        1 => a < b,
        2 => a == b,
        3 => a <= b,
        4 => a > b,
        5 => a != b,
        6 => a >= b,
        7 => true,
        _ => unreachable!(),
    }
}
fn depth_at(p: &Plane<'_>, i: usize) -> f32 {
    let n = i * bytes_per(p.format);
    let b = &p.bytes[n..];
    match p.format {
        250 => u16::from_le_bytes(b[..2].try_into().unwrap()) as f32 / 65535.,
        252 | 260 => f32::from_le_bytes(b[..4].try_into().unwrap()),
        255 => (u32::from_le_bytes(b[..4].try_into().unwrap()) & 0xff_ffff) as f32 / 16777215.,
        _ => unreachable!(),
    }
}
fn depth_value(f: u64, z: f64) -> f32 {
    match f {
        250 => (z.clamp(0., 1.) * 65535.).round_ties_even() as f32 / 65535.,
        255 => (z.clamp(0., 1.) * 16777215.).round_ties_even() as f32 / 16777215.,
        _ => z as f32,
    }
}
fn put_depth(p: &mut Plane<'_>, i: usize, z: f32) {
    let n = i * bytes_per(p.format);
    let b = &mut p.bytes[n..];
    match p.format {
        250 => {
            b[..2].copy_from_slice(&((z as f64 * 65535.).round_ties_even() as u16).to_le_bytes())
        }
        252 | 260 => b[..4].copy_from_slice(&z.to_le_bytes()),
        255 => b[..3]
            .copy_from_slice(&((z as f64 * 16777215.).round_ties_even() as u32).to_le_bytes()[..3]),
        _ => unreachable!(),
    }
}
fn stencil_at(f: u64, i: usize) -> usize {
    match f {
        253 => i,
        255 => i * 4 + 3,
        260 => i * 8 + 4,
        _ => unreachable!(),
    }
}
fn write_stencil(p: &mut Plane<'_>, i: usize, s: Stencil, op: u64) {
    let idx = stencil_at(p.format, i);
    let old = p.bytes[idx];
    let val = match op {
        0 => old,
        1 => 0,
        2 => s.reference as u8,
        3 => old.saturating_add(1),
        4 => old.saturating_sub(1),
        5 => !old,
        6 => old.wrapping_add(1),
        7 => old.wrapping_sub(1),
        _ => unreachable!(),
    };
    let mask = s.write_mask as u8;
    p.bytes[idx] = (old & !mask) | (val & mask);
}
fn factor(f: u64, i: usize, s: [f32; 4], d: [f32; 4], c: [f32; 4]) -> f32 {
    match f {
        0 => 0.,
        1 => 1.,
        2 => s[i],
        3 => 1. - s[i],
        4 => s[3],
        5 => 1. - s[3],
        6 => d[i],
        7 => 1. - d[i],
        8 => d[3],
        9 => 1. - d[3],
        10 => {
            if i == 3 {
                1.
            } else {
                s[3].min(1. - d[3])
            }
        }
        11 => c[i],
        12 => 1. - c[i],
        13 => c[3],
        14 => 1. - c[3],
        _ => unreachable!(),
    }
}
fn blend(s: [f32; 4], d: [f32; 4], r: Raster) -> [f32; 4] {
    let b = r.blend;
    if !b.enabled {
        return s;
    }
    std::array::from_fn(|i| {
        let (sf, df, op) = if i == 3 {
            (b.src_alpha, b.dst_alpha, b.alpha_op)
        } else {
            (b.src_rgb, b.dst_rgb, b.rgb_op)
        };
        let a = s[i] * factor(sf, i, s, d, r.blend_color);
        let z = d[i] * factor(df, i, s, d, r.blend_color);
        match op {
            0 => a + z,
            1 => a - z,
            2 => z - a,
            3 => s[i].min(d[i]),
            4 => s[i].max(d[i]),
            _ => unreachable!(),
        }
    })
}

fn valid_tex(tex: Texture<'_>, s: Sampler) -> bool {
    if !sample_fmt(tex.format)
        || tex.mips.is_empty()
        || tex.mips.len() > 15
        || s.min > 1
        || s.mag > 1
        || s.mip > 2
        || s.s > 4
        || s.t > 4
        || !s.lod_min.is_finite()
        || !s.lod_bias.is_finite()
        || s.lod_max.is_nan()
        || s.lod_min > s.lod_max
    {
        return false;
    }
    let first = tex.mips[0];
    if !ok_dims(first.width, first.height)
        || tex.mips.len() > ((first.width.max(first.height)).ilog2() + 1) as usize
    {
        return false;
    }
    tex.mips.iter().enumerate().all(|(i, l)| {
        l.width == (first.width >> i).max(1)
            && l.height == (first.height >> i).max(1)
            && l.width
                .checked_mul(l.height)
                .and_then(|v| v.checked_mul(bytes_per(tex.format)))
                == Some(l.bytes.len())
    })
}
// Called only after valid_tex. For tiny RGBA8 surfaces every lookup can be
// proved identical from the actual bytes of every mip, with no remembered state.
// Filtered UNORM8 values are finite and nonnegative. lerp4(x,x,t) returns x
// bit-for-bit for finite weights. Nearest mip choice cannot change the sample.
fn tiny_uniform_rgba8(tex: Texture<'_>, s: Sampler) -> Option<[f32; 4]> {
    if tex.format != 70 || s.min != 1 || s.mag != 1 || s.mip > 1 || s.s > 3 || s.t > 3 {
        return None; // Never fold zero-border lookups or trilinear weights.
    }
    let base = tex.mips.first()?;
    if base.width > 4 || base.height > 4 || tex.mips.len() > 3 {
        return None;
    }
    let first = base.bytes.get(..4)?;
    if !tex.mips.iter().all(|m| {
        !m.bytes.is_empty()
            && m.bytes.len() <= 64
            && m.bytes.len() % 4 == 0
            && m.bytes.chunks_exact(4).all(|p| p == first)
    }) {
        return None;
    }
    Some(rgba(70, first))
}

#[inline]
fn tiny_sample_at(color: Option<[f32; 4]>, uv: [f64; 2]) -> Option<[f32; 4]> {
    // Preserve the scalar sampler's NaN/infinity behavior for invalid UVs.
    color.filter(|_| uv[0].is_finite() && uv[1].is_finite())
}

fn uv_axis(v: f64, mode: u64) -> f64 {
    match mode {
        0 => v.clamp(0., 1.),
        1 => v.abs().min(1.),
        2 => v.rem_euclid(1.),
        3 => 1. - (v.rem_euclid(2.) - 1.).abs(),
        4 => v.clamp(-1., 2.),
        _ => unreachable!(),
    }
}
fn address(i: i64, n: usize, mode: u64) -> Option<usize> {
    let n = n as i64;
    match mode {
        0 | 1 => Some(i.clamp(0, n - 1) as usize),
        2 => Some(i.rem_euclid(n) as usize),
        3 => {
            let a = i.rem_euclid(2 * n);
            Some(if a >= n { 2 * n - 1 - a } else { a } as usize)
        }
        4 => ((0..n).contains(&i)).then_some(i as usize),
        _ => unreachable!(),
    }
}
fn lerp4(a: [f32; 4], b: [f32; 4], t: f32) -> [f32; 4] {
    std::array::from_fn(|i| a[i] + t * (b[i] - a[i]))
}
fn sample_level(tex: Texture<'_>, s: Sampler, l: usize, uv: [f64; 2], linear: bool) -> [f32; 4] {
    let m = tex.mips[l];
    let x = uv_axis(uv[0], s.s) * m.width as f64;
    let y = uv_axis(uv[1], s.t) * m.height as f64;
    let texel = |i: i64, j: i64| {
        let (Some(i), Some(j)) = (address(i, m.width, s.s), address(j, m.height, s.t)) else {
            return [
                0.,
                0.,
                0.,
                if matches!(tex.format, 1 | 70 | 71 | 80 | 81) {
                    0.
                } else {
                    1.
                },
            ];
        };
        let at = (j * m.width + i) * bytes_per(tex.format);
        rgba(tex.format, &m.bytes[at..])
    };
    if !linear {
        return texel(x.floor() as i64, y.floor() as i64);
    }
    let x = x - 0.5;
    let y = y - 0.5;
    let i = x.floor() as i64;
    let j = y.floor() as i64;
    let a = (x - i as f64) as f32;
    let b = (y - j as f64) as f32;
    lerp4(
        lerp4(texel(i, j), texel(i + 1, j), a),
        lerp4(texel(i, j + 1), texel(i + 1, j + 1), a),
        b,
    )
}
fn sample(tex: Texture<'_>, s: Sampler, uv: [f64; 2], ddx: [f64; 2], ddy: [f64; 2]) -> [f32; 4] {
    if (s.mip == 0 || tex.mips.len() == 1) && s.min == s.mag {
        return sample_level(tex, s, 0, uv, s.min == 1);
    }
    let base = tex.mips[0];
    let footprint = |v: [f64; 2]| (v[0] * base.width as f64).hypot(v[1] * base.height as f64);
    let lambda = (footprint(ddx).max(footprint(ddy)).log2() + s.lod_bias as f64)
        .clamp(s.lod_min as f64, s.lod_max as f64);
    let linear = if lambda <= 0. { s.mag == 1 } else { s.min == 1 };
    let max = (tex.mips.len() - 1) as f64;
    if s.mip == 0 || max == 0. {
        return sample_level(tex, s, 0, uv, linear);
    }
    let level = lambda.clamp(0., max);
    if s.mip == 1 {
        return sample_level(tex, s, (level + 0.5).floor() as usize, uv, linear);
    }
    let lo = level.floor() as usize;
    let hi = (lo + 1).min(max as usize);
    let a = sample_level(tex, s, lo, uv, linear);
    if hi == lo || level == lo as f64 {
        a
    } else {
        lerp4(
            a,
            sample_level(tex, s, hi, uv, linear),
            (level - lo as f64) as f32,
        )
    }
}

#[derive(Clone, Copy)]
struct Clip {
    p: [f64; 4],
    a: [f64; 23],
}
impl Clip {
    fn vertex(v: &Vertex) -> ResultT<Self> {
        let a = [
            v.color[0], v.color[1], v.color[2], v.color[3], v.uv[0], v.uv[1], v.mask[0], v.mask[1],
            v.mask[2], v.mask[3], v.extra, v.uv2[0], v.uv2[1], v.field[0], v.field[1], v.field[2],
            v.field[3], v.aux[0], v.aux[1], v.aux[2], v.aux[3], v.aux[4], v.aux[5],
        ]
        .map(f64::from);
        let p = v.pos.map(f64::from);
        if !p.iter().chain(a.iter()).all(|x| x.is_finite()) {
            return Err("non-finite UI vertex");
        }
        Ok(Self { p, a })
    }
    fn dist(self, i: usize) -> f64 {
        let [x, y, z, w] = self.p;
        match i {
            0 => w + x,
            1 => w - x,
            2 => w + y,
            3 => w - y,
            4 => z,
            _ => w - z,
        }
    }
    fn intersect(a: Self, b: Self, da: f64, db: f64) -> Self {
        // This expression is symmetric under reversing a clipped shared edge.
        let v = |p: f64, q: f64| (q * da - p * db) / (da - db);
        Self {
            p: std::array::from_fn(|i| v(a.p[i], b.p[i])),
            a: std::array::from_fn(|i| v(a.a[i], b.a[i])),
        }
    }
}
fn clipped(tri: [Clip; 3]) -> Vec<Clip> {
    let mut poly = tri.to_vec();
    for i in 0..6 {
        if poly.is_empty() {
            break;
        }
        if poly.iter().all(|v| v.dist(i) >= 0.) {
            continue;
        }
        let mut out = Vec::with_capacity(poly.len() + 1);
        let mut a = *poly.last().unwrap();
        let mut da = a.dist(i);
        for &b in &poly {
            let db = b.dist(i);
            if (da < 0.) != (db < 0.) && da != 0. && db != 0. {
                out.push(Clip::intersect(a, b, da, db))
            }
            if db >= 0. {
                out.push(b)
            }
            a = b;
            da = db;
        }
        poly = out;
    }
    // The zero clip vector has no projection; it contributes no nondegenerate screen edge.
    poly.retain(|v| v.p[3] > 0.);
    poly
}
type Point = [i64; 2];
fn edge(a: Point, b: Point, p: Point) -> i64 {
    (b[0] - a[0]) * (p[1] - a[1]) - (b[1] - a[1]) * (p[0] - a[0])
}
fn top_left(a: Point, b: Point) -> bool {
    b[1] < a[1] || (b[1] == a[1] && b[0] > a[0])
}
#[derive(Clone, Copy)]
struct Screen {
    xy: Point,
    iw: f64,
    z: f64,
    a: [f64; 23],
}
fn screen(v: Clip, vp: [f64; 6]) -> Screen {
    let iw = 1. / v.p[3];
    let x = vp[0] + (1. + v.p[0] * iw) * vp[2] * 0.5;
    let y = vp[1] + (1. - v.p[1] * iw) * vp[3] * 0.5;
    Screen {
        xy: [
            (x * 256.).round_ties_even() as i64,
            (y * 256.).round_ties_even() as i64,
        ],
        iw,
        z: vp[4] + v.p[2] * iw * (vp[5] - vp[4]),
        a: v.a.map(|v| v * iw),
    }
}
struct Tri {
    v: [Screen; 3],
    inc: [bool; 3],
    bounds: [usize; 4],
    area: f64,
    front: bool,
    dx: [f64; 3],
    dy: [f64; 3],
}
fn prepare(
    vertices: &[Vertex],
    indices: &[u32],
    r: Raster,
    w: usize,
    h: usize,
    depth_format: u64,
) -> ResultT<Vec<Tri>> {
    validate_depth_bias(r.depth_bias, depth_format)?;
    let bias_enabled = r.depth_bias[0] != 0. || r.depth_bias[1] != 0.;
    if vertices.len() > 262_144 || !indices.len().is_multiple_of(3) || indices.len() / 3 > MAX_TRI {
        return Err("UI triangle/index limit or topology");
    }
    if indices.iter().any(|&i| i as usize >= vertices.len()) {
        return Err("UI index out of bounds");
    }
    let vp = r.viewport.unwrap_or([0., 0., w as f64, h as f64, 0., 1.]);
    if !vp.iter().all(|v| v.is_finite())
        || vp[..4].iter().any(|v| v.abs() > 65536.)
        || vp[2] < 0.
        || vp[3] < 0.
        || !(0.0..=1.0).contains(&vp[4])
        || !(0.0..=1.0).contains(&vp[5])
    {
        return Err("unsupported Metal viewport");
    }
    let [sx, sy, sw, sh] = r.scissor.unwrap_or([0, 0, w as _, h as _]);
    let lo = [sx.min(w as _) as i64, sy.min(h as _) as i64];
    let hi = [
        sx.saturating_add(sw).min(w as _) as i64,
        sy.saturating_add(sh).min(h as _) as i64,
    ];
    let mut out = Vec::new();
    let mut budget = 0usize;
    if lo[0] >= hi[0] || lo[1] >= hi[1] || vp[2] == 0. || vp[3] == 0. {
        return Ok(out);
    }
    for idx in indices.chunks_exact(3) {
        let tri = [
            Clip::vertex(&vertices[idx[0] as usize])?,
            Clip::vertex(&vertices[idx[1] as usize])?,
            Clip::vertex(&vertices[idx[2] as usize])?,
        ];
        let poly = clipped(tri);
        if poly.len() < 3 {
            continue;
        }
        let bias = if bias_enabled {
            let Some(bias) = depth_bias::polygon(&poly, vp, depth_format, r.depth_bias)? else {
                continue;
            };
            bias
        } else {
            0.
        };
        let a = screen(poly[0], vp);
        for k in 1..poly.len() - 1 {
            let mut v = [a, screen(poly[k], vp), screen(poly[k + 1], vp)];
            let signed = edge(v[0].xy, v[1].xy, v[2].xy);
            if signed == 0 {
                continue;
            }
            let front = (signed > 0) == (r.winding == 0);
            if (r.cull == 1 && front) || (r.cull == 2 && !front) {
                continue;
            }
            if signed < 0 {
                v.swap(1, 2)
            }
            // Offset window z, never clip z/w or varyings. This preserves the
            // original interpolation exactly when the bias is disabled.
            if bias != 0. {
                for q in &mut v {
                    q.z += bias;
                }
            }
            let area = signed.unsigned_abs() as f64;
            let low = |c: usize| {
                v.iter()
                    .map(|q| q.xy[c])
                    .min()
                    .unwrap()
                    .div_euclid(256)
                    .clamp(lo[c], hi[c]) as usize
            };
            let high = |c: usize| {
                (v.iter().map(|q| q.xy[c]).max().unwrap() + 255)
                    .div_euclid(256)
                    .clamp(lo[c], hi[c]) as usize
            };
            let bounds = [low(0), low(1), high(0), high(1)];
            let area_pixels = (bounds[2] - bounds[0]) * (bounds[3] - bounds[1]);
            if area_pixels == 0 {
                continue;
            }
            budget = budget
                .checked_add(area_pixels)
                .ok_or("UI pixel work limit")?;
            if budget > MAX_PIXEL_TESTS || out.len() >= MAX_TRI {
                return Err("UI pixel/triangle work limit");
            }
            let inc = std::array::from_fn(|i| top_left(v[(i + 1) % 3].xy, v[(i + 2) % 3].xy));
            let dx = std::array::from_fn(|i| {
                ((v[(i + 1) % 3].xy[1] - v[(i + 2) % 3].xy[1]) * 256) as f64 / area
            });
            let dy = std::array::from_fn(|i| {
                ((v[(i + 2) % 3].xy[0] - v[(i + 1) % 3].xy[0]) * 256) as f64 / area
            });
            out.push(Tri {
                v,
                inc,
                bounds,
                area,
                front,
                dx,
                dy,
            });
        }
    }
    Ok(out)
}
fn update_stencil(
    z: &mut Option<Plane<'_>>,
    st: &mut Option<Plane<'_>>,
    idx: usize,
    state: Stencil,
    op: u64,
) {
    if op == 0 || state.write_mask & 255 == 0 {
        return;
    }
    if let Some(p) = st.as_mut() {
        write_stencil(p, idx, state, op)
    } else if let Some(p) = z.as_mut().filter(|p| stencil_fmt(p.format)) {
        write_stencil(p, idx, state, op)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum GraphColorMode {
    Color,
    SelfIllum,
    Lighting,
    SelfIllumTint,
}
impl GraphColorMode {
    pub(super) fn material_len(self) -> usize {
        match self {
            Self::Color | Self::Lighting => 16,
            Self::SelfIllum => 20,
            Self::SelfIllumTint => 32,
        }
    }
}
#[derive(Clone, Copy, Debug)]
pub(super) enum FragmentOp {
    ColorLerp,
    ClearColor,
    Mesh(super::programs::mesh::Layout, super::programs::mesh::Color),
    Canvas(Fragment),
    Splash,
    Diffuse2d,
    SimpleLit,
    Shadow,
    ShadowLegacy,
    ShadowInstanced(bool),
    Particle(super::programs::particles::Variant),
    Bitmap(super::programs::bitmap::Variant, bool),
    Sdf(bool),
    Distance(bool),
    MergedSdf(super::programs::sdf_merged::Fragment),
    Underlay,
    TextCore,
    WorldSimpleLit(bool),
    WorldDiffuse(bool),
    WorldColor {
        cookies: bool,
        instance: Option<bool>,
        shadow: bool,
        color_mode: GraphColorMode,
    },
}
impl From<Fragment> for FragmentOp {
    fn from(f: Fragment) -> Self {
        Self::Canvas(f)
    }
}
impl FragmentOp {
    pub(super) fn textured(self) -> bool {
        !matches!(
            self,
            Self::ClearColor
                | Self::Mesh(..)
                | Self::Shadow
                | Self::ShadowLegacy
                | Self::ShadowInstanced(_)
        )
    }
    pub(super) fn world(self) -> bool {
        matches!(
            self,
            Self::WorldColor { .. } | Self::WorldSimpleLit(_) | Self::WorldDiffuse(_)
        )
    }
    pub(super) fn two_textures(self) -> bool {
        matches!(
            self,
            Self::Bitmap(..) | Self::Sdf(_) | Self::Distance(_) | Self::Underlay | Self::TextCore
        )
    }
    pub(super) fn three_textures(self) -> bool {
        matches!(self, Self::Sdf(_) | Self::Distance(_) | Self::Underlay)
    }
    fn shade(
        self,
        color: [f32; 4],
        mask: [f32; 4],
        extra: f32,
        sample: [f32; 4],
        sample2: Option<[f32; 4]>,
        sample3: Option<[f32; 4]>,
        delta: f32,
        field: [f32; 4],
        underlay: f32,
        uniforms: &FragUniforms,
    ) -> Option<[f32; 4]> {
        match self {
            Self::WorldColor { .. } | Self::WorldSimpleLit(_) | Self::WorldDiffuse(_) => None, // executes only through bound world resources below
            Self::ColorLerp => Some(std::array::from_fn(|i| {
                if i == 3 {
                    return 1.;
                }
                let src = super::ui_shader::half(sample[i]);
                uniforms.clip[0].mul_add(uniforms.add[i] - src, src)
            })),
            Self::ClearColor => Some(color.map(super::ui_shader::half)),
            Self::Mesh(_, op) => Some(op.shade(color, uniforms.add)),
            Self::Canvas(f) => f.shade(color, mask, sample, uniforms),
            Self::Splash => Some(super::sprite_shader::shade(color, sample)),
            Self::Diffuse2d => Some(super::programs::diffuse_2d::shade(sample, uniforms.add)),
            Self::SimpleLit => uniforms
                .lighting
                .as_ref()?
                .shade(color, mask, extra, sample),
            Self::Shadow | Self::ShadowLegacy | Self::ShadowInstanced(_) => Some([0.; 4]),
            Self::TextCore => super::programs::sdf::shade_textcore(
                color,
                extra,
                field[0],
                delta,
                uniforms.add[0],
                sample,
                sample2?,
            ),
            Self::Underlay => uniforms
                .sdf
                .as_ref()?
                .shade_underlay(color, extra, delta, sample, sample2?, sample3?, underlay),
            Self::Distance(c) => uniforms
                .sdf
                .as_ref()?
                .shade_distance(c, color, mask, extra, field, sample, sample2?, sample3?),
            Self::MergedSdf(f) => f.shade_face_packed(color, field, mask, uniforms.clip, sample[3]),
            Self::Sdf(c) => uniforms
                .sdf
                .as_ref()?
                .shade(c, color, mask, extra, delta, sample, sample2?, sample3?),
            Self::Bitmap(v, c) => Some(super::programs::bitmap::shade(
                v, c, color, mask, sample, sample2?, uniforms,
            )),
            Self::Particle(v) => Some(super::programs::particles::shade(
                v,
                color,
                sample,
                uniforms.add,
            )),
        }
    }
}
#[allow(clippy::too_many_arguments)]
pub(super) fn draw(
    vertices: &[Vertex],
    indices: &[u32],
    texture: Texture<'_>,
    sampler: Sampler,
    state: Raster,
    fragment: impl Into<FragmentOp>,
    uniforms: &FragUniforms,
    color: Plane<'_>,
    depth: Option<Plane<'_>>,
    stencil: Option<Plane<'_>>,
) -> ResultT<()> {
    draw_two(
        vertices, indices, texture, sampler, None, state, fragment, uniforms, color, depth, stencil,
    )
}

#[allow(clippy::too_many_arguments)]
pub(super) fn draw_two(
    vertices: &[Vertex],
    indices: &[u32],
    texture: Texture<'_>,
    sampler: Sampler,
    second: Option<(Texture<'_>, Sampler)>,
    state: Raster,
    fragment: impl Into<FragmentOp>,
    uniforms: &FragUniforms,
    color: Plane<'_>,
    depth: Option<Plane<'_>>,
    stencil: Option<Plane<'_>>,
) -> ResultT<()> {
    draw_three(
        vertices, indices, texture, sampler, second, None, state, fragment, uniforms, color, depth,
        stencil,
    )
}
#[allow(clippy::too_many_arguments)]
pub(super) fn draw_three(
    vertices: &[Vertex],
    indices: &[u32],
    texture: Texture<'_>,
    sampler: Sampler,
    second: Option<(Texture<'_>, Sampler)>,
    third: Option<(Texture<'_>, Sampler)>,
    state: Raster,
    fragment: impl Into<FragmentOp>,
    uniforms: &FragUniforms,
    color: Plane<'_>,
    depth: Option<Plane<'_>>,
    stencil: Option<Plane<'_>>,
) -> ResultT<()> {
    draw_all(
        vertices, indices, texture, sampler, second, third, None, state, fragment, uniforms, color,
        depth, stencil,
    )
}
#[allow(clippy::too_many_arguments)]
pub(super) fn draw_world(
    vertices: &[Vertex],
    indices: &[u32],
    material: &super::programs::world_graph::Material,
    resources: &super::programs::world_graph::Resources<'_>,
    state: Raster,
    fragment: FragmentOp,
    uniforms: &FragUniforms,
    color: Plane<'_>,
    depth: Option<Plane<'_>>,
    stencil: Option<Plane<'_>>,
) -> ResultT<()> {
    draw_all(
        vertices,
        indices,
        Texture {
            format: 0,
            mips: &[],
        },
        Sampler::default(),
        None,
        None,
        Some((material, resources)),
        state,
        fragment,
        uniforms,
        color,
        depth,
        stencil,
    )
}
#[allow(clippy::too_many_arguments)]
pub(super) fn draw_all(
    vertices: &[Vertex],
    indices: &[u32],
    texture: Texture<'_>,
    sampler: Sampler,
    second: Option<(Texture<'_>, Sampler)>,
    third: Option<(Texture<'_>, Sampler)>,
    world: Option<(
        &super::programs::world_graph::Material,
        &super::programs::world_graph::Resources<'_>,
    )>,
    state: Raster,
    fragment: impl Into<FragmentOp>,
    uniforms: &FragUniforms,
    color: Plane<'_>,
    depth: Option<Plane<'_>>,
    stencil: Option<Plane<'_>>,
) -> ResultT<()> {
    let fragment = fragment.into();
    let wh = [color.width, color.height];
    let depth_only = !fragment.textured()
        && color.format == 0
        && color.bytes.is_empty()
        && state.write_mask == 0
        && depth.is_some()
        && stencil.is_none();
    if !ok_dims(wh[0], wh[1])
        || (!depth_only && (!color_fmt(color.format) || !valid_plane(&color, wh)))
    {
        return Err("unsupported Metal UI color target");
    }
    if fragment.textured() && !fragment.world() && !valid_tex(texture, sampler) {
        return Err("unsupported Metal UI sampled format, mips or sampler");
    }
    if fragment.two_textures() != second.is_some() || second.is_some_and(|(t, s)| !valid_tex(t, s))
    {
        return Err("missing or unsupported second Metal texture/sampler");
    }
    if fragment.three_textures() != third.is_some()
        || third.is_some_and(|(t, s)| !valid_tex(t, s))
        || fragment.three_textures() && uniforms.sdf.is_none()
    {
        return Err("missing or unsupported third Metal texture/sampler or SDF material");
    }
    if fragment.world() != world.is_some() {
        return Err("missing world material or resources");
    }
    if let Some((m, r)) = world {
        if m.needs_base() != r.base.is_some()
            || m.simple() == r.cube.is_some()
            || r.cube.is_some_and(|c| !c.valid(r.cube_sampler))
            || r.base
                .is_some_and(|(t, s)| !world_samples::valid_cookie(t, s))
            || m.requires_shadow_map(vertices) && r.shadow.is_none()
            || !m.needs_shadow() && r.shadow.is_some()
            || r.shadow.is_some_and(|s| !s.valid())
            || m.needs_cookie() != r.cookie.is_some()
            || m.needs_atlas() != r.atlas.is_some()
        {
            return Err("unsupported world resources");
        }
    }
    let b = state.blend;
    if state.cull > 2
        || state.winding > 1
        || state.write_mask > 15
        || state.depth_compare > 7
        || !valid_stencil(state.front_stencil)
        || !valid_stencil(state.back_stencil)
        || !state.blend_color.iter().all(|v| v.is_finite())
        || b.enabled
            && (b.rgb_op > 4
                || b.alpha_op > 4
                || [b.src_alpha, b.dst_alpha, b.src_rgb, b.dst_rgb]
                    .iter()
                    .any(|&v| v > 14))
    {
        return Err("unsupported Metal UI pipeline state");
    }
    if let Some(p) = &depth {
        if !depth_fmt(p.format) || !valid_plane(p, wh) {
            return Err("unsupported Metal UI depth target");
        }
    } else if state.depth_compare != 7 || state.depth_write {
        return Err("Metal UI depth state requires an attachment");
    }
    if let Some(p) = &stencil {
        if !stencil_fmt(p.format) || !valid_plane(p, wh) {
            return Err("unsupported Metal UI stencil target");
        }
    } else if (uses_stencil(state.front_stencil) || uses_stencil(state.back_stencil))
        && !depth.as_ref().is_some_and(|p| stencil_fmt(p.format))
    {
        return Err("Metal UI stencil state requires an attachment");
    }
    let tris = prepare(
        vertices,
        indices,
        state,
        wh[0],
        wh[1],
        depth.as_ref().map_or(0, |p| p.format),
    )?;
    let draw = |lo: usize, hi: usize, c: Plane<'_>, d: Option<Plane<'_>>, s: Option<Plane<'_>>| {
        raster_rows(
            &tris,
            wh,
            texture,
            sampler,
            second,
            third,
            world,
            state,
            fragment,
            uniforms,
            [lo, hi],
            c,
            d,
            s,
        )
    };
    row_bands::raster(&tris, color, depth, stencil, &draw)
}

// All coordinates, derivatives, clipping, bias and primitive order use the
// original framebuffer. Only attachment byte indices are relative to the band.
#[allow(clippy::too_many_arguments)]
fn raster_rows(
    tris: &[Tri],
    wh: [usize; 2],
    texture: Texture<'_>,
    sampler: Sampler,
    second: Option<(Texture<'_>, Sampler)>,
    third: Option<(Texture<'_>, Sampler)>,
    world: Option<(
        &super::programs::world_graph::Material,
        &super::programs::world_graph::Resources<'_>,
    )>,
    state: Raster,
    fragment: FragmentOp,
    uniforms: &FragUniforms,
    rows: [usize; 2],
    color: Plane<'_>,
    mut depth: Option<Plane<'_>>,
    mut stencil: Option<Plane<'_>>,
) -> ResultT<()> {
    let tiny_color = if fragment.textured() && !fragment.world() {
        tiny_uniform_rgba8(texture, sampler)
    } else {
        None
    };
    let deriv_needed =
        |t: Texture<'_>, s: Sampler| s.min != s.mag || s.mip != 0 && t.mips.len() > 1;
    let need_deriv = deriv_needed(texture, sampler);
    let tiny_second = second.and_then(|(t, s)| tiny_uniform_rgba8(t, s));
    let need_deriv_second = second.is_some_and(|(t, s)| deriv_needed(t, s));
    let tiny_third = third.and_then(|(t, s)| tiny_uniform_rgba8(t, s));
    let need_deriv_third = third.is_some_and(|(t, s)| deriv_needed(t, s));
    for tr in tris {
        let p = tr.v.map(|v| v.xy);
        let faces = if tr.front {
            state.front_stencil
        } else {
            state.back_stencil
        };
        let seen_stencil = uses_stencil(faces);
        let ddw = |l: [f64; 3]| l[0] * tr.v[0].iw + l[1] * tr.v[1].iw + l[2] * tr.v[2].iw;
        let dax = ddw(tr.dx);
        let day = ddw(tr.dy);
        let duv =
            |l: [f64; 3], i: usize| l[0] * tr.v[0].a[i] + l[1] * tr.v[1].a[i] + l[2] * tr.v[2].a[i];
        let nx = [duv(tr.dx, 4), duv(tr.dx, 5)];
        let ny = [duv(tr.dy, 4), duv(tr.dy, 5)];
        let (nx2, ny2) = if need_deriv_second {
            (
                [duv(tr.dx, 11), duv(tr.dx, 12)],
                [duv(tr.dy, 11), duv(tr.dy, 12)],
            )
        } else {
            ([0.; 2], [0.; 2])
        };
        let uv3_lane = if matches!(fragment, FragmentOp::Distance(_)) {
            13
        } else {
            8
        };
        let (nx3, ny3) = if need_deriv_third {
            (
                [duv(tr.dx, uv3_lane), duv(tr.dx, uv3_lane + 1)],
                [duv(tr.dy, uv3_lane), duv(tr.dy, uv3_lane + 1)],
            )
        } else {
            ([0.; 2], [0.; 2])
        };
        let merged_underlay = matches!(fragment, FragmentOp::MergedSdf(f) if f.underlay);
        let underlay_uv_lane = if merged_underlay { 11 } else { 13 };
        let (nx4, ny4) =
            if (matches!(fragment, FragmentOp::Underlay) || merged_underlay) && need_deriv {
                (
                    [
                        duv(tr.dx, underlay_uv_lane),
                        duv(tr.dx, underlay_uv_lane + 1),
                    ],
                    [
                        duv(tr.dy, underlay_uv_lane),
                        duv(tr.dy, underlay_uv_lane + 1),
                    ],
                )
            } else {
                ([0.; 2], [0.; 2])
            };
        let ex: [i64; 3] = std::array::from_fn(|i| (p[(i + 1) % 3][1] - p[(i + 2) % 3][1]) * 256);
        for y in tr.bounds[1].max(rows[0])..tr.bounds[3].min(rows[1]) {
            let at = [tr.bounds[0] as i64 * 256 + 128, y as i64 * 256 + 128];
            let mut row: [i64; 3] =
                std::array::from_fn(|i| edge(p[(i + 1) % 3], p[(i + 2) % 3], at));
            for x in tr.bounds[0]..tr.bounds[2] {
                let e = row;
                for i in 0..3 {
                    row[i] += ex[i]
                }
                if (0..3).any(|i| e[i] < 0 || (e[i] == 0 && !tr.inc[i])) {
                    continue;
                }
                let l = e.map(|v| v as f64 / tr.area);
                let denom = ddw(l); // positive: the covered triangle was clipped before division
                let a = |i: usize| {
                    (l[0] * tr.v[0].a[i] + l[1] * tr.v[1].a[i] + l[2] * tr.v[2].a[i]) / denom
                };
                let uv = [a(4), a(5)];
                let deriv = |n: [f64; 2], d: f64, uv: [f64; 2], enabled: bool| {
                    if enabled {
                        std::array::from_fn(|i| (n[i] - uv[i] * d) / denom)
                    } else {
                        [0.; 2]
                    }
                };
                let sampled = if matches!(fragment, FragmentOp::ColorLerp) {
                    let m = texture.mips[0];
                    let i = (uv[0] as f32 * uniforms.clip[1]) as usize;
                    let j = (uv[1] as f32 * uniforms.clip[2]) as usize;
                    if i >= m.width || j >= m.height {
                        [0.; 4]
                    } else {
                        rgba(
                            texture.format,
                            &m.bytes[(j * m.width + i) * bytes_per(texture.format)..],
                        )
                    }
                } else if fragment.textured() && !fragment.world() {
                    tiny_sample_at(tiny_color, uv).unwrap_or_else(|| {
                        sample(
                            texture,
                            sampler,
                            uv,
                            deriv(nx, dax, uv, need_deriv),
                            deriv(ny, day, uv, need_deriv),
                        )
                    })
                } else {
                    [0.; 4]
                };
                let sampled2 = second.map(|(t, s)| {
                    let uv2 = [a(11), a(12)];
                    let coord = if let Some(m) = uniforms.sdf.as_ref() {
                        std::array::from_fn(|i| {
                            m.face_speed[i].mul_add(m.time, uv2[i] as f32) as f64
                        })
                    } else {
                        uv2
                    };
                    tiny_sample_at(tiny_second, coord).unwrap_or_else(|| {
                        sample(
                            t,
                            s,
                            coord,
                            deriv(nx2, dax, uv2, need_deriv_second),
                            deriv(ny2, day, uv2, need_deriv_second),
                        )
                    })
                });
                let sampled3 = third.map(|(t, s)| {
                    let uv3 = [a(uv3_lane), a(uv3_lane + 1)];
                    let m = uniforms.sdf.as_ref().unwrap();
                    let coord = std::array::from_fn(|i| {
                        m.outline_speed[i].mul_add(m.time, uv3[i] as f32) as f64
                    });
                    tiny_sample_at(tiny_third, coord).unwrap_or_else(|| {
                        sample(
                            t,
                            s,
                            coord,
                            deriv(nx3, dax, uv3, need_deriv_third),
                            deriv(ny3, day, uv3, need_deriv_third),
                        )
                    })
                });
                // Screen-space SDF needs the finite difference over the fragment
                // quad, not a local analytic derivative of the perspective quotient.
                let delta = if matches!(
                    fragment,
                    FragmentOp::Sdf(_) | FragmentOp::Underlay | FragmentOp::TextCore
                ) {
                    let lane = |dx: i32, dy: i32| {
                        let ll = std::array::from_fn(|i| {
                            l[i] + tr.dx[i] * dx as f64 + tr.dy[i] * dy as f64
                        });
                        (duv(ll, 5) / ddw(ll)) as f32
                    };
                    let x0 = -(x as i32 & 1);
                    let y0 = -(y as i32 & 1);
                    (lane(x0 + 1, 0) - lane(x0, 0)).abs() + (lane(0, y0 + 1) - lane(0, y0)).abs()
                } else {
                    0.
                };
                let vcolor = std::array::from_fn(|i| a(i) as f32);
                let vmask = if matches!(
                    fragment,
                    FragmentOp::SimpleLit
                        | FragmentOp::Bitmap(_, true)
                        | FragmentOp::Sdf(_)
                        | FragmentOp::Distance(_)
                ) || matches!(fragment, FragmentOp::Canvas(f) if f.mask)
                    || matches!(fragment, FragmentOp::MergedSdf(f) if f.mask)
                {
                    std::array::from_fn(|i| a(6 + i) as f32)
                } else {
                    [0.; 4]
                };
                let extra = if matches!(
                    fragment,
                    FragmentOp::SimpleLit
                        | FragmentOp::Sdf(_)
                        | FragmentOp::Distance(_)
                        | FragmentOp::Underlay
                        | FragmentOp::TextCore
                ) {
                    a(10) as f32
                } else {
                    0.
                };
                let field = if matches!(
                    fragment,
                    FragmentOp::Distance(_) | FragmentOp::TextCore | FragmentOp::MergedSdf(_)
                ) {
                    std::array::from_fn(|i| a(13 + i) as f32)
                } else {
                    [0.; 4]
                };
                let underlay = if matches!(fragment, FragmentOp::Underlay) || merged_underlay {
                    let uv4 = [a(underlay_uv_lane), a(underlay_uv_lane + 1)];
                    tiny_sample_at(tiny_color, uv4).unwrap_or_else(|| {
                        sample(
                            texture,
                            sampler,
                            uv4,
                            deriv(nx4, dax, uv4, need_deriv),
                            deriv(ny4, day, uv4, need_deriv),
                        )
                    })[3]
                } else {
                    0.
                };
                let result = if let Some((m, r)) = world {
                    let simple = m.simple();
                    let wi = if simple { 0 } else { 6 };
                    let w = std::array::from_fn(|i| a(wi + i) as f32);
                    let n = if simple {
                        [a(3) as f32, a(6) as f32, a(7) as f32]
                    } else {
                        [a(9) as f32, a(4) as f32, a(5) as f32]
                    };
                    let sh = if simple {
                        [a(8) as f32, a(9) as f32, a(10) as f32]
                    } else {
                        [a(11) as f32, a(12) as f32, a(10) as f32]
                    };
                    let shadow = [a(13) as f32, a(14) as f32, a(15) as f32];
                    let at = |dx: i32, dy: i32, i: usize| {
                        let ll = std::array::from_fn(|j| {
                            l[j] + tr.dx[j] * dx as f64 + tr.dy[j] * dy as f64
                        });
                        (duv(ll, i) / ddw(ll)) as f32
                    };
                    let x0 = -(x as i32 & 1);
                    let y0 = -(y as i32 & 1);
                    let dx = std::array::from_fn(|i| at(x0 + 1, 0, wi + i) - at(x0, 0, wi + i));
                    let dy = std::array::from_fn(|i| at(0, y0 + 1, wi + i) - at(0, y0, wi + i));
                    if simple {
                        let uv_dx =
                            std::array::from_fn(|i| at(x0 + 1, 0, 4 + i) - at(x0, 0, 4 + i));
                        let uv_dy =
                            std::array::from_fn(|i| at(0, y0 + 1, 4 + i) - at(0, y0, 4 + i));
                        m.shade_simple(
                            r,
                            w,
                            n,
                            sh,
                            shadow,
                            [a(4) as f32, a(5) as f32],
                            uv_dx,
                            uv_dy,
                            dx,
                            dy,
                        )
                    } else {
                        let uv_dx = std::array::from_fn(|i| at(x0 + 1, 0, i) - at(x0, 0, i));
                        let uv_dy = std::array::from_fn(|i| at(0, y0 + 1, i) - at(0, y0, i));
                        m.shade_graph(r, vcolor, w, n, sh, shadow, dx, dy, uv_dx, uv_dy)
                    }
                } else if let FragmentOp::MergedSdf(f) = fragment {
                    if f.underlay {
                        let aux = std::array::from_fn(|i| a(17 + i) as f32);
                        f.shade_underlay_packed(
                            vcolor,
                            field,
                            vmask,
                            aux,
                            a(10) as f32,
                            uniforms.clip,
                            uniforms.add,
                            sampled[3],
                            underlay,
                        )
                    } else {
                        f.shade_face_packed(vcolor, field, vmask, uniforms.clip, sampled[3])
                    }
                } else {
                    fragment.shade(
                        vcolor, vmask, extra, sampled, sampled2, sampled3, delta, field, underlay,
                        uniforms,
                    )
                };
                let Some(mut out) = result else {
                    if fragment.world() {
                        return Err("invalid world material or sampled resource at fragment");
                    }
                    continue;
                };
                let idx = (y - rows[0]) * wh[0] + x;
                if seen_stencil {
                    let sp = stencil
                        .as_ref()
                        .or_else(|| depth.as_ref().filter(|q| stencil_fmt(q.format)))
                        .unwrap();
                    let current = sp.bytes[stencil_at(sp.format, idx)];
                    let m = faces.read_mask as u8;
                    if !compare(faces.compare, faces.reference as u8 & m, current & m) {
                        update_stencil(&mut depth, &mut stencil, idx, faces, faces.fail);
                        continue;
                    }
                }
                let z = l[0] * tr.v[0].z + l[1] * tr.v[1].z + l[2] * tr.v[2].z;
                if let Some(d) = depth.as_ref() {
                    if !compare(
                        state.depth_compare,
                        depth_value(d.format, z),
                        depth_at(d, idx),
                    ) {
                        if seen_stencil {
                            update_stencil(&mut depth, &mut stencil, idx, faces, faces.depth_fail)
                        }
                        continue;
                    }
                }
                if seen_stencil {
                    update_stencil(&mut depth, &mut stencil, idx, faces, faces.pass)
                }
                if state.depth_write {
                    let d = depth.as_mut().unwrap();
                    let value = depth_value(d.format, z);
                    put_depth(d, idx, value)
                }
                if state.write_mask != 0 {
                    let c = &mut color.bytes[idx * 4..idx * 4 + 4];
                    if color.format != 92 {
                        out = out.map(|v| v.clamp(0., 1.))
                    }
                    if state.blend.enabled {
                        out = blend(out, rgba(color.format, c), state)
                    }
                    put_rgba(color.format, c, out, state.write_mask);
                }
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    fn vertex(p: [f32; 4], c: [f32; 4]) -> Vertex {
        Vertex {
            pos: p,
            color: c,
            uv: [0.5; 2],
            mask: [0.; 4],
            uv2: [0.; 2],
            extra: 0.,
            aux: [0.; 6],
            field: [0.; 4],
        }
    }
    fn quad(c: [f32; 4], z: f32) -> [Vertex; 4] {
        [
            vertex([-1., 1., z, 1.], c),
            vertex([1., 1., z, 1.], c),
            vertex([-1., -1., z, 1.], c),
            vertex([1., -1., z, 1.], c),
        ]
    }
    const QUAD: [u32; 6] = [0, 1, 2, 2, 1, 3];
    const WHITE: [u8; 4] = [255; 4];
    fn frag() -> Fragment {
        Fragment {
            premultiply: false,
            mask: false,
            cutout: false,
        }
    }
    fn uniforms() -> FragUniforms {
        FragUniforms {
            add: [0.; 4],
            clip: [-100., -100., 100., 100.],
            outline: [0.; 4],
            lighting: None,
            sdf: None,
        }
    }
    fn plane<'a>(w: usize, h: usize, f: u64, b: &'a mut [u8]) -> Plane<'a> {
        Plane {
            width: w,
            height: h,
            format: f,
            bytes: b,
        }
    }
    #[allow(clippy::too_many_arguments)]
    fn solid(
        v: &[Vertex],
        ix: &[u32],
        r: Raster,
        f: Fragment,
        p: Plane<'_>,
        d: Option<Plane<'_>>,
        s: Option<Plane<'_>>,
    ) -> ResultT<()> {
        let mip = [Mip {
            width: 1,
            height: 1,
            bytes: &WHITE,
        }];
        draw(
            v,
            ix,
            Texture {
                format: 70,
                mips: &mip,
            },
            Sampler::default(),
            r,
            f,
            &uniforms(),
            p,
            d,
            s,
        )
    }
    #[test]
    fn merged_underlay_uses_two_uvs_on_one_actual_texture() {
        let mut v = quad([1., 0., 0., 1.], 0.5);
        for vert in &mut v {
            vert.uv = [0.25, 0.5];
            vert.uv2 = [0.75, 0.5];
            vert.field = [1., 0., 0., 0.];
            vert.aux = [0., 1., 0., 1., 1., 0.];
            vert.extra = 0.5;
        }
        let mip = [Mip {
            width: 2,
            height: 1,
            bytes: &[0, 0, 0, 0, 0, 0, 0, 255],
        }];
        let texture = Texture {
            format: 70,
            mips: &mip,
        };
        let sampler = Sampler {
            min: 0,
            mag: 0,
            ..Default::default()
        };
        let mut u = uniforms();
        u.add = [0., 0., 1., 1.];
        let op = FragmentOp::MergedSdf(super::super::programs::sdf_merged::Fragment {
            underlay: true,
            mask: false,
            cutout: false,
        });
        let mut out = [0; 16];
        draw(
            &v,
            &QUAD,
            texture,
            sampler,
            Raster::default(),
            op,
            &u,
            plane(2, 2, 70, &mut out),
            None,
            None,
        )
        .unwrap();
        assert_eq!(
            out,
            [0, 0, 128, 128, 0, 0, 128, 128, 0, 0, 128, 128, 0, 0, 128, 128]
        );
        // Swapping the two UVs should now render only the main face, not the
        // blue underlay: the draw path really samples at independent positions.
        for vert in &mut v {
            std::mem::swap(&mut vert.uv, &mut vert.uv2);
        }
        out.fill(0);
        draw(
            &v,
            &QUAD,
            texture,
            sampler,
            Raster::default(),
            op,
            &u,
            plane(2, 2, 70, &mut out),
            None,
            None,
        )
        .unwrap();
        assert_eq!(
            out,
            [128, 0, 0, 128, 128, 0, 0, 128, 128, 0, 0, 128, 128, 0, 0, 128]
        );
    }

    #[test]
    fn merged_underlay_auxiliary_lanes_survive_clip_and_perspective() {
        let mut a = vertex([-2., 0., 0.5, 1.], [1.; 4]);
        let mut b = vertex([0., 0., 1., 2.], [1.; 4]);
        a.aux = [0., 2., 4., 6., 8., 10.];
        b.aux = [3., 5., 7., 9., 11., 13.];
        let ca = Clip::vertex(&a).unwrap();
        let cb = Clip::vertex(&b).unwrap();
        let c = Clip::intersect(ca, cb, ca.dist(0), cb.dist(0));
        assert_eq!(c.p[0], -c.p[3]);
        assert_eq!(&c.a[17..], &[1., 3., 5., 7., 9., 11.]);
        let projected = screen(c, [0., 0., 32., 32., 0., 1.]);
        for i in 0..6 {
            assert!((projected.a[17 + i] / projected.iw - c.a[17 + i]).abs() < 1e-10);
        }
    }

    #[test]
    fn bitmap_dual_uv_and_independent_sampler_render_real_pixels() {
        let mut v = quad([1.; 4], 0.5);
        for vert in &mut v {
            let u = (vert.pos[0] + 1.) * 0.5;
            vert.uv = [u, 0.5];
            vert.uv2 = [1. - u, 0.5];
        }
        let m0 = [Mip {
            width: 2,
            height: 1,
            bytes: &[1, 2, 3, 64, 1, 2, 3, 192],
        }];
        let m1 = [Mip {
            width: 2,
            height: 1,
            bytes: &[255, 0, 0, 255, 0, 255, 0, 255],
        }];
        let t0 = Texture {
            format: 70,
            mips: &m0,
        };
        let t1 = Texture {
            format: 70,
            mips: &m1,
        };
        let s0 = Sampler::default();
        let s1 = Sampler {
            min: 1,
            mag: 1,
            ..Default::default()
        };
        let mut out = [0; 16];
        let op = FragmentOp::Bitmap(super::super::programs::bitmap::Variant::Regular, false);
        assert!(draw(
            &v,
            &QUAD,
            t0,
            s0,
            Raster::default(),
            op,
            &uniforms(),
            plane(4, 1, 70, &mut out),
            None,
            None
        )
        .is_err());
        assert_eq!(out, [0; 16]);
        draw_two(
            &v,
            &QUAD,
            t0,
            s0,
            Some((t1, s1)),
            Raster::default(),
            op,
            &uniforms(),
            plane(4, 1, 70, &mut out),
            None,
            None,
        )
        .unwrap();
        assert_eq!(
            out,
            [0, 255, 0, 64, 64, 191, 0, 64, 191, 64, 0, 192, 255, 0, 0, 192]
        );
    }
    #[test]
    fn tiny_sampling_matches_bilinear_and_nearest_mip_bit_for_bit() {
        for val in 0u8..=255 {
            let rgba = [val, val.wrapping_mul(5), 255 - val, val.wrapping_mul(17)];
            let high = rgba.repeat(16);
            let low = rgba.repeat(4);
            let m = [
                Mip {
                    width: 4,
                    height: 4,
                    bytes: &high,
                },
                Mip {
                    width: 2,
                    height: 2,
                    bytes: &low,
                },
                Mip {
                    width: 1,
                    height: 1,
                    bytes: &rgba,
                },
            ];
            let t = Texture {
                format: 70,
                mips: &m,
            };
            for mode in 0..=3 {
                for mip in 0..=1 {
                    let s = Sampler {
                        min: 1,
                        mag: 1,
                        mip,
                        s: mode,
                        t: 3 - mode,
                        ..Default::default()
                    };
                    let c = tiny_uniform_rgba8(t, s).unwrap();
                    for uv in [
                        [0., 0.],
                        [-0.125, 1.375],
                        [1.0, 0.49999],
                        [f64::MAX, -f64::MAX],
                    ] {
                        for dx in [[0., 0.], [8., -3.], [f64::NAN, f64::INFINITY]] {
                            assert_eq!(
                                tiny_sample_at(Some(c), uv).unwrap().map(f32::to_bits),
                                sample(t, s, uv, dx, [1., 0.]).map(f32::to_bits)
                            );
                        }
                    }
                    assert!(tiny_sample_at(Some(c), [f64::INFINITY, 0.]).is_none());
                    assert!(tiny_sample_at(Some(c), [1., f64::NAN]).is_none());
                }
            }
        }
    }

    #[test]
    fn tiny_sampling_refuses_mixed_or_border_sources_and_keeps_real_blend_and_depth() {
        let color = [219u8, 14, 55, 107];
        let high = color.repeat(16);
        let mut bad = color.repeat(4);
        bad[15] ^= 1;
        let m = [
            Mip {
                width: 4,
                height: 4,
                bytes: &high,
            },
            Mip {
                width: 2,
                height: 2,
                bytes: &bad,
            },
        ];
        let cfg = Sampler {
            min: 1,
            mag: 1,
            mip: 1,
            s: 2,
            t: 2,
            ..Default::default()
        };
        let t = Texture {
            format: 70,
            mips: &m,
        };
        assert!(tiny_uniform_rgba8(t, cfg).is_none());
        let m = [Mip {
            width: 4,
            height: 4,
            bytes: &high,
        }];
        let t = Texture {
            format: 70,
            mips: &m,
        };
        assert!(tiny_uniform_rgba8(t, Sampler { s: 4, ..cfg }).is_none());
        assert!(tiny_uniform_rgba8(t, Sampler { mip: 2, ..cfg }).is_none());
        assert!(tiny_uniform_rgba8(t, Sampler { mag: 0, ..cfg }).is_none());
        // Equivalent BGRA8 intentionally goes through the original sampler.
        fn render(fmt: u64, raw: &[u8], cfg: Sampler) -> (Vec<u8>, Vec<u8>) {
            let m = [Mip {
                width: 4,
                height: 4,
                bytes: raw,
            }];
            let mut px = [53u8, 29, 111, 205].repeat(15);
            let mut dep = 0.25f32.to_le_bytes().repeat(15);
            let st = Raster {
                write_mask: 10,
                depth_compare: 4,
                depth_write: true,
                blend: Blend {
                    enabled: true,
                    src_rgb: 4,
                    dst_rgb: 5,
                    ..Default::default()
                },
                ..Default::default()
            };
            draw(
                &quad([0.75, 0.5, 0.25, 0.875], 0.5),
                &QUAD,
                Texture {
                    format: fmt,
                    mips: &m,
                },
                cfg,
                st,
                frag(),
                &uniforms(),
                plane(5, 3, 80, &mut px),
                Some(plane(5, 3, 252, &mut dep)),
                None,
            )
            .unwrap();
            (px, dep)
        }
        let bgra = [color[2], color[1], color[0], color[3]].repeat(16);
        let got = render(70, &high, cfg);
        assert_eq!(got, render(80, &bgra, cfg));
        assert_ne!(got.0, [53u8, 29, 111, 205].repeat(15));
        assert_eq!(got.1, 0.5f32.to_le_bytes().repeat(15));
    }

    #[test]
    fn indexed_quad_top_left_blends_each_pixel_once_and_respects_bgra_mask() {
        let mut px = [90u8, 41, 0, 210].repeat(16);
        let r = Raster {
            write_mask: 8,
            blend: Blend {
                enabled: true,
                src_rgb: 4,
                dst_rgb: 5,
                ..Blend::default()
            },
            ..Raster::default()
        };
        solid(
            &quad([1., 0., 0., 0.5], 0.5),
            &QUAD,
            r,
            frag(),
            plane(4, 4, 80, &mut px),
            None,
            None,
        )
        .unwrap();
        for c in px.chunks_exact(4) {
            assert_eq!([c[0], c[1], c[3]], [90, 41, 210]);
            assert!((127..=129).contains(&c[2]), "{c:?}");
        }
    }
    #[test]
    fn perspective_correct_color_and_metal_near_clip() {
        let mut pixels = vec![0; 4 * 4 * 4];
        let v = [
            vertex([-1., 1., 0.5, 1.], [0., 0., 0., 1.]),
            vertex([2., 2., 1., 2.], [1., 0., 0., 1.]),
            vertex([-1., -1., 0.5, 1.], [0., 0., 0., 1.]),
        ];
        solid(
            &v,
            &[0, 1, 2],
            Raster::default(),
            frag(),
            plane(4, 4, 70, &mut pixels),
            None,
            None,
        )
        .unwrap();
        // Pixel center (1.5,0.5): lambda_B=3/8, w_B=2, so red=3/13; not affine 3/8.
        assert!((58..=60).contains(&pixels[4]), "{:?}", &pixels[4..8]);
        pixels.fill(17);
        let tri = [
            vertex([-1., 1., -0.25, 1.], [1.; 4]),
            vertex([1., 1., -0.25, 1.], [1.; 4]),
            vertex([-1., -1., -0.25, 1.], [1.; 4]),
        ];
        solid(
            &tri,
            &[0, 1, 2],
            Raster::default(),
            frag(),
            plane(4, 4, 70, &mut pixels),
            None,
            None,
        )
        .unwrap();
        assert!(pixels.iter().all(|&b| b == 17)); // GL-style [-w,+w] would incorrectly draw this
        let cross = [
            vertex([-1., 1., -0.5, 1.], [1.; 4]),
            vertex([1., 1., 0.5, 1.], [1.; 4]),
            vertex([-1., -1., 0.5, 1.], [1.; 4]),
        ];
        solid(
            &cross,
            &[0, 1, 2],
            Raster::default(),
            frag(),
            plane(4, 4, 70, &mut pixels),
            None,
            None,
        )
        .unwrap();
        assert_eq!(pixels[0], 17);
        assert_eq!(pixels[8], 255);
    }
    #[test]
    fn y_down_viewport_scissor_and_cull() {
        let v = quad([1.; 4], 0.5);
        let mut rgba = vec![0; 4 * 4 * 4];
        let r = Raster {
            viewport: Some([0., 0., 3., 3., 0., 1.]),
            scissor: Some([1, 0, 1, 1]),
            cull: 2,
            ..Raster::default()
        };
        solid(&v, &QUAD, r, frag(), plane(4, 4, 70, &mut rgba), None, None).unwrap();
        assert_eq!(&rgba[4..8], &WHITE);
        assert!(rgba[..4].iter().chain(&rgba[8..]).all(|&b| b == 0));
        rgba.fill(0);
        solid(
            &v,
            &[0, 2, 1, 2, 3, 1],
            r,
            frag(),
            plane(4, 4, 70, &mut rgba),
            None,
            None,
        )
        .unwrap();
        assert!(rgba.iter().all(|&b| b == 0));
    }
    #[test]
    fn normalized_sampler_srgb_then_filter_and_lod() {
        let lvl0 = [
            0, 0, 0, 255, 255, 255, 255, 255, 0, 0, 255, 255, 255, 0, 0, 255,
        ];
        let lvl1 = [0, 255, 0, 255];
        let ms = [
            Mip {
                width: 2,
                height: 2,
                bytes: &lvl0,
            },
            Mip {
                width: 1,
                height: 1,
                bytes: &lvl1,
            },
        ];
        let tex = Texture {
            format: 71,
            mips: &ms,
        };
        let s = Sampler {
            min: 1,
            mag: 1,
            ..Default::default()
        };
        assert_eq!(
            sample_level(tex, s, 0, [0.25, 0.75], false),
            [0., 0., 1., 1.]
        );
        let c = sample_level(tex, s, 0, [0.5, 0.25], true);
        assert!((c[0] - 0.5).abs() < 0.00001);
        let mut out = [0; 4];
        put_rgba(71, &mut out, c, 15);
        assert_eq!(out, [188, 188, 188, 255]);
        assert_eq!(
            sample(tex, Sampler { mip: 1, ..s }, [0.5; 2], [1., 0.], [0., 1.]),
            [0., 1., 0., 1.]
        );
        assert_eq!(
            sample(
                tex,
                Sampler {
                    mip: 1,
                    lod_bias: 1.,
                    ..s
                },
                [0.5; 2],
                [0.5, 0.],
                [0., 0.5]
            ),
            [0., 1., 0., 1.]
        );
        assert_eq!(
            sample_level(tex, Sampler { s: 2, ..s }, 0, [1.25, 0.75], false),
            [0., 0., 1., 1.]
        );
        let m = [Mip {
            width: 1,
            height: 1,
            bytes: &[7],
        }];
        assert_eq!(
            sample_level(
                Texture {
                    format: 10,
                    mips: &m
                },
                Sampler { s: 4, ..s },
                0,
                [-1., 0.2],
                false
            ),
            [0., 0., 0., 1.]
        );
    }
    #[test]
    fn fullscreen_color_lerp_reads_exact_texels_and_forces_opaque_alpha() {
        let mut color = [0; 8];
        let mut vertices = quad([1.; 4], 1.);
        for (v, uv) in vertices
            .iter_mut()
            .zip([[0., 0.], [1., 0.], [0., 1.], [1., 1.]])
        {
            v.uv = uv;
        }
        let texels = [252, 0, 0, 0, 0, 252, 0, 20];
        draw(
            &vertices,
            &QUAD,
            Texture {
                format: 70,
                mips: &[Mip {
                    width: 2,
                    height: 1,
                    bytes: &texels,
                }],
            },
            Sampler::default(),
            Raster::default(),
            FragmentOp::ColorLerp,
            &FragUniforms {
                add: [0., 0., 1., 0.],
                clip: [0.25, 2., 1., 0.],
                outline: [0.; 4],
                lighting: None,
                sdf: None,
            },
            plane(2, 1, 70, &mut color),
            None,
            None,
        )
        .unwrap();
        assert_eq!(color, [189, 0, 64, 255, 0, 189, 64, 255]);
    }

    #[test]
    fn untextured_graph_mesh_respects_reversed_depth() {
        use crate::metal::programs::mesh::{Color, Layout};
        let mut color = [0; 16];
        let mut depth = [0; 32];
        for (z, rgba) in [(0.8, [0., 1., 0., 0.]), (0.25, [1., 0., 0., 1.])] {
            draw(
                &quad(rgba, z),
                &QUAD,
                Texture {
                    format: 0,
                    mips: &[],
                },
                Sampler::default(),
                Raster {
                    depth_compare: 6,
                    depth_write: true,
                    ..Default::default()
                },
                FragmentOp::Mesh(Layout::Graph, Color::Opaque),
                &uniforms(),
                plane(2, 2, 70, &mut color),
                Some(plane(2, 2, 260, &mut depth)),
                None,
            )
            .unwrap();
        }
        assert_eq!(color.as_slice(), [0, 255, 0, 255].repeat(4));
        for p in depth.chunks_exact(8) {
            assert_eq!(f32::from_le_bytes(p[..4].try_into().unwrap()), 0.8);
        }
    }

    #[test]
    fn depth_bias_shadow_uses_pixel_slope_and_maximum_primitive_float_ulp() {
        let v = [
            vertex([-1., 1., 0.25, 1.], [1.; 4]),
            vertex([2., 2., 1.5, 2.], [1.; 4]),
            vertex([-1., -1., 0.5, 1.], [1.; 4]),
        ];
        let run = |bias, reverse: bool, clear: f32, test| {
            let mut ds = clear.to_le_bytes().repeat(16);
            let viewport = reverse.then_some([0., 0., 4., 4., 1., 0.]);
            draw(
                &v,
                &[0, 1, 2],
                Texture {
                    format: 0,
                    mips: &[],
                },
                Sampler::default(),
                Raster {
                    depth_bias: bias,
                    depth_write: true,
                    depth_compare: test,
                    write_mask: 0,
                    viewport,
                    ..Default::default()
                },
                FragmentOp::Shadow,
                &uniforms(),
                plane(4, 4, 0, &mut []),
                Some(plane(4, 4, 252, &mut ds)),
                None,
            )
            .unwrap();
            ds.chunks_exact(4)
                .map(|p| f32::from_le_bytes(p.try_into().unwrap()))
                .collect::<Vec<_>>()
        };
        // At (0.5,0.5) the unbiased depth is .34375. dZ/dX=.125 and dZ/dY=.0625.
        // Highest window z is .75: one ULP there is 2^-24, not the sampled z's ULP.
        let unit = 1. / 16_777_216.;
        let actual = [-1., -2.5, 0.];
        let z = run(actual, false, 0.25, 1);
        assert_eq!(z[0], 0.03125 - unit);
        assert_eq!(z[1], 0.15625 - unit);
        assert_eq!(z[2], 0.25); // biased depth test failed; don't store
        assert_eq!(run([0.; 3], false, 0.25, 1), vec![0.25; 16]);
        assert_eq!(run([0., 0., 0.1], false, 1., 7)[0], 0.34375);
        assert_eq!(run(actual, true, 0., 7)[0], 0.34375 - unit);
        assert_eq!(run([-1., -2.5, -0.0625], false, 1., 7)[0], 0.28125);
        assert_eq!(run([-1., -2.5, 0.0625], false, 1., 7)[0], z[0]);
        assert_eq!(run([1., 2.5, 0.0625], false, 1., 7)[0], 0.40625);
        assert_eq!(run([1., 2.5, -0.0625], false, 1., 7)[0], 0.65625 + unit);
    }
    #[test]
    fn depth_bias_uses_one_offset_for_clipped_polygon_before_scissor() {
        let v = [
            vertex([-1., 1., 0.75, 1.], [1.; 4]),
            vertex([1., 1., 0.125, 1.], [1.; 4]),
            vertex([0., -3., 0.125, 1.], [1.; 4]),
        ];
        let zero = prepare(&v, &[0, 1, 2], Raster::default(), 8, 8, 252).unwrap();
        let biased = prepare(
            &v,
            &[0, 1, 2],
            Raster {
                depth_bias: [1_048_576., 0., 0.],
                ..Default::default()
            },
            8,
            8,
            252,
        )
        .unwrap();
        assert_eq!(zero.len(), 2);
        // The second clipped fan has maximum < .5; both still need .75's ULP.
        assert!(zero[1].v.iter().all(|q| q.z < 0.5));
        for (z, b) in zero.iter().zip(biased) {
            for i in 0..3 {
                assert_eq!(b.v[i].z - z.v[i].z, 0.0625);
                assert_eq!(b.v[i].xy, z.v[i].xy);
            }
        }
        let outside = quad([1.; 4], -0.5);
        assert!(prepare(
            &outside,
            &QUAD,
            Raster {
                depth_bias: [16_777_216., 0., 0.],
                ..Default::default()
            },
            4,
            4,
            252
        )
        .unwrap()
        .is_empty());
    }
    #[test]
    fn depth_bias_respects_unorm_units_and_packed_stencil() {
        let v = quad([1.; 4], 0.25);
        for (fmt, stride) in [(250, 2), (255, 4), (260, 8)] {
            let mut ds = vec![0xa7; stride * 4];
            let mut color = [0; 16];
            solid(
                &v,
                &QUAD,
                Raster {
                    depth_write: true,
                    depth_bias: [2., 0., 0.],
                    ..Default::default()
                },
                frag(),
                plane(2, 2, 70, &mut color),
                Some(plane(2, 2, fmt, &mut ds)),
                None,
            )
            .unwrap();
            for p in ds.chunks_exact(stride) {
                match fmt {
                    250 => assert_eq!(u16::from_le_bytes(p[..2].try_into().unwrap()), 16_386),
                    255 => {
                        assert_eq!(u32::from_le_bytes([p[0], p[1], p[2], 0]), 4_194_306);
                        assert_eq!(p[3], 0xa7);
                    }
                    _ => {
                        assert_eq!(
                            f32::from_le_bytes(p[..4].try_into().unwrap()).to_bits(),
                            0.25f32.to_bits() + 2
                        );
                        assert_eq!(&p[4..], &[0xa7; 4]);
                    }
                }
            }
        }
    }
    #[test]
    fn depth_stencil_compare_and_discard_preserve_packed_padding() {
        let v = quad([1.; 4], 0.25);
        let mut color = vec![0; 16];
        let mut ds = Vec::new();
        for _ in 0..4 {
            ds.extend_from_slice(&0.5f32.to_le_bytes());
            ds.extend([0x3c, 0xa1, 0xb2, 0xc3]);
        }
        let st = Stencil {
            compare: 2,
            pass: 2,
            read_mask: 15,
            write_mask: 0xf0,
            reference: 0xfc,
            ..Default::default()
        };
        let r = Raster {
            depth_compare: 1,
            depth_write: true,
            front_stencil: st,
            back_stencil: st,
            ..Default::default()
        };
        solid(
            &v,
            &QUAD,
            r,
            frag(),
            plane(2, 2, 70, &mut color),
            Some(plane(2, 2, 260, &mut ds)),
            None,
        )
        .unwrap();
        for b in ds.chunks_exact(8) {
            assert_eq!(f32::from_le_bytes(b[..4].try_into().unwrap()), 0.25);
            assert_eq!(&b[4..], &[0xfc, 0xa1, 0xb2, 0xc3]);
        }
        let st = Stencil {
            depth_fail: 7,
            read_mask: 255,
            write_mask: 255,
            reference: 0xfc,
            ..st
        };
        let r = Raster {
            front_stencil: st,
            back_stencil: st,
            ..r
        };
        let saved = color.clone();
        solid(
            &quad([0., 1., 0., 1.], 0.75),
            &QUAD,
            r,
            frag(),
            plane(2, 2, 70, &mut color),
            Some(plane(2, 2, 260, &mut ds)),
            None,
        )
        .unwrap();
        assert_eq!(color, saved);
        for b in ds.chunks_exact(8) {
            assert_eq!(b[4], 0xfb)
        }
        let before = ds.clone();
        let mut f = frag();
        f.cutout = true;
        solid(
            &quad([0., 0., 0., 0.], 0.1),
            &QUAD,
            r,
            f,
            plane(2, 2, 70, &mut color),
            Some(plane(2, 2, 260, &mut ds)),
            None,
        )
        .unwrap();
        assert_eq!(ds, before);
        assert_eq!(color, saved);
    }
    #[test]
    fn hdr_channel_masks_and_invalid_draws_do_not_damage_targets() {
        let mut packed = [0; 4];
        put_rgba(92, &mut packed, [3.5, 8., 1024., 0.], 15);
        assert_eq!(rgba(92, &packed), [3.5, 8., 1024., 1.]);
        let old = u32::from_le_bytes(packed);
        put_rgba(92, &mut packed, [2., 0., 0., 0.], 8);
        assert_eq!(old & !0x7ff, u32::from_le_bytes(packed) & !0x7ff);
        assert_eq!(rgba(92, &packed)[0], 2.);
        assert_eq!(uf_encode(uf_decode(1, 6), 6), 1);
        assert_eq!(uf_encode(-1., 6), 0);
        let v = quad([1.; 4], 0.5);
        let mut dst = [23; 16];
        assert!(solid(
            &v,
            &[0, 1, 2, 0, 1, 9],
            Raster::default(),
            frag(),
            plane(2, 2, 70, &mut dst),
            None,
            None
        )
        .is_err());
        assert_eq!(dst, [23; 16]);
    }
}
