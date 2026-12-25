//! Exact opt-in acceleration of a compiler-generated inline bitset equality leaf.
//! This matches instructions at any PC, not an app identity or cached result.
//! Unequal sizes and equal <=128-bit inline storage are the only admitted paths.
//! No guest memory changes; all checks finish before architectural state changes.
use super::CpuState;
use crate::GuestMemory;

pub(super) const FIRST_WORD: u32 = 0xf940_1008;
pub(super) const SPAN: u64 = 196;
const WORDS: [u32; 49] = [
    FIRST_WORD, 0xf9401029, 0xeb09011f, 0x54000561, 0xf102011f, 0x54000248, 0xd280000a, 0x5280002b,
    0x52800028, 0xaa0b03e9, 0x36000108, 0x8b0a0c08, 0xf9400508, 0x8b0a0c2a, 0xf940054a, 0xeb0a011f,
    0x1a9f17e8, 0x14000002, 0x52800008, 0x5280000b, 0x5280002a, 0x3707fe89, 0x14000019, 0xd346fd0b,
    0xf240151f, 0x1a9f07ec, 0x9a8b0568, 0xf9400409, 0xf940042a, 0xf940012d, 0xf940014e, 0xeb0e01bf,
    0x540001c1, 0x8b0c016b, 0x5280002d, 0xaa0d03ec, 0xeb0d017f, 0x540000c0, 0xf86c792e, 0xf86c794f,
    0x9100058d, 0xeb0f01df, 0x54ffff20, 0xeb08019f, 0x1a9f37e8, 0x14000002, 0x52800008, 0xaa0803e0,
    0xd65f03c0,
];
const CODE: [u8; SPAN as usize] = {
    let mut bytes = [0; SPAN as usize];
    let mut i = 0;
    while i < WORDS.len() {
        let word = WORDS[i].to_le_bytes();
        let mut j = 0;
        while j < 4 {
            bytes[4 * i + j] = word[j];
            j += 1;
        }
        i += 1;
    }
    bytes
};

pub(super) fn matches(pc: u64, memory: &GuestMemory) -> bool {
    memory.page_slice(pc, SPAN as usize) == Some(CODE.as_slice())
}

pub(super) fn run(cpu: &mut CpuState, memory: &GuestMemory, budget: u32) -> Option<u32> {
    if budget < 7 || cpu.x[30] == 0 {
        return None;
    }
    let a = cpu.x[0];
    let b = cpu.x[1];
    let len_a = memory.read_u64(a.wrapping_add(32)).ok()?;
    let len_b = memory.read_u64(b.wrapping_add(32)).ok()?;
    let (result, x9, lhs, rhs, charge) = if len_a != len_b {
        (0, len_b, len_a, len_b, 7)
    } else {
        if len_a > 128 || budget < 30 {
            return None;
        }
        // Both words are compared even for a shorter declared bit count;
        // exactly preserve the original inline storage comparison, not a
        // logical bitset equality with unused bits masked out.
        let lo_a = memory.read_u64(a.wrapping_add(8)).ok()?;
        let lo_b = memory.read_u64(b.wrapping_add(8)).ok()?;
        if lo_a != lo_b {
            (0, 0, lo_a, lo_b, 30)
        } else {
            if budget < 36 {
                return None;
            }
            let hi_a = memory.read_u64(a.wrapping_add(16)).ok()?;
            let hi_b = memory.read_u64(b.wrapping_add(16)).ok()?;
            (u64::from(hi_a == hi_b), 0, hi_a, hi_b, 36)
        }
    };
    cpu.x[0] = result;
    cpu.x[8] = result;
    cpu.x[9] = x9;
    if len_a == len_b {
        cpu.x[10] = 1;
        cpu.x[11] = 0;
    }
    cpu.set_flags_sub(lhs, rhs, lhs.wrapping_sub(rhs), 64);
    cpu.pc = cpu.x[30];
    Some(charge)
}

