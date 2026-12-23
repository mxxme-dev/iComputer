//! Opt-in exact fusions for three conservative pointer-rejection/bitmap loops.
//! Candidate pointers, mark-table updates and every exceptional path remain scalar.
use super::{CpuState, GuestMemory};

const BACK_WORDS: usize = 16;
const BACK_BYTES: usize = BACK_WORDS * 4;
const MASK_WORDS: usize = 4;
const MASK_BYTES: usize = MASK_WORDS * 4;
const FRONT_WORDS: usize = 9;
const FRONT_BYTES: usize = FRONT_WORDS * 4;
const SINGLE_WORDS: usize = 4;
const SINGLE_BYTES: usize = SINGLE_WORDS * 4;

const fn ldr_x(rt: u32, rn: u32, offset: u32) -> u32 {
    0xf940_0000 | ((offset / 8) << 10) | (rn << 5) | rt
}
const fn add_x_imm(rd: u32, rn: u32, offset: u32) -> u32 {
    0x9100_0000 | (offset << 10) | (rn << 5) | rd
}
const fn sub_x_imm(rd: u32, rn: u32, offset: u32) -> u32 {
    0xd100_0000 | (offset << 10) | (rn << 5) | rd
}
const fn cmp_x(rn: u32, rm: u32) -> u32 {
    0xeb00_001f | (rm << 16) | (rn << 5)
}
const fn ccmp_x(rn: u32, rm: u32, cond: u32, flags: u32) -> u32 {
    0xfa40_0000 | (rm << 16) | (cond << 12) | (rn << 5) | flags
}
const fn bcond(cond: u32, displacement: i32) -> u32 {
    0x5400_0000 | ((((displacement / 4) as u32) & 0x7ffff) << 5) | cond
}
const fn b(displacement: i32) -> u32 {
    0x1400_0000 | (((displacement / 4) as u32) & 0x03ff_ffff)
}
const fn cbz_x(rt: u32, displacement: i32) -> u32 {
    0xb400_0000 | ((((displacement / 4) as u32) & 0x7ffff) << 5) | rt
}
const fn tbz_x(rt: u32, bit: u32, displacement: i32) -> u32 {
    0x3600_0000
        | ((bit & 32) << 26)
        | ((bit & 31) << 19)
        | ((((displacement / 4) as u32) & 0x3fff) << 5)
        | rt
}
const fn lsl_x1(rd: u32, rn: u32) -> u32 {
    // Alias UBFM Xd,Xn,#63,#62.
    0xd340_0000 | (63 << 16) | (62 << 10) | (rn << 5) | rd
}
const fn prfum_stream(rn: u32, displacement: i32) -> u32 {
    0xf880_0000 | (((displacement as u32) & 0x1ff) << 12) | (rn << 5) | 1
}
const fn prfm_stream(rn: u32) -> u32 {
    0xf980_0000 | (rn << 5) | 1
}
const fn mov_x(rd: u32, rn: u32) -> u32 {
    0xaa00_03e0 | (rn << 16) | rd
}
const fn ldr_x_post(rt: u32, rn: u32, offset: u32) -> u32 {
    0xf840_0400 | (offset << 12) | (rn << 5) | rt
}

pub(super) const BACK_FIRST: u32 = prfum_stream(19, -112);
pub(super) const MASK_FIRST: u32 = lsl_x1(19, 19);
pub(super) const FRONT_FIRST: u32 = add_x_imm(21, 21, 8);
pub(super) const SINGLE_FIRST: u32 = ldr_x(22, 21, 0);

