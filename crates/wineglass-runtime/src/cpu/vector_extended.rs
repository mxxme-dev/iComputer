use super::{vector_fp_minmax::fp_minmax_bits, CpuState};

// Quantize the normalized input at the midpoint of the ARM estimate bucket.
fn estimate(x: f64, sqrt: bool) -> f64 {
    if !x.is_finite() || x == 0.0 || (sqrt && x < 0.0) {
        return if sqrt { x.sqrt().recip() } else { x.recip() };
    }
    let mut a = x.abs();
    let mut scale = 1.0;
    let factor = if sqrt { 4.0 } else { 2.0 };
    while a >= 1.0 {
        a /= factor;
        scale *= 0.5;
    }
    while a < 1.0 / factor {
        a *= factor;
        scale *= 2.0;
    }
    let bins = if sqrt && a >= 0.5 { 256.0 } else { 512.0 };
    let mid = ((a * bins).floor() + 0.5) / bins;
    let r = if sqrt {
        mid.sqrt().recip()
    } else {
        mid.recip()
    };
    ((r * 256.0).round() / 256.0 * scale).copysign(x)
}

impl CpuState {
    pub(super) fn extended_simd(&mut self, w: u32) -> Option<()> {
        let d = (w & 31) as usize;
        let x = self.get_q(((w >> 5) & 31) as usize);
        let y = self.get_q(((w >> 16) & 31) as usize);
        let old = self.get_q(d);
        let q = w >> 30 & 1;
        let total = 64 << q;
        let op = w & 0xbf20_fc00;
        let unary = w & 0xbfbf_fc00;
        let mut out = 0u128;
        if matches!(op, 0x0e20_fc00 | 0x2e20_f400 | 0x0e20_e400 | 0x2e20_e400)
            || matches!(unary, 0x0ea1_d800 | 0x2ea1_d800)
        {
            let double = w >> 22 & 1 != 0;
            if double && q == 0 {
                return None;
            }
            let width = if double { 64 } else { 32 };
            let count = total / width;
            let hi = w >> 23 & 1 != 0;
            let mask = (1u128 << width) - 1;
            let as_float = |bits: u128| {
                if double {
                    f64::from_bits(bits as u64)
                } else {
                    f32::from_bits(bits as u32) as f64
                }
            };
            for i in 0..count {
                let shift = i * width;
                let a = as_float(x >> shift);
                let b = as_float(y >> shift);
                let bits = match op {
                    0x2e20_f400 => {
                        let pair = if i < count / 2 { x } else { y } >> ((2 * i % count) * width);
                        fp_minmax_bits(pair as u64, (pair >> width) as u64, double, hi, false)
                            as u128
                    }
                    0x0e20_e400 if hi => return None,
                    0x0e20_e400 => {
                        if a == b {
                            mask
                        } else {
                            0
                        }
                    }
                    0x2e20_e400 => {
                        if a > b || (!hi && a == b) {
                            mask
                        } else {
                            0
                        }
                    }
                    _ => {
                        let v = if op != 0x0e20_fc00 {
                            estimate(a, w >> 29 & 1 != 0)
                        } else if (a == 0.0 && b.is_infinite()) || (b == 0.0 && a.is_infinite()) {
                            if hi {
                                1.5
                            } else {
                                2.0
                            }
                        } else if hi {
                            (-a).mul_add(b, 3.0) * 0.5
                        } else {
                            (-a).mul_add(b, 2.0)
                        };
                        if double {
                            v.to_bits() as u128
                        } else {
                            (v as f32).to_bits() as u128
                        }
                    }
                };
                out |= (bits & mask) << shift;
            }
        } else {
            return self
                .polynomial_or_aes(w)
                .or_else(|| self.integer_extended(w, x, y, old));
        }
        self.set_q(d, out);
        Some(())
    }
    fn integer_extended(&mut self, w: u32, x: u128, y: u128, old: u128) -> Option<()> {
        let q = w >> 30 & 1;
        let unsigned = w >> 29 & 1 != 0;
        let size = w >> 22 & 3;
        let mut width = 8u32 << size;
        let mut count = (64 << q) / width;
        let mut out = 0u128;
        let mut saturated = false;
        let clamp = |v: i128, b: u32, u: bool, sat: &mut bool| {
            let limit = 1i128 << (if u { b } else { b - 1 });
            let r = v.clamp(if u { 0 } else { -limit }, limit - 1);
            *sat |= r != v;
            r as u128
        };
        let lane = |v: u128, i: u32, b: u32, u: bool| {
            let raw = (v >> (i * b)) & ((1u128 << b) - 1);
            if u {
                raw as i128
            } else {
                ((raw << (128 - b)) as i128) >> (128 - b)
            }
        };
        let op = w & 0x9f20_fc00;
        let unary = w & 0xbf3f_fc00;
        let immediate = w & 0xbf80_fc00;
        let imm = w >> 16 & 127;
        if matches!(unary, 0x0e21_4800 | 0x2e21_4800 | 0x2e21_2800)
            || matches!(op, 0x0e20_4000 | 0x0e20_6000)
            || immediate == 0x2f00_8400
        {
            let mut shift = 0;
            if immediate == 0x2f00_8400 {
                if !(8..64).contains(&imm) {
                    return None;
                }
                width = 1 << imm.ilog2();
                shift = width * 2 - imm;
            }
            if width == 64 {
                return None;
            }
            if q != 0 {
                out = old & u64::MAX as u128
            }
            for i in 0..64 / width {
                let b = 2 * width;
                let v = if matches!(op, 0x0e20_4000 | 0x0e20_6000) {
                    let a = lane(x, i, b, true);
                    let r = lane(y, i, b, true);
                    let round = if unsigned { 1 << (width - 1) } else { 0 };
                    ((if op == 0x0e20_4000 { a + r } else { a - r }) + round) as u128 >> width
                } else {
                    clamp(
                        lane(x, i, b, unary == 0x2e21_4800) >> shift,
                        width,
                        unsigned,
                        &mut saturated,
                    )
                };
                out |= (v & ((1 << width) - 1)) << (q * 64 + i * width);
            }
        } else if unary == 0x2e21_3800 || matches!(unary, 0x2e20_2800 | 0x0e20_2800) {
            if width == 64 {
                return None;
            }
            let shll = unary == 0x2e21_3800;
            for i in 0..if shll { 64 / width } else { count / 2 } {
                let v = if shll {
                    lane(x, i + q * 64 / width, width, true) << width
                } else {
                    lane(x, 2 * i, width, unsigned) + lane(x, 2 * i + 1, width, unsigned)
                };
                out |= ((v as u128) & ((1 << (width * 2)) - 1)) << (2 * width * i);
            }
        } else if w & 0xbf20_fc00 == 0x0e00_2c00 {
            let field = w >> 16 & 31;
            width = 8u32.checked_shl(field.trailing_zeros())?;
            if width >= 32 << q {
                return None;
            }
            let value = lane(x, field >> (field.trailing_zeros() + 1), width, false);
            self.write(
                w & 31,
                if q != 0 {
                    value as u64
                } else {
                    value as u32 as u64
                },
            );
            return Some(());
        } else {
            let indexed = w & 0xbf00_f400;
            let scalar = matches!(indexed, 0x2f00_0000 | 0x2f00_4000 | 0x0f00_8000);
            let shift = matches!(
                immediate,
                0x2f00_1400 | 0x0f00_1400 | 0x2f00_7400 | 0x0f00_7400 | 0x0f00_fc00
            );
            if shift {
                if imm < 8 {
                    return None;
                }
                width = 1 << imm.ilog2();
                count = (64 << q) / width;
            }
            if width == 64 && q == 0 {
                return None;
            }
            let mask = (1u128 << width) - 1;
            for i in 0..count {
                let a = lane(x, i, width, unsigned);
                let b = lane(y, i, width, unsigned);
                let prev = lane(old, i, width, true);
                let v = if shift {
                    match immediate {
                        0x0f00_fc00 if width == 32 => {
                            (f32::from_bits(a as u32) * 2f32.powi((64 - imm) as i32)) as i32 as i128
                        }
                        0x0f00_fc00 => return None,
                        0x2f00_1400 | 0x0f00_1400 => prev + (a >> (2 * width - imm)),
                        _ => clamp(a << (imm - width), width, unsigned, &mut saturated) as i128,
                    }
                } else if scalar {
                    if !matches!(width, 16 | 32) {
                        return None;
                    }
                    let reg = w >> 16 & if width == 16 { 15 } else { 31 };
                    let index = ((w >> 11 & 1) << 2 | (w >> 20 & 3)) >> (size - 1);
                    let k = lane(self.get_q(reg as usize), index, width, false);
                    match indexed {
                        0x2f00_0000 => prev + a * k,
                        0x2f00_4000 => prev - a * k,
                        _ => a * k,
                    }
                } else if unary == 0x0e20_b800 {
                    a.abs()
                } else {
                    match op {
                        0x0e20_0c00 => clamp(a + b, width, unsigned, &mut saturated) as i128,
                        0x0e20_2c00 => clamp(a - b, width, unsigned, &mut saturated) as i128,
                        0x0e20_0400 if width < 64 => (a + b) >> 1,
                        0x0e20_2400 if width < 64 => (a - b) >> 1,
                        0x0e20_7400 if width < 64 => (a - b).abs(),
                        0x0e20_8c00 if !unsigned => {
                            if a & b != 0 {
                                -1
                            } else {
                                0
                            }
                        }
                        0x0e20_b400 if !unsigned && matches!(width, 16 | 32) => {
                            clamp((a * b) >> (width - 1), width, false, &mut saturated) as i128
                        }
                        _ => return None,
                    }
                };
                out |= (v as u128 & mask) << (i * width);
            }
        }
        if saturated {
            self.fp_environment.mark_saturated();
        }
        self.set_q((w & 31) as usize, out);
        Some(())
    }
}

