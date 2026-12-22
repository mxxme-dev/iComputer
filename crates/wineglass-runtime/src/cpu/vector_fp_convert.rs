//! AdvSIMD vector conversions between binary16, binary32 and binary64.
use super::CpuState;

fn widen_half(bits: u16) -> u32 {
    let sign = u32::from(bits & 0x8000) << 16;
    let exp = (bits >> 10) & 31;
    let frac = u32::from(bits & 1023);
    sign | match exp {
        0 => (frac as f32 * (1.0 / 16777216.0)).to_bits(),
        31 if frac == 0 => 0x7f80_0000,
        31 => 0x7fc0_0000 | (frac << 13),
        _ => ((u32::from(exp) + 112) << 23) | (frac << 13),
    }
}

// Default round-to-nearest, ties-to-even, including the subnormal boundary.
fn narrow_half(bits: u32) -> u16 {
    let sign = ((bits >> 16) & 0x8000) as u16;
    let exp = ((bits >> 23) & 255) as i32;
    let frac = bits & 0x7f_ffff;
    if exp == 255 && frac != 0 {
        return sign | 0x7e00 | (frac >> 13) as u16;
    }
    if exp > 142 {
        return sign | 0x7c00;
    }
    if exp < 102 {
        return sign;
    }
    let (base, value, shift) = if exp <= 112 {
        (0u32, frac | 0x80_0000, 126 - exp)
    } else {
        (((exp - 112) as u32) << 10, frac, 13)
    };
    let bias = (1u32 << (shift - 1)) - 1 + ((value >> shift) & 1);
    sign | (base + ((value + bias) >> shift)) as u16
}

impl CpuState {
    /// FCVTL/FCVTL2 and FCVTN/FCVTN2. FCVTXN uses a separate rounding mode.
    pub(super) fn vector_fp_convert(&mut self, w: u32) -> Option<()> {
        let upper = w & (1 << 30) != 0;
        let rn = ((w >> 5) & 31) as usize;
        let rd = (w & 31) as usize;
        let key = w & 0xbfff_fc00;
        let result = match key {
            0x0e21_7800 => {
                let src = self.get_q(rn) >> if upper { 64 } else { 0 };
                let mut out = 0u128;
                for i in 0..4 {
                    out |= u128::from(widen_half((src >> (16 * i)) as u16)) << (32 * i);
                }
                out
            }
            0x0e21_6800 => {
                let src = self.get_q(rn);
                let mut out = 0u128;
                for i in 0..4 {
                    out |= u128::from(narrow_half((src >> (32 * i)) as u32)) << (16 * i);
                }
                if upper {
                    (out << 64) | u128::from(self.get_q(rd) as u64)
                } else {
                    out
                }
            }
            0x0e61_7800 => {
                let src = self.get_q(rn);
                let lanes = if upper {
                    (src >> 64) as u64
                } else {
                    src as u64
                };
                u128::from(widen(lanes as u32)) | (u128::from(widen((lanes >> 32) as u32)) << 64)
            }
            0x0e61_6800 => {
                let src = self.get_q(rn);
                let low = narrow(src as u64);
                let high = narrow((src >> 64) as u64);
                let packed = u128::from(low) | (u128::from(high) << 32);
                if upper {
                    u128::from(self.get_q(rd) as u64) | (packed << 64)
                } else {
                    packed
                }
            }
            _ => return None,
        };
        // Read both source lanes and any preserved destination half before
        // writing, including when source and destination are the same register.
        self.set_q(rd, result);
        Some(())
    }
}

fn widen(bits: u32) -> u64 {
    let v = f32::from_bits(bits);
    if v.is_nan() {
        // With default-NaN mode disabled, preserve sign and the payload,
        // shifting it into the wider fraction and quieting signaling NaNs.
        let sign = u64::from(bits & 0x8000_0000) << 32;
        let payload = u64::from(bits & 0x007f_ffff) << 29;
        sign | 0x7ff8_0000_0000_0000 | payload
    } else {
        f64::from(v).to_bits()
    }
}