// A verified inner search of two 40-byte compact-bitset records. The BL's
// relocation is decoded, not matched by absolute address, then independently
// checked against the exact comparison leaf. We stop before the caller's
// outer loop, result branch and epilogue, so there are no synthetic stack stores.
pub(super) const INNER_FIRST_WORD: u32 = 0xf9400268;
pub(super) const INNER_SPAN: u64 = 40;
const INNER_WORDS: [u32; 10] = [
    INNER_FIRST_WORD,
    0x9b1822c0,
    0xf9401688,
    0x8b190101,
    0x94000000,
    0x370000a0,
    0x9100a339,
    0xf100075a,
    0x54ffff01,
    0x17fffff1,
];
pub(super) fn inner_target(pc: u64, memory: &GuestMemory) -> Option<u64> {
    let code = memory.page_slice(pc, INNER_SPAN as usize)?;
    let mut bl = 0;
    for (i, word) in code.chunks_exact(4).enumerate() {
        let w = u32::from_le_bytes(word.try_into().ok()?);
        if i == 4 {
            if w & 0xfc000000 != INNER_WORDS[i] {
                return None;
            }
            bl = w;
        } else if w != INNER_WORDS[i] {
            return None;
        }
    }
    let off = (((bl & 0x03ff_ffff) << 6) as i32 >> 4) as i64;
    let target = pc.checked_add(16)?.checked_add_signed(off)?;
    let end = pc.checked_add(INNER_SPAN)?;
    if target < end && pc < target.checked_add(SPAN)? {
        return None;
    }
    matches(target, memory).then_some(target)
}

// The large-bitset branch of the exact 49-word leaf, only for the verified
// search. All reads and budget checks precede any state mutation; a late fault
// falls back to scalar at the original call boundary. No logical masking is
// done: the guest compares all words including the final unused bits.
fn run_heap(cpu: &mut CpuState, memory: &GuestMemory, budget: u32) -> Option<u32> {
    let (a, b) = (cpu.x[0], cpu.x[1]);
    let len = memory.read_u64(a.checked_add(32)?).ok()?;
    if len <= 128 || len != memory.read_u64(b.checked_add(32)?).ok()? || budget < 19 {
        return None;
    }
    let extra = u64::from(len & 63 != 0);
    let floor = len >> 6;
    let n = floor.checked_add(extra)?;
    if n > 4096 {
        return None;
    }
    let pa = memory.read_u64(a.checked_add(8)?).ok()?;
    let pb = memory.read_u64(b.checked_add(8)?).ok()?;
    let read = |p: u64, i: u64| memory.read_u64(p.checked_add(i.checked_mul(8)?)?).ok();
    let first_a = read(pa, 0)?;
    let first_b = read(pb, 0)?;
    if first_a != first_b {
        cpu.x[0] = 0;
        cpu.x[8] = 0;
        cpu.x[9] = pa;
        cpu.x[10] = pb;
        cpu.x[11] = floor;
        cpu.x[12] = extra;
        cpu.x[13] = first_a;
        cpu.x[14] = first_b;
        cpu.set_flags_sub(first_a, first_b, first_a.wrapping_sub(first_b), 64);
        cpu.pc = cpu.x[30];
        return Some(19);
    }
    let mut i = 1u64;
    let (mut va, mut vb) = (0, 0);
    while i < n {
        // If this iteration mismatches, the full branch retires 23+8*i;
        // enough budget for a successful scan is checked below.
        if 23 + 8 * i > u64::from(budget) {
            return None;
        }
        va = read(pa, i)?;
        vb = read(pb, i)?;
        if va != vb {
            break;
        }
        i += 1;
    }
    let equal = i == n;
    let charged = if equal { 26 + 8 * (n - 1) } else { 23 + 8 * i };
    if charged > u64::from(budget) {
        return None;
    }
    cpu.x[0] = u64::from(equal);
    cpu.x[8] = u64::from(equal);
    cpu.x[9] = pa;
    cpu.x[10] = pb;
    cpu.x[11] = n;
    cpu.x[12] = i;
    cpu.x[13] = if equal { n } else { i + 1 };
    cpu.x[14] = va;
    cpu.x[15] = vb;
    cpu.set_flags_sub(i, n, i.wrapping_sub(n), 64);
    cpu.pc = cpu.x[30];
    Some(charged as u32)
}