pub(super) const fn back_words() -> [u32; BACK_WORDS] {
    [
        BACK_FIRST,
        ldr_x(22, 19, 16),
        add_x_imm(8, 19, 8),
        cmp_x(22, 25),
        ccmp_x(22, 24, 2, 2),
        bcond(3, 0x1d0),
        cmp_x(21, 8),
        bcond(8, -200),
        ldr_x(22, 8, 0),
        cmp_x(22, 25),
        ccmp_x(22, 24, 2, 2),
        bcond(3, 0x1bc),
        cmp_x(21, 19),
        sub_x_imm(19, 19, 16),
        bcond(9, -56),
        b(-232),
    ]
}
pub(super) const fn mask_words() -> [u32; MASK_WORDS] {
    [
        MASK_FIRST,
        add_x_imm(21, 21, 8),
        cbz_x(19, -260),
        tbz_x(19, 63, -12),
    ]
}
pub(super) const fn front_words() -> [u32; FRONT_WORDS] {
    [
        FRONT_FIRST,
        cmp_x(21, 19),
        bcond(8, -200),
        mov_x(8, 21),
        ldr_x_post(23, 8, 128),
        prfm_stream(8),
        cmp_x(23, 25),
        ccmp_x(23, 24, 2, 2),
        bcond(2, -32),
    ]
}
pub(super) const fn single_words() -> [u32; SINGLE_WORDS] {
    [
        SINGLE_FIRST,
        cmp_x(22, 25),
        ccmp_x(22, 24, 2, 2),
        bcond(2, -28),
    ]
}
const fn bytes<const W: usize, const B: usize>(words: [u32; W]) -> [u8; B] {
    let mut out = [0; B];
    let mut i = 0;
    while i < W {
        let w = words[i].to_le_bytes();
        let mut j = 0;
        while j < 4 {
            out[4 * i + j] = w[j];
            j += 1;
        }
        i += 1;
    }
    out
}
const BACK: [u8; BACK_BYTES] = bytes(back_words());
const MASK: [u8; MASK_BYTES] = bytes(mask_words());
const FRONT: [u8; FRONT_BYTES] = bytes(front_words());
const SINGLE: [u8; SINGLE_BYTES] = bytes(single_words());

pub(super) fn span(first: u32) -> Option<usize> {
    match first {
        BACK_FIRST => Some(BACK_BYTES),
        MASK_FIRST => Some(MASK_BYTES),
        FRONT_FIRST => Some(FRONT_BYTES),
        SINGLE_FIRST => Some(SINGLE_BYTES),
        _ => None,
    }
}
pub(super) fn try_scan(first: u32, cpu: &mut CpuState, mem: &GuestMemory, budget: u32) -> u32 {
    match first {
        BACK_FIRST => try_back(cpu, mem, budget),
        MASK_FIRST => try_mask(cpu, mem, budget),
        FRONT_FIRST => try_front(cpu, mem, budget),
        SINGLE_FIRST => try_single(cpu, mem, budget),
        _ => 0,
    }
}

#[inline]
fn candidate(cpu: &CpuState, p: u64) -> bool {
    p >= cpu.x[25] && p < cpu.x[24]
}
#[inline]
fn reject_flags(cpu: &mut CpuState, p: u64) {
    // CMP p,x25; CCMP p,x24,#2,HS: if first fails, set NZCV=0010.
    if p < cpu.x[25] {
        cpu.n = false;
        cpu.z = false;
        cpu.c = true;
        cpu.v = false;
    } else {
        let hi = cpu.x[24];
        cpu.set_flags_sub(p, hi, p.wrapping_sub(hi), 64);
    }
}

/// Backward range scan, two unsigned pointer-range tests per 15 guest
/// instructions on the recurring rejection path. Candidate or boundary
/// exit stays scalar; no speculative read is made past the first candidate.
/// A failed iteration has changed no architectural state.
fn try_back(cpu: &mut CpuState, mem: &GuestMemory, budget: u32) -> u32 {
    if budget < 15 || mem.read_array::<BACK_BYTES>(cpu.pc).ok() != Some(BACK) {
        return 0;
    }
    let mut n = 0;
    for _ in 0..budget / 15 {
        let old = cpu.x[19];
        let first = cpu.x[21];
        let (Some(a), Some(b), Some(next)) =
            (old.checked_add(16), old.checked_add(8), old.checked_sub(16))
        else {
            break;
        };
        let Ok(p0) = mem.read_u64(a) else {
            break;
        };
        if candidate(cpu, p0) || first > b {
            break;
        }
        let Ok(p1) = mem.read_u64(b) else {
            break;
        };
        if candidate(cpu, p1) || first > old {
            break;
        }
        cpu.x[22] = p1;
        cpu.x[8] = b;
        cpu.x[19] = next;
        // Final CMP X21,X19 precedes the non-flag-setting pointer decrement.
        cpu.set_flags_sub(first, old, first.wrapping_sub(old), 64);
        n += 15;
    }
    n
}