fn narrow(bits: u64) -> u32 {
    let v = f64::from_bits(bits);
    if v.is_nan() {
        let sign = (bits >> 32) as u32 & 0x8000_0000;
        let payload = ((bits & 0x000f_ffff_ffff_ffff) >> 29) as u32;
        sign | 0x7fc0_0000 | payload
    } else {
        // The interpreter models the usual round-to-nearest-even mode here;
        // it does not track FPCR controls or FPSR exception flags.
        (v as f32).to_bits()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pair(low: u64, high: u64) -> u128 {
        u128::from(low) | (u128::from(high) << 64)
    }

    fn singles(low: u32, high: u32) -> u64 {
        u64::from(low) | (u64::from(high) << 32)
    }

    #[test]
    fn vector_fp_convert_observed_fcvtl_widens_both_low_lanes_in_place() {
        let mut cpu = CpuState::new(0, 0);
        cpu.set_q(
            2,
            pair(singles((-1.5f32).to_bits(), 65.25f32.to_bits()), u64::MAX),
        );
        assert_eq!(cpu.vector_fp_convert(0x0e61_7842), Some(())); // FCVTL V2.2D, V2.2S
        assert_eq!(cpu.get_q(2), pair((-1.5f64).to_bits(), 65.25f64.to_bits()));
    }

    #[test]
    fn vector_fp_convert_fcvtl2_uses_the_upper_half_preserving_sign_and_nan_payload() {
        let mut cpu = CpuState::new(0, 0);
        cpu.set_q(1, pair(u64::MAX, singles((-0.0f32).to_bits(), 0xff81_2345)));
        assert_eq!(cpu.vector_fp_convert(0x4e61_7821), Some(())); // FCVTL2 V1.2D, V1.4S
        assert_eq!(
            cpu.get_q(1),
            pair((-0.0f64).to_bits(), 0xfff8_2468_a000_0000)
        );
    }

    #[test]
    fn vector_fp_convert_fcvtn_rounds_ties_to_even_and_clears_the_upper_half() {
        let mut cpu = CpuState::new(0, 0);
        let halfway = 1.0f64 + 2.0f64.powi(-24);
        cpu.set_q(1, pair(halfway.to_bits(), (-0.0f64).to_bits()));
        cpu.set_q(0, u128::MAX);
        assert_eq!(cpu.vector_fp_convert(0x0e61_6820), Some(())); // FCVTN V0.2S, V1.2D
        assert_eq!(
            cpu.get_q(0),
            pair(singles(1.0f32.to_bits(), (-0.0f32).to_bits()), 0)
        );
    }

    #[test]
    fn vector_fp_convert_fcvtn2_preserves_low_half_even_when_the_register_aliases() {
        let mut cpu = CpuState::new(0, 0);
        let low = 1.5f64.to_bits();
        cpu.set_q(2, pair(low, 0xfff1_2345_0000_0000));
        assert_eq!(cpu.vector_fp_convert(0x4e61_6842), Some(())); // FCVTN2 V2.4S, V2.2D
        assert_eq!(
            cpu.get_q(2),
            pair(low, singles(1.5f32.to_bits(), 0xffc9_1a28))
        );
    }

    #[test]
    fn half_conversions_cover_subnormals_aliases_and_rounding() {
        for h in 0..=u16::MAX {
            let quiet = if h & 0x7fff > 0x7c00 { h | 0x200 } else { h };
            assert_eq!(super::narrow_half(super::widen_half(h)), quiet);
        }
        assert_eq!(
            super::narrow_half((1.0f32 + 1.0 / 2048.0).to_bits()),
            0x3c00
        );
        assert_eq!(
            super::narrow_half((1.0f32 + 3.0 / 2048.0).to_bits()),
            0x3c02
        );
        let mut cpu = CpuState::new(0, 0);
        cpu.set_q(0, 0x8000_7c00_bc00_0001);
        assert_eq!(cpu.vector_fp_convert(0x0e21_7800), Some(()));
        assert_eq!(cpu.get_q(0), 0x80000000_7f800000_bf800000_33800000);
        assert_eq!(cpu.vector_fp_convert(0x4e21_6800), Some(()));
        assert_eq!(cpu.get_q(0), 0x80007c00_bc000001_bf800000_33800000);
        assert_eq!(cpu.vector_fp_convert(0x4e21_7800), Some(()));
        assert_eq!(cpu.get_q(0), 0x80000000_7f800000_bf800000_33800000);
    }

    #[test]
    fn vector_fp_convert_declines_round_to_odd_and_adjacent_encodings() {
        let mut cpu = CpuState::new(0, 0);
        cpu.set_q(2, u128::MAX);
        for w in [
            0x2e61_6842, // FCVTXN, round-to-odd, not FCVTN.
            0x0e61_7442, // Adjacent encoding.
        ] {
            assert_eq!(cpu.vector_fp_convert(w), None, "{w:#010x}");
            assert_eq!(cpu.get_q(2), u128::MAX);
        }
    }
}