pub(super) fn run_inner(cpu: &mut CpuState, memory: &GuestMemory, target: u64, budget: u32) -> u32 {
    let pc = cpu.pc;
    if cpu.x[24] != 40 || cpu.x[26] == 0 {
        return 0;
    }
    let mut scratch = cpu.clone();
    let mut charged = 0;
    while budget - charged >= 16 {
        // Destination arithmetic is checked; the interpreter remains the
        // fallback on overflow or a partially mapped or unsupported input.
        let Some(base_a) = memory.read_u64(scratch.x[19]).ok() else {
            break;
        };
        let Some(base_b) = scratch.x[20]
            .checked_add(0x28)
            .and_then(|p| memory.read_u64(p).ok())
        else {
            break;
        };
        let Some(a) = scratch.x[22]
            .checked_mul(40)
            .and_then(|n| base_a.checked_add(n))
        else {
            break;
        };
        let Some(b) = base_b.checked_add(scratch.x[25]) else {
            break;
        };
        let Some(next_off) = scratch.x[25].checked_add(40) else {
            break;
        };
        // Only state below is changed before attempting the checked leaf.
        let previous = [
            scratch.x[0],
            scratch.x[1],
            scratch.x[8],
            scratch.x[30],
            scratch.pc,
        ];
        scratch.x[0] = a;
        scratch.x[1] = b;
        scratch.x[8] = base_b;
        scratch.x[30] = pc + 20;
        scratch.pc = target;
        // Reserve all nine caller instructions even if a hit uses only six.
        let leaf_budget = budget - charged - 9;
        let result = run(&mut scratch, memory, leaf_budget)
            .or_else(|| run_heap(&mut scratch, memory, leaf_budget));
        let Some(n) = result else {
            scratch.x[0] = previous[0];
            scratch.x[1] = previous[1];
            scratch.x[8] = previous[2];
            scratch.x[30] = previous[3];
            scratch.pc = previous[4];
            break;
        };
        if scratch.x[0] & 1 != 0 {
            charged += n + 6;
            scratch.pc = pc + 40;
            break;
        }
        charged += n + 9;
        scratch.x[25] = next_off;
        let before = scratch.x[26];
        let after = before.wrapping_sub(1);
        scratch.x[26] = after;
        scratch.set_flags_sub(before, 1, after, 64);
        if after == 0 {
            scratch.pc = pc + 36;
            break;
        }
        scratch.pc = pc;
    }
    if charged != 0 {
        *cpu = scratch;
    }
    charged
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cpu::EXIT_SENTINEL;
    use crate::{Machine, StubRegistry};
    const PC: u64 = 0x1240;
    const A: u64 = 0x3000;
    const B: u64 = 0x3040;
    fn fixture(enabled: bool, a: [u64; 3], b: [u64; 3]) -> Machine {
        let mut mem = GuestMemory::new();
        mem.map_region(0x1000, 4096);
        mem.map_region(0x3000, 4096);
        mem.write_bytes(PC, &CODE).unwrap();
        for (addr, values) in [(A, a), (B, b)] {
            for (off, value) in [32, 8, 16].into_iter().zip(values) {
                mem.write_u64(addr + off, value).unwrap();
            }
        }
        let mut cpu = CpuState::new(PC, 0x5000);
        for i in 0..31 {
            cpu.x[i] = 0xeecf_1234_5678_0000 + i as u64;
        }
        for i in 0..32 {
            cpu.fp[i] = i as u64 + 0xace;
            cpu.fp_hi[i] = !(i as u64);
        }
        cpu.x[0] = A;
        cpu.x[1] = B;
        cpu.x[30] = EXIT_SENTINEL;
        cpu.n = true;
        cpu.z = true;
        cpu.c = false;
        cpu.v = true;
        let mut m = Machine::new(cpu, mem, StubRegistry::new(), vec![]);
        m.fast_instruction_slice = true;
        m.fast_worker_slice = true;
        m.fast_inline_bitset_compare = enabled;
        m.fast_audio_dsp = false;
        m.fast_gc_scan = false;
        m.fast_bit_reverse = false;
        m.decoded_blocks = None;
        m.leaf_mask = None;
        m.memory.reservation = Some((A, 8));
        m
    }
    fn compare(a: &mut Machine, b: &mut Machine, budget: u32, worker: bool) {
        let go = |m: &mut Machine| {
            if worker {
                m.try_unobserved_core::<true>(budget)
            } else {
                m.try_unobserved_core::<false>(budget)
            }
        };
        assert_eq!(go(a), go(b));
        assert_eq!(format!("{:?}", a.cpu), format!("{:?}", b.cpu));
        assert_eq!(a.steps, b.steps);
        assert_eq!(a.memory.reservation, b.memory.reservation);
        assert_eq!(a.memory.read_bytes(A, 128), b.memory.read_bytes(A, 128));
    }
    const INNER: u64 = 0x1400;
    fn inner_fixture(enabled: bool, heap: bool, hit: bool, fault: bool) -> Machine {
        let mut m = fixture(enabled, [64, 1, 2], [64, 1, 2]);
        let branch = ((PC as i64 - (INNER + 16) as i64) / 4) as u32 & 0x03ff_ffff;
        for (i, w) in INNER_WORDS.into_iter().enumerate() {
            m.memory
                .write_u32(INNER + i as u64 * 4, if i == 4 { w | branch } else { w })
                .unwrap();
        }
        let a = 0x3000;
        let b = 0x3100;
        m.memory.write_u64(0x3300, a).unwrap();
        m.memory.write_u64(0x3340 + 0x28, b).unwrap();
        let n = if heap { 129 } else { 64 };
        m.memory.write_u64(a + 32, n).unwrap();
        if heap {
            m.memory.write_u64(a + 8, 0x3600).unwrap();
            for i in 0..3 {
                m.memory.write_u64(0x3600 + 8 * i, 10 + i).unwrap();
            }
        } else {
            m.memory.write_u64(a + 8, 10).unwrap();
            m.memory.write_u64(a + 16, 20).unwrap();
        }
        for i in 0..3 {
            let rec = b + i * 40;
            m.memory.write_u64(rec + 32, n).unwrap();
            if heap {
                let ptr = 0x3660 + i * 0x20;
                m.memory
                    .write_u64(rec + 8, if fault && i == 1 { 0x9000 } else { ptr })
                    .unwrap();
                for j in 0..3 {
                    m.memory
                        .write_u64(ptr + j * 8, 10 + j + u64::from(!(hit && i == 2) && i == j))
                        .unwrap();
                }
            } else {
                m.memory
                    .write_u64(rec + 8, if hit && i == 2 { 10 } else { 11 })
                    .unwrap();
                m.memory.write_u64(rec + 16, 20).unwrap();
            }
        }
        m.cpu.pc = INNER;
        m.cpu.x[19] = 0x3300;
        m.cpu.x[20] = 0x3340;
        m.cpu.x[22] = 0;
        m.cpu.x[24] = 40;
        m.cpu.x[25] = 0;
        m.cpu.x[26] = 3;
        m
    }
    #[test]
    fn nested_search_matches_scalar_budget_cuts_heap_and_inline() {
        for (heap, hit, fault) in [
            (false, false, false),
            (false, true, false),
            (true, false, false),
            (true, true, false),
            (true, false, true),
        ] {
            // Avoid executing beyond the real inner fragment's exit in these synthetic tests.
            let full = if heap {
                if fault {
                    56
                } else if hit {
                    123
                } else {
                    134
                }
            } else if hit {
                120
            } else {
                117
            };
            // The scalar reference governs even partial budget cuts and memory faults.
            for budget in 0..=full {
                for worker in [false, true] {
                    let (mut a, mut b) = (
                        inner_fixture(false, heap, hit, fault),
                        inner_fixture(true, heap, hit, fault),
                    );
                    compare(&mut a, &mut b, budget, worker);
                }
            }
        }
        let mut m = inner_fixture(true, true, true, false);
        assert_eq!(inner_target(INNER, &m.memory), Some(PC));
        assert!(run_inner(&mut m.cpu, &m.memory, PC, 200) > 0);
        assert_eq!(m.cpu.pc, INNER + 40);
        assert_eq!(m.cpu.x[0], 1);
        assert_eq!(m.cpu.x[25], 80);
        let mut m = inner_fixture(true, false, false, false);
        m.memory.write_u32(INNER + 4, 0xd503201f).unwrap();
        assert!(inner_target(INNER, &m.memory).is_none());
    }

    #[test]
    fn exact_inline_bitset_compare_all_paths_budget_cuts_and_unsigned_flags() {
        for (args_a, args_b, charge) in [
            ([0, 0, 0], [1, 0, 0], 7),
            ([128, 1, 4], [128, 2, 4], 30),
            ([64, 1, 0], [64, 1, u64::MAX], 36),
            ([0, 1, 2], [0, 1, 2], 36),
            ([128, u64::MAX, 1], [128, 0, 2], 30),
            ([u64::MAX, 0, 0], [0, 0, 0], 7),
            ([128, 1, 0x8000000000000000], [128, 1, 1], 36),
        ] {
            for budget in 0..=40 {
                for worker in [false, true] {
                    let (mut a, mut b) = (
                        fixture(false, args_a, args_b),
                        fixture(true, args_a, args_b),
                    );
                    compare(&mut a, &mut b, budget, worker);
                    assert_eq!(
                        b.inline_bitset_steps,
                        if budget >= charge { charge.into() } else { 0 }
                    );
                }
            }
        }
    }
    #[test]
    fn checked_inline_compare_declines_mismatched_code_and_faults() {
        let args = [64, 0x1234, 0x5678];
        for case in 0..4 {
            let (mut a, mut b) = (fixture(false, args, args), fixture(true, args, args));
            for m in [&mut a, &mut b] {
                match case {
                    0 => m.cpu.x[1] = 0x9000,
                    1 => m.memory.write_u32(PC + 47 * 4, 0xaa0903e0).unwrap(), // changed result register
                    2 => m.cpu.x[30] = 0,
                    _ => m.stub_range = PC + 4..=PC + 4,
                }
            }
            compare(&mut a, &mut b, 40, false);
            assert_eq!(b.inline_bitset_steps, 0);
        }
        // Bigger, heap-backed lengths remain in scalar code even on valid shape.
        let mut m = fixture(true, [129, 0, 0], [129, 0, 0]);
        assert!(run(&mut m.cpu, &m.memory, 40).is_none());
    }
    #[test]
    fn inline_bitset_special_hooks_and_late_read_faults_remain_scalar() {
        let values = [64, 0x1234, 0x5678];
        for worker in [false, true] {
            let (mut a, mut b) = (
                fixture(false, values, values),
                fixture(true, values, values),
            );
            for m in [&mut a, &mut b] {
                m.native_branch_observer = Some((
                    vec![(PC + 48 * 4, 0xd65f03c0, EXIT_SENTINEL)],
                    Box::new(|_, _, mem| {
                        mem.write_u64(A + 0x100, 0xace).unwrap();
                    }),
                ));
            }
            compare(&mut a, &mut b, 40, worker);
            assert_eq!(b.inline_bitset_steps, 0);
            assert_eq!(b.memory.read_u64(A + 0x100).unwrap(), 0xace);
            // Low word succeeds, high word faults. Maintain exact partial state.
            let (mut a, mut b) = (
                fixture(false, values, values),
                fixture(true, values, values),
            );
            for m in [&mut a, &mut b] {
                m.memory.map_region(0x7008, 8);
                m.memory.map_region(0x7020, 8);
                m.memory.write_u64(0x7008, 0x1234).unwrap();
                m.memory.write_u64(0x7020, 64).unwrap();
                m.cpu.x[0] = 0x7000;
            }
            compare(&mut a, &mut b, 40, worker);
            assert_eq!(b.inline_bitset_steps, 0);
        }
        // Bounded endpoint telemetry measures actual charge, not estimates.
        let mut m = fixture(true, values, values);
        m.begin_callback_pc_bins();
        assert_eq!(m.try_unobserved_core::<false>(40).unwrap(), 36);
        let report = m
            .finish_callback_pc_bins(std::time::Duration::from_secs(2))
            .unwrap();
        assert!(report.contains("inline_bitset_calls=1 inline_bitset_steps=36"));
    }

    #[test]
    #[ignore = "isolated synthetic leaf throughput comparison, not whole-game benchmark"]
    fn inline_bitset_bench() {
        use std::{hint::black_box, time::Instant};
        for (name, left, right) in [
            ("length_mismatch", [64, 1, 2], [65, 1, 2]),
            ("word_mismatch", [64, 1, 2], [64, 2, 2]),
            ("equal", [128, 1, 2], [128, 1, 2]),
        ] {
            let mut a = fixture(false, left, right);
            let mut b = fixture(true, left, right);
            let mut ratios = vec![];
            let iterations = 100_000u32;
            let run = |m: &mut Machine| {
                let begin = m.steps;
                let t = Instant::now();
                for _ in 0..iterations {
                    m.cpu.pc = PC;
                    m.cpu.x[0] = black_box(A);
                    m.cpu.x[1] = black_box(B);
                    black_box(m.try_unobserved_core::<false>(40)).unwrap();
                }
                (t.elapsed().as_secs_f64(), m.steps - begin)
            };
            for i in 0..9 {
                let (x, y) = if i % 2 == 0 {
                    (run(&mut a), run(&mut b))
                } else {
                    let y = run(&mut b);
                    (run(&mut a), y)
                };
                assert_eq!(x.1, y.1);
                assert_eq!(format!("{:?}", a.cpu), format!("{:?}", b.cpu));
                if i > 0 {
                    ratios.push(x.0 / y.0);
                }
            }
            ratios.sort_by(f64::total_cmp);
            println!(
                "inline_bitset={name} median_speedup={:.3} admitted_calls={} charged_steps={}",
                (ratios[3] + ratios[4]) / 2.,
                b.inline_bitset_calls,
                b.inline_bitset_steps
            );
        }
    }
}