/// Bitmask skip: shift left, advance eight bytes, exit on zero or stop
/// at the next set high bit. Only whole guest iterations are collapsed.
fn try_mask(cpu: &mut CpuState, mem: &GuestMemory, budget: u32) -> u32 {
    if budget < 3 || mem.read_array::<MASK_BYTES>(cpu.pc).ok() != Some(MASK) {
        return 0;
    }
    let pc = cpu.pc;
    let initial = cpu.x[19];
    let after = initial << 1;
    if after == 0 {
        cpu.x[19] = 0;
        cpu.x[21] = cpu.x[21].wrapping_add(8);
        cpu.pc = pc.wrapping_sub(0xfc);
        return 3;
    }
    let shifts = 1 + after.leading_zeros();
    let done = shifts.min(budget / 4);
    if done == 0 {
        return 0;
    }
    cpu.x[19] = initial << done;
    cpu.x[21] = cpu.x[21].wrapping_add(u64::from(done) * 8);
    if done == shifts {
        cpu.pc = pc.wrapping_add(16);
    }
    done * 4
}

/// Forward pointer rejection loop; previous pointers and candidate handling
/// are not moved past the real branch boundaries.
fn try_front(cpu: &mut CpuState, mem: &GuestMemory, budget: u32) -> u32 {
    if budget < 9 || mem.read_array::<FRONT_BYTES>(cpu.pc).ok() != Some(FRONT) {
        return 0;
    }
    let mut n = 0;
    for _ in 0..budget / 9 {
        let Some(next) = cpu.x[21].checked_add(8) else {
            break;
        };
        if next > cpu.x[19] {
            break;
        }
        let Ok(p) = mem.read_u64(next) else {
            break;
        };
        if candidate(cpu, p) {
            break;
        }
        cpu.x[21] = next;
        // LDR post-index increments X8 by 128; PRFM is a no-op hint.
        cpu.x[8] = next.wrapping_add(128);
        cpu.x[23] = p;
        reject_flags(cpu, p);
        n += 9;
    }
    n
}

