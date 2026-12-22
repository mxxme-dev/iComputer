use super::CpuState;

impl CpuState {
    pub(super) fn extra_vector_op(&mut self, w: u32) -> bool {
        let op = w & 0xffe0_fc00;
        let unary = w & 0xffff_fc00;
        let x = self.get_q(((w >> 5) & 31) as usize);
        let y = self.get_q(((w >> 16) & 31) as usize);
        let mut result = 0u128;
        // Pairwise [SU]MIN/MAX, for B/H/S elements.
        let kind = w & 0x9f20_f400;
        if kind == 0x0e20_a400 && (w >> 22) & 3 != 3 {
            let width = 8u32 << ((w >> 22) & 3);
            let count = (64 << ((w >> 30) & 1)) / width;
            let mask = (1u128 << width) - 1;
            let bias = if w & (1 << 29) == 0 {
                1u128 << (width - 1)
            } else {
                0
            };
            let lane = |v: u128, i: u32| ((v >> (i * width)) & mask) ^ bias;
            for i in 0..count {
                let source = if i < count / 2 { x } else { y };
                let j = (i * 2) % count;
                let (a, b) = (lane(source, j), lane(source, j + 1));
                let selected = if w & (1 << 11) != 0 {
                    a.min(b)
                } else {
                    a.max(b)
                };
                result |= (selected ^ bias) << (i * width);
            }
        } else if matches!(unary, 0x4ee1_b800 | 0x6ee1_b800) {
            // FCVTZS / FCVTZU .2D, saturating with NaN converted to zero.
            for shift in [0, 64] {
                let n = f64::from_bits((x >> shift) as u64);
                let value = if unary == 0x6ee1_b800 {
                    n as u64
                } else {
                    n as i64 as u64
                };
                result |= u128::from(value) << shift;
            }
        } else {
            for i in 0..4 {
                let a = (x >> (32 * i)) as u32;
                let b = (y >> (32 * i)) as u32;
                let v = match op {
                    0x2e60_c000 => {
                        ((x >> (16 * i)) as u16 as u32) * ((y >> (16 * i)) as u16 as u32)
                    } // UMULL
                    0x0e60_4000 => {
                        // ADDHN
                        result |= u128::from(a.wrapping_add(b) >> 16) << (16 * i);
                        continue;
                    }
                    0x4ea0_8c00 => {
                        if a & b != 0 {
                            u32::MAX
                        } else {
                            0
                        }
                    } // CMTST
                    _ if unary == 0x4ea0_b800 => (a as i32).wrapping_abs() as u32, // ABS
                    _ if unary == 0x2e21_9800 && i < 2 => {
                        self.fp_environment.round_to_integral(a.into(), false, true) as u32
                    } // FRINTX
                    _ if i == 2 => break,
                    _ => return false,
                };
                result |= u128::from(v) << (32 * i);
            }
        }
        self.set_q((w & 31) as usize, result);
        true
    }
}

#[test]
fn fcvtzu_pair_saturates_both_lanes_in_place() {
    let mut cpu = CpuState::new(0, 0);
    for (a, b, lo, hi) in [(12.75, -1., 12, 0), (f64::NAN, f64::INFINITY, 0, u64::MAX)] {
        cpu.set_q(0, u128::from(a.to_bits()) | (u128::from(b.to_bits()) << 64));
        assert!(cpu.extra_vector_op(0x6ee1_b800));
        assert_eq!(cpu.get_q(0), u128::from(lo as u64) | (u128::from(hi) << 64));
    }
}

#[test]
fn pairwise_min_max_uses_both_sources_and_clears_upper_half() {
    let mut cpu = CpuState::new(0, 0);
    cpu.set_q(1, (4u128 << 32) | 0xffff_ffff);
    cpu.set_q(2, (9u128 << 32) | 2);
    assert!(cpu.extra_vector_op(0x0ea2_ac22));
    assert_eq!(cpu.get_q(2), (2u128 << 32) | 0xffff_ffff);
    assert!(cpu.extra_vector_op(0x0ea2_a420));
    assert_eq!(cpu.get_q(0), (2u128 << 32) | 4);
    assert_eq!(cpu.vector_minmax(0x2ea2_6c20), Some(()));
    assert_eq!(cpu.get_q(0), (2u128 << 32) | 0xffff_ffff);
}