// Delegate ARM AES operations to hardware where the host supplies AES-NI.
#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "aes")]
unsafe fn aes_vector(op: u32, d: u128, n: u128) -> u128 {
    use std::arch::x86_64::*;
    let a: __m128i = std::mem::transmute(n);
    let b: __m128i = std::mem::transmute(d);
    let zero = _mm_setzero_si128();
    let result = match op {
        0x4e28_4800 => _mm_aesenclast_si128(_mm_xor_si128(a, b), zero),
        0x4e28_5800 => _mm_aesdeclast_si128(_mm_xor_si128(a, b), zero),
        0x4e28_6800 => _mm_aesimc_si128(_mm_aesimc_si128(_mm_aesimc_si128(a))),
        _ => _mm_aesimc_si128(a),
    };
    std::mem::transmute(result)
}

impl CpuState {
    fn polynomial_or_aes(&mut self, w: u32) -> Option<()> {
        let d = (w & 31) as usize;
        let x = self.get_q((w >> 5 & 31) as usize);
        if w & 0xbfe0_fc00 == 0x0ee0_e000 {
            let shift = (w >> 30 & 1) * 64;
            let a = (x >> shift) as u64 as u128;
            let b = (self.get_q((w >> 16 & 31) as usize) >> shift) as u64;
            let mut product = 0;
            for i in 0..64 {
                product ^= (a << i) & 0u128.wrapping_sub(((b >> i) & 1) as u128);
            }
            self.set_q(d, product);
            return Some(());
        }
        #[cfg(target_arch = "x86_64")]
        if matches!(
            w & 0xffff_fc00,
            0x4e28_4800 | 0x4e28_5800 | 0x4e28_6800 | 0x4e28_7800
        ) && std::is_x86_feature_detected!("aes")
        {
            // SAFETY: checked the host CPU feature immediately above.
            self.set_q(d, unsafe { aes_vector(w & 0xffff_fc00, self.get_q(d), x) });
            return Some(());
        }
        None
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn arithmetic() {
        let mut c = CpuState::new(0, 0);
        c.set_q(1, 0x0102_feff);
        c.set_q(2, 0x0102_0304);
        for (word, expected) in [
            (0x2e22_0c20, 0x0204_ffff),
            (0x2e22_2c20, 0x0000_fbfb),
            (0x2e22_7420, 0x0000_fbfb),
            (0x2e22_0420, 0x0102_8081),
        ] {
            assert_eq!(c.extended_simd(word), Some(()));
            assert_eq!(c.get_q(0), expected);
        }
        c.set_q(1, 0xffff_0123_00ff_0001);
        c.extended_simd(0x2e21_2820).unwrap();
        assert_eq!(c.get_q(0), 0x00ff_ff01);
        c.extended_simd(0x2e21_4820).unwrap();
        assert_eq!(c.get_q(0), 0xffff_ff01);
        c.set_q(1, 3);
        c.set_q(2, 3);
        c.extended_simd(0x0ee2_e020).unwrap();
        assert_eq!(c.get_q(0), 5);
    }
    #[test]
    fn fp_lanes() {
        let mut c = CpuState::new(0, 0);
        let pair = |a: f32, b: f32| a.to_bits() as u128 | (b.to_bits() as u128) << 32;
        c.set_q(1, pair(1., 4.));
        c.set_q(2, pair(-2., 3.));
        for (word, expected) in [
            (0x2ea2_f420, pair(1., -2.)),
            (0x2e22_f420, pair(4., 3.)),
            (0x0e22_fc20, pair(4., -10.)),
            (0x0ea2_fc20, pair(2.5, -4.5)),
        ] {
            c.extended_simd(word).unwrap();
            assert_eq!(c.get_q(0), expected);
        }
        c.extended_simd(0x0ea1_d820).unwrap();
        assert_eq!(c.get_q(0), pair(511. / 512., 511. / 2048.));
        c.extended_simd(0x2ea1_d820).unwrap();
        assert_eq!(c.get_q(0), pair(511. / 512., 511. / 1024.));
    }
}

#[test]
#[cfg(target_arch = "x86_64")]
fn aes_host_round_and_column_mapping() {
    if !std::is_x86_feature_detected!("aes") {
        return;
    }
    let mut c = CpuState::new(0, 0);
    c.extended_simd(0x4e28_4820).unwrap();
    assert_eq!(c.get_q(0), u128::from_le_bytes([0x63; 16]));
    c.extended_simd(0x4e28_5820).unwrap();
    assert_eq!(c.get_q(0), 0);
    c.set_q(1, 0x455313db);
    c.extended_simd(0x4e28_6820).unwrap();
    assert_eq!(c.get_q(0), 0xbca14d8e);
    c.extended_simd(0x4e28_7800).unwrap();
    assert_eq!(c.get_q(0), 0x455313db);
}

#[test]
fn upper_half_narrow_and_accumulate_aliases() {
    let mut c = CpuState::new(0, 0);
    c.set_q(0, 0x1234);
    c.set_q(1, 0xffff_0123_00ff_0001);
    c.extended_simd(0x6e21_4820).unwrap();
    assert_eq!(c.get_q(0), (0xffff_ff01 << 64) | 0x1234);
    c.set_q(0, 0x8000_0000_ffff_ffff);
    c.extended_simd(0x2f21_1400).unwrap();
    assert_eq!(c.get_q(0), 0x8000_0001_0000_0000);
    c.set_q(0, 1);
    c.set_q(4, 4);
    c.set_q(8, 3);
    c.extended_simd(0x6f48_0080).unwrap();
    assert_eq!(c.get_q(0), 13);
}