/// Four-instruction range rejection directly after a bitmap bit is found.
fn try_single(cpu: &mut CpuState, mem: &GuestMemory, budget: u32) -> u32 {
    if budget < 4 || mem.read_array::<SINGLE_BYTES>(cpu.pc).ok() != Some(SINGLE) {
        return 0;
    }
    let Ok(p) = mem.read_u64(cpu.x[21]) else {
        return 0;
    };
    if candidate(cpu, p) {
        return 0;
    }
    cpu.x[22] = p;
    reject_flags(cpu, p);
    cpu.pc = cpu.pc.wrapping_sub(16);
    4
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Machine, StubRegistry};

    const PC: u64 = 0x1ff0;
    const DATA: u64 = 0x5000;
    const LOW: u64 = 0x100000;
    const HIGH: u64 = 0x200000;

    fn fixture(first: u32, fast: bool) -> Machine {
        let mut mem = GuestMemory::new();
        mem.map_region(0x1000, 0x3000);
        mem.map_region(DATA, 0x4000);
        let blank: [u8; 4] = 0xd65f_03c0u32.to_le_bytes(); // RET at possible branch exits
        for address in [
            PC - 0xfc,
            PC - 0xac,
            PC - 0xc0,
            PC - 16,
            PC + 16,
            PC + 36,
            PC + 64,
            PC + 0x1e4,
            PC + 0x1e8,
        ] {
            mem.write_bytes(address, &blank).unwrap();
        }
        let code = match first {
            BACK_FIRST => BACK.as_slice(),
            MASK_FIRST => MASK.as_slice(),
            FRONT_FIRST => FRONT.as_slice(),
            SINGLE_FIRST => SINGLE.as_slice(),
            _ => panic!("unsupported fixture"),
        };
        mem.write_bytes(PC, code).unwrap();
        for i in 0..2048 {
            mem.write_u64(DATA + i * 8, if i % 2 == 0 { 0 } else { HIGH + 1 })
                .unwrap();
        }
        let mut c = CpuState::new(PC, 0x3000);
        c.x[19] = DATA + 0x200;
        c.x[21] = DATA;
        c.x[24] = HIGH;
        c.x[25] = LOW;
        c.x[30] = super::super::EXIT_SENTINEL;
        c.n = true;
        c.z = true;
        c.c = false;
        c.v = true;
        c.fp[1] = 0x1234;
        c.fp_hi[3] = 0x7890;
        let mut m = Machine::new(c, mem, StubRegistry::new(), vec![]);
        m.fast_instruction_slice = true;
        m.fast_gc_scan = fast;
        m
    }

    fn eq_state(a: &Machine, b: &Machine) {
        assert_eq!(format!("{:?}", a.cpu), format!("{:?}", b.cpu));
        assert_eq!(a.steps, b.steps);
        assert_eq!(a.memory.reservation, b.memory.reservation);
        for at in [0x1000, DATA] {
            let n = if at == DATA { 0x4000 } else { 0x3000 };
            assert_eq!(a.memory.read_bytes(at, n), b.memory.read_bytes(at, n));
        }
    }

    fn differential(first: u32, budget: u32, setup: impl Fn(&mut Machine)) {
        let (mut a, mut b) = (fixture(first, false), fixture(first, true));
        setup(&mut a);
        setup(&mut b);
        assert_eq!(
            a.try_unobserved_core::<true>(budget),
            b.try_unobserved_core::<true>(budget)
        );
        eq_state(&a, &b);
    }

    #[test]
    fn rejection_scans_match_scalar_at_candidates_bounds_faults_and_budgets() {
        for n in [0, 1, 4, 8, 9, 10, 14, 15, 16, 29, 30, 31, 63, 255, 256] {
            for variant in 0..8 {
                differential(BACK_FIRST, n, |m| match variant {
                    0 => {} // many ordinary rejected candidates
                    1 => {
                        m.memory.write_u64(m.cpu.x[19] + 16, LOW).unwrap();
                    }
                    2 => {
                        m.memory.write_u64(m.cpu.x[19] + 8, HIGH - 1).unwrap();
                    }
                    3 => {
                        m.cpu.x[21] = m.cpu.x[19] + 16;
                    }
                    4 => {
                        m.cpu.x[21] = m.cpu.x[19] + 8;
                    }
                    5 => {
                        m.cpu.x[19] = DATA;
                        m.cpu.x[21] = DATA - 16;
                    } // late second read fault
                    6 => {
                        m.cpu.x[19] = u64::MAX - 7;
                    }
                    _ => {
                        m.cpu.x[24] = LOW;
                        m.cpu.x[25] = HIGH;
                    } // empty/reversed range
                });
                differential(FRONT_FIRST, n, |m| match variant {
                    0 => {}
                    1 => {
                        m.memory.write_u64(m.cpu.x[21] + 8, LOW).unwrap();
                    }
                    2 => {
                        m.memory.write_u64(m.cpu.x[21] + 16, HIGH - 1).unwrap();
                    }
                    3 => {
                        m.cpu.x[19] = m.cpu.x[21];
                    }
                    4 => {
                        m.cpu.x[19] = m.cpu.x[21] + 8;
                    }
                    5 => {
                        m.cpu.x[21] = DATA + 0x3ff0;
                        m.cpu.x[19] = DATA + 0x5000;
                    }
                    6 => {
                        m.cpu.x[21] = u64::MAX - 7;
                    }
                    _ => {
                        m.cpu.x[24] = LOW;
                        m.cpu.x[25] = HIGH;
                    }
                });
                differential(SINGLE_FIRST, n, |m| match variant {
                    0 => {}
                    1 => {
                        m.memory.write_u64(DATA, LOW).unwrap();
                    }
                    2 => {
                        m.memory.write_u64(DATA, HIGH - 1).unwrap();
                    }
                    3 => {
                        m.memory.write_u64(DATA, HIGH).unwrap();
                    }
                    4 => {
                        m.memory.write_u64(DATA, LOW - 1).unwrap();
                    }
                    5 => {
                        m.cpu.x[21] = DATA - 8;
                    }
                    6 => {
                        m.cpu.x[21] = u64::MAX - 7;
                    }
                    _ => {
                        m.cpu.x[24] = LOW;
                        m.cpu.x[25] = HIGH;
                    }
                });
            }
        }
        let mut b = fixture(BACK_FIRST, true);
        assert_eq!(try_scan(BACK_FIRST, &mut b.cpu, &b.memory, 31), 30);
        assert_eq!(b.cpu.x[19], DATA + 0x1e0);
        let mut f = fixture(FRONT_FIRST, true);
        assert_eq!(try_scan(FRONT_FIRST, &mut f.cpu, &f.memory, 20), 18);
        assert_eq!(f.cpu.x[21], DATA + 16);
        let mut s = fixture(SINGLE_FIRST, true);
        assert_eq!(try_scan(SINGLE_FIRST, &mut s.cpu, &s.memory, 4), 4);
        assert_eq!(s.cpu.pc, PC - 16);
    }

    #[test]
    fn mask_skip_preserves_state_and_partial_scheduler_budget() {
        for initial in [
            0,
            1,
            2,
            1 << 63,
            1 << 62,
            1 << 61,
            1 << 31,
            0xc000000000000001,
            u64::MAX,
        ] {
            for budget in [
                0, 1, 2, 3, 4, 5, 7, 8, 12, 16, 31, 32, 63, 64, 127, 128, 251, 252, 253, 256,
            ] {
                differential(MASK_FIRST, budget, |m| {
                    m.cpu.x[19] = initial;
                    m.cpu.x[21] = u64::MAX - 23;
                });
            }
        }
        let mut m = fixture(MASK_FIRST, true);
        m.cpu.x[19] = 1;
        assert_eq!(try_scan(MASK_FIRST, &mut m.cpu, &m.memory, 251), 248);
        assert_eq!((m.cpu.x[19], m.cpu.pc), (1 << 62, PC));
        assert_eq!(try_scan(MASK_FIRST, &mut m.cpu, &m.memory, 4), 4);
        assert_eq!((m.cpu.x[19], m.cpu.pc), (1 << 63, PC + 16));
        m.cpu.pc = PC;
        assert_eq!(try_scan(MASK_FIRST, &mut m.cpu, &m.memory, 3), 3);
        assert_eq!((m.cpu.x[19], m.cpu.pc), (0, PC - 0xfc));
    }

    #[test]
    fn exact_scan_guards_reject_modified_code_and_observed_path() {
        for first in [BACK_FIRST, MASK_FIRST, FRONT_FIRST, SINGLE_FIRST] {
            let mut m = fixture(first, true);
            m.memory.write_u32(PC + 4, 0xd503_201f).unwrap();
            let before = format!("{:?}", m.cpu);
            assert_eq!(try_scan(first, &mut m.cpu, &m.memory, 256), 0);
            assert_eq!(format!("{:?}", m.cpu), before);
            m.set_instruction_observer(Some(|_, _| {}));
            assert_eq!(m.try_unobserved_core::<true>(256).unwrap(), 0);
            assert_eq!(m.steps, 0);
        }
    }

    #[test]
    #[ignore = "isolated throughput benchmark; run explicitly"]
    fn gc_scan_microbenchmark() {
        use std::{hint::black_box, time::Instant};
        const REPS: u64 = 250;
        for (first, n, cost) in [
            (BACK_FIRST, 256u64, 15u64),
            (FRONT_FIRST, 256, 9),
            (MASK_FIRST, 63, 4),
        ] {
            let mut m = fixture(first, false);
            let mut rates = [Vec::new(), Vec::new()];
            for pass in 0..=7 {
                for j in 0..2 {
                    let i = (pass + j) % 2;
                    m.fast_gc_scan = i != 0;
                    let start = Instant::now();
                    let before = m.steps;
                    for _ in 0..REPS {
                        m.cpu.pc = PC;
                        if first == MASK_FIRST {
                            m.cpu.x[19] = 1;
                            m.cpu.x[21] = DATA;
                        } else if first == BACK_FIRST {
                            m.cpu.x[19] = DATA + 16 * n;
                            m.cpu.x[21] = DATA;
                        } else {
                            m.cpu.x[19] = DATA + 8 * n;
                            m.cpu.x[21] = DATA;
                        }
                        let end = m.steps + n * cost;
                        while m.steps < end {
                            let budget = (end - m.steps).min(256) as u32;
                            assert_eq!(m.try_unobserved_core::<true>(budget).unwrap(), budget);
                        }
                    }
                    black_box(&m.cpu);
                    assert_eq!(m.steps - before, REPS * n * cost);
                    if pass != 0 {
                        rates[i]
                            .push(start.elapsed().as_secs_f64() * 1e9 / (REPS * n * cost) as f64);
                    }
                }
            }
            for (i, samples) in rates.iter_mut().enumerate() {
                samples.sort_by(f64::total_cmp);
                println!(
                    "GC scan first={first:#x} fusion={i} median_ns={:.3} samples={samples:?}",
                    samples[samples.len() / 2]
                );
            }
        }
    }

    #[test]
    #[ignore = "isolated throughput benchmark; run explicitly"]
    fn gc_nonmatching_microbenchmark() {
        use std::{hint::black_box, time::Instant};
        let integer = [
            0x9100_0400,
            0xaa00_03e3,
            0xca01_0063,
            0xf100_0421,
            0x54ff_ff81,
            0xd65f_03c0,
        ];
        let scalar = [
            0x2d40_0400,
            0x6d41_0c02,
            0x1e21_0804,
            0x1e21_4085,
            0x1f02_0404,
            0x2d00_1424,
            0x1e63_0844,
            0x1e61_4085,
            0x1f63_1444,
            0x6d01_1424,
            0xf100_0442,
            0x54ff_fea1,
            0xd65f_03c0,
        ];
        const N: u64 = 150_000;
        for (kind, words, count) in [
            ("integer", &integer[..], 5 * N + 1),
            ("scalar_fp", &scalar[..], 12 * N + 1),
        ] {
            let mut m = fixture(BACK_FIRST, false);
            m.memory
                .write_bytes(
                    PC,
                    &words
                        .iter()
                        .flat_map(|w| u32::to_le_bytes(*w))
                        .collect::<Vec<_>>(),
                )
                .unwrap();
            let mut rates = [Vec::new(), Vec::new()];
            for pass in 0..=12 {
                for j in 0..2 {
                    let i = (pass + j) % 2;
                    m.fast_gc_scan = i != 0;
                    let args = if kind == "integer" {
                        [0, black_box(N), 0]
                    } else {
                        [DATA, DATA + 0x2000, black_box(N)]
                    };
                    let before = m.steps;
                    let start = Instant::now();
                    let ret = m.call_guest_callback(PC, &args, &[], count + 1);
                    let elapsed = start.elapsed().as_secs_f64() * 1e9 / count as f64;
                    assert_eq!(m.steps - before, count);
                    assert_eq!(
                        ret,
                        Ok(if kind == "integer" {
                            N as i64
                        } else {
                            DATA as i64
                        })
                    );
                    if pass != 0 {
                        rates[i].push(elapsed);
                    }
                }
            }
            for (i, samples) in rates.iter_mut().enumerate() {
                let raw = samples.clone();
                samples.sort_by(f64::total_cmp);
                println!(
                    "GC nonmatching {kind} fusion={i} median_ns={:.3} raw={raw:?}",
                    samples[samples.len() / 2]
                );
            }
        }
    }
}
