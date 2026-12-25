//! AdvSIMD cross-vector extrema and widening integer sums.
use super::CpuState;

impl CpuState {
    #[inline]
    pub(super) fn vector_reduce(&mut self, w: u32) -> Option<()> {
        // SADDLV/UADDLV widen each lane before summing into a scalar.
        if w & 0x9f3f_fc00 == 0x0e30_3800 {
            let q = (w >> 30) & 1;
            let size = (w >> 22) & 3;
            if size == 3 || (size == 2 && q == 0) {
                return None;
            }
            let bits = 8 << size;
            let width = 64 << q;
            let mask = (1u128 << bits) - 1;
            let signed = w & (1 << 29) == 0;
            let data = self.get_q(((w >> 5) & 31) as usize);
            let mut sum = 0i128;
            for shift in (0..width).step_by(bits) {
                let lane = (data >> shift) & mask;
                sum += if signed && lane & (1 << (bits - 1)) != 0 {
                    lane as i128 - (1i128 << bits)
                } else {
                    lane as i128
                };
            }
            self.set_q(
                (w & 31) as usize,
                (sum as u128) & ((1u128 << (2 * bits)) - 1),
            );
            return Some(());
        }
        // SMAXV/SMINV and UMAXV/UMINV share one encoding class. U selects
        // unsigned ordering and the low opcode bit selects minimum.
        if w & 0x9f3e_fc00 != 0x0e30_a800 {
            return None;
        }
        let q = (w >> 30) & 1;
        let size = (w >> 22) & 3;
        if size == 3 || (size == 2 && q == 0) {
            return None;
        }
        let bits = 8 << size;
        let width = 64 << q;
        let mask = (1u128 << bits) - 1;
        let minimum = w & (1 << 16) != 0;
        // Flipping the element sign bit maps signed to unsigned order; keep
        // the original bits in the result rather than the comparison key.
        let bias = if w & (1 << 29) == 0 {
            1u128 << (bits - 1)
        } else {
            0
        };
        let data = self.get_q(((w >> 5) & 31) as usize);
        let mut extreme = data & mask;
        for shift in (bits..width).step_by(bits) {
            let lane = (data >> shift) & mask;
            let order = (lane ^ bias).cmp(&(extreme ^ bias));
            if (minimum && order.is_lt()) || (!minimum && order.is_gt()) {
                extreme = lane;
            }
        }
        // A scalar SIMD write clears every bit outside the result lane.
        self.set_q((w & 31) as usize, extreme);
        Some(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exact_guest_umaxv_uses_unsigned_halfwords_and_clears_the_scalar_destination() {
        let mut cpu = CpuState::default();
        cpu.set_q(0, 0xffff_ffff_ffff_ffff_8000_ff80_007f_0003);
        // UMAXV H0, V0.4H ignores the inaccessible upper half despite aliasing.
        assert_eq!(cpu.vector_reduce(0x2e70_a800), Some(()));
        assert_eq!(cpu.get_q(0), 0xff80);
    }

    #[test]
    fn umaxv_byte_returns_an_unsigned_maximum_from_its_selected_half() {
        let mut cpu = CpuState::default();
        cpu.set_q(7, 0xffff_ffff_ffff_ffff_1200_7f80_4200_f000);
        // UMAXV B7, V7.8B.
        assert_eq!(cpu.vector_reduce(0x2e30_a8e7), Some(()));
        assert_eq!(cpu.get_q(7), 0xf0);
        cpu.set_q(7, 0x7f01_ffff_ffff_ffff_1200_7f80_4200_f000);
        // UMAXV B7, V7.16B includes the high half.
        assert_eq!(cpu.vector_reduce(0x6e30_a8e7), Some(()));
        assert_eq!(cpu.get_q(7), 0xff);
    }

    #[test]
    fn signed_and_unsigned_extrema_respect_the_lane_sign_bit() {
        let mut cpu = CpuState::default();
        cpu.set_q(0, 0xffff_ffce_ffff_fff7_ffff_fffd_ffff_ff9c);
        // SMAXV S0, V0.4S, all lanes negative: -3 is the maximum.
        assert_eq!(cpu.vector_reduce(0x4eb0_a800), Some(()));
        assert_eq!(cpu.get_q(0), 0xffff_fffd);

        cpu.set_q(1, 0x7ffe_0001_ffff_0000_0001_8000_ffff_0002);
        // SMINV H0, V1.8H.
        assert_eq!(cpu.vector_reduce(0x4e71_a820), Some(()));
        assert_eq!(cpu.get_q(0), 0x8000);

        cpu.set_q(1, 0x7fff_ffff_8000_0000_8000_0001_ffff_ffff);
        // UMINV S0, V1.4S.
        assert_eq!(cpu.vector_reduce(0x6eb1_a820), Some(()));
        assert_eq!(cpu.get_q(0), 0x7fff_ffff);
    }

    #[test]
    fn widening_sum_sign_extends_each_lane_and_zeroes_high_bits() {
        let mut cpu = CpuState::default();
        cpu.set_q(0, 0xffff_8000_ffff_0001_0002_0003_0004_0005);
        // SADDLV S0,V0.8H from the real guest, including an aliased source.
        assert_eq!(cpu.vector_reduce(0x4e70_3800), Some(()));
        assert_eq!(cpu.get_q(0), (-32755i32) as u32 as u128);
        cpu.set_q(1, 0xffff_ffff_ffff_ffff_8080_8080_8080_8080);
        // SADDLV H0,V1.8B ignores high half.
        assert_eq!(cpu.vector_reduce(0x0e30_3820), Some(()));
        assert_eq!(cpu.get_q(0), 0xfc00);
        cpu.set_q(1, u128::MAX);
        assert_eq!(cpu.vector_reduce(0x6eb0_3820), Some(())); // UADDLV D0,V1.4S.
        assert_eq!(cpu.get_q(0), 4 * u32::MAX as u128);
        assert_eq!(cpu.vector_reduce(0x2eb0_3820), None); // Unallocated Q=0, size=2.
        assert_eq!(cpu.vector_reduce(0x4ef0_3820), None); // Unallocated size=3.
    }

    #[test]
    fn rejects_unallocated_widths_and_does_not_claim_pairwise_add() {
        let mut cpu = CpuState::default();
        cpu.set_q(0, u128::MAX);
        assert_eq!(cpu.vector_reduce(0x2eb0_a820), None); // Unallocated UMAXV Q=0, size=2.
        assert_eq!(cpu.vector_reduce(0x6ef0_a820), None); // Unallocated UMAXV size=3.
        assert_eq!(cpu.vector_reduce(0x5ef1_ba94), None); // ADDP D20,V20.2D.
        assert_eq!(cpu.get_q(0), u128::MAX);
    }
}
