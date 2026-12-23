//! Bounded read-only accelerator for the verified Unity shader-key scan.
//! Register effects, branch paths and retired instruction counts are reproduced;
//! the guest's scheduler, array ownership, and actual shader compiler stay intact.
use wineglass_runtime::{CpuState, GuestMemory, Machine};

mod progress;

const BASE: u64 = 0x1_2000_0000;
const UUID: [u8; 16] = [
    0x5f, 0x89, 0x21, 0x79, 0xcc, 0xad, 0x30, 0x91, 0x85, 0xbf, 0x4d, 0x98, 0x89, 0xd3, 0xfe, 0xf8,
];
const SCAN: u64 = BASE + 0x10ec908;
const COMPARE: u64 = BASE + 0x10d71f8;
const END: u64 = SCAN + 0x20;
const RETURN: u64 = SCAN + 12;
const BOUND: u32 = 128;

// Build the instruction patterns from A64 encodings; these are the tiny
// comparison/scan algorithms independently represented in the implementation
// below, not an embedded game executable. Exact live byte checks reject even
// a changed instruction that happens to collide with the setup CRC.
mod pattern {
    pub const fn ldr(d: u32, n: u32, bytes: u32) -> u32 {
        0xf940_0000 | (bytes / 8) << 10 | n << 5 | d
    }
    const fn ldr_index(d: u32, n: u32, m: u32) -> u32 {
        0xf860_7800 | m << 16 | n << 5 | d
    }
    const fn cmp(n: u32, m: u32) -> u32 {
        0xeb00_001f | m << 16 | n << 5
    }
    const fn cmp_i(n: u32, imm: u32) -> u32 {
        0xf100_001f | imm << 10 | n << 5
    }
    const fn mov_x(d: u32, v: u32) -> u32 {
        0xd280_0000 | v << 5 | d
    }
    const fn mov_w(d: u32, v: u32) -> u32 {
        0x5280_0000 | v << 5 | d
    }
    const fn mov(d: u32, m: u32) -> u32 {
        0xaa00_03e0 | m << 16 | d
    }
    const fn add(d: u32, n: u32, m: u32, shift: u32) -> u32 {
        0x8b00_0000 | m << 16 | shift << 10 | n << 5 | d
    }
    const fn add_i(d: u32, n: u32, imm: u32) -> u32 {
        0x9100_0000 | imm << 10 | n << 5 | d
    }
    const fn subs_i(d: u32, n: u32, imm: u32) -> u32 {
        0xf100_0000 | imm << 10 | n << 5 | d
    }
    const fn cset(d: u32, condition: u32) -> u32 {
        0x1a9f_07e0 | (condition ^ 1) << 12 | d
    }
    const fn cinc(d: u32, n: u32, condition: u32) -> u32 {
        0x9a80_0400 | n << 16 | (condition ^ 1) << 12 | n << 5 | d
    }
    const fn lsr(d: u32, n: u32, shift: u32) -> u32 {
        0xd340_fc00 | shift << 16 | n << 5 | d
    }
    const fn tst_63(n: u32) -> u32 {
        0xf240_141f | n << 5
    }
    const fn br(from: u64, to: u64, link: bool) -> u32 {
        (if link { 0x9400_0000 } else { 0x1400_0000 })
            | (((to as i64 - from as i64) / 4) as u32 & 0x03ff_ffff)
    }
    const fn cond(from: i32, to: i32, condition: u32) -> u32 {
        0x5400_0000 | (((to - from) as u32 & 0x7ffff) << 5) | condition
    }
    const fn tb(from: i32, to: i32, n: u32, nonzero: bool) -> u32 {
        (if nonzero { 0x3700_0000 } else { 0x3600_0000 }) | (((to - from) as u32 & 0x3fff) << 5) | n
    }
    const EQ: u32 = 0;
    const NE: u32 = 1;
    const HS: u32 = 2;
    const HI: u32 = 8;
    pub const SCAN: [u32; 8] = [
        mov(0, 21),
        mov(1, 20),
        br(super::SCAN + 8, super::COMPARE, true),
        tb(3, 8, 0, true),
        add_i(21, 21, 40),
        subs_i(23, 23, 40),
        cond(6, 0, NE),
        mov(21, 22),
    ];
    // Branch indices refer to the instructions in the comparator only.
    pub const COMPARE: [u32; 49] = [
        ldr(8, 0, 32),
        ldr(9, 1, 32),
        cmp(8, 9),
        cond(3, 46, NE),
        cmp_i(8, 128),
        cond(5, 23, HI),
        mov_x(10, 0),
        mov_w(11, 1),
        mov_w(8, 1),
        mov(9, 11),
        tb(10, 18, 8, false),
        add(8, 0, 10, 3),
        ldr(8, 8, 8),
        add(10, 1, 10, 3),
        ldr(10, 10, 8),
        cmp(8, 10),
        cset(8, EQ),
        br(17 * 4, 19 * 4, false),
        mov_w(8, 0),
        mov_w(11, 0),
        mov_w(10, 1),
        tb(21, 9, 9, true),
        br(22 * 4, 47 * 4, false),
        lsr(11, 8, 6),
        tst_63(8),
        cset(12, NE),
        cinc(8, 11, NE),
        ldr(9, 0, 8),
        ldr(10, 1, 8),
        ldr(13, 9, 0),
        ldr(14, 10, 0),
        cmp(13, 14),
        cond(32, 46, NE),
        add(11, 11, 12, 0),
        mov_w(13, 1),
        mov(12, 13),
        cmp(11, 13),
        cond(37, 43, EQ),
        ldr_index(14, 9, 12),
        ldr_index(15, 10, 12),
        add_i(13, 12, 1),
        cmp(14, 15),
        cond(42, 35, EQ),
        cmp(12, 8),
        cset(8, HS),
        br(45 * 4, 47 * 4, false),
        mov_w(8, 0),
        mov(0, 8),
        0xd65f_03c0,
    ];
    pub const fn bytes<const N: usize, const M: usize>(words: [u32; N]) -> [u8; M] {
        assert!(M == N * 4);
        let mut bytes = [0; M];
        let mut i = 0;
        while i < N {
            let word = words[i].to_le_bytes();
            bytes[i * 4] = word[0];
            bytes[i * 4 + 1] = word[1];
            bytes[i * 4 + 2] = word[2];
            bytes[i * 4 + 3] = word[3];
            i += 1;
        }
        bytes
    }
}

const SCAN_BYTES: [u8; 32] = pattern::bytes(pattern::SCAN);
const COMPARE_BYTES: [u8; 196] = pattern::bytes(pattern::COMPARE);

fn verified(memory: &GuestMemory) -> bool {
    memory.page_slice(SCAN, SCAN_BYTES.len()) == Some(&SCAN_BYTES[..])
        && memory.page_slice(COMPARE, COMPARE_BYTES.len()) == Some(&COMPARE_BYTES[..])
}

pub fn install(machine: &mut Machine) {
    progress::install(machine);
    if std::env::var_os("WINEGLASS_FAST_WARMUP_SCAN").as_deref() != Some(std::ffi::OsStr::new("1"))
        || machine.trace
        || machine.native_block.is_some()
        || machine
            .native_calls
            .as_ref()
            .is_some_and(|(sites, _)| sites.contains(&(SCAN + 8)))
        || machine.memory.page_slice(BASE + 0x1488, 16) != Some(&UUID[..])
        || crc32fast::hash(&SCAN_BYTES) != 0x92b058f0
        || crc32fast::hash(&COMPARE_BYTES) != 0x6a2a6964
        || !verified(&machine.memory)
    {
        return;
    }
    machine.native_block = Some((SCAN, BOUND, run));
    eprintln!("[warmup-scan] verified bounded shader-key scan accelerator enabled");
}

#[derive(Clone, Copy)]
struct Flags {
    n: bool,
    z: bool,
    c: bool,
    v: bool,
}

impl Flags {
    fn cmp(a: u64, b: u64) -> Self {
        let r = a.wrapping_sub(b);
        Self {
            n: r >> 63 != 0,
            z: r == 0,
            c: a >= b,
            v: ((a ^ b) & (a ^ r)) >> 63 != 0,
        }
    }

    fn set(self, cpu: &mut CpuState) {
        (cpu.n, cpu.z, cpu.c, cpu.v) = (self.n, self.z, self.c, self.v);
    }
}

struct Comparison {
    // x8..x15 including all the scratch registers left untouched on short
    // paths. x0 receives the same boolean as x8, x1 remains the second input.
    scratch: [u64; 8],
    flags: Flags,
    steps: u32,
}

fn read(memory: &GuestMemory, addr: u64, offset: u64) -> Option<u64> {
    let at = addr.checked_add(offset)?;
    at.checked_add(8)?;
    memory.read_u64(at).ok()
}

fn compare(
    memory: &GuestMemory,
    a: u64,
    b: u64,
    mut scratch: [u64; 8],
    limit: u32,
) -> Option<Comparison> {
    let size_a = read(memory, a, 32)?;
    let size_b = read(memory, b, 32)?;
    scratch[1] = size_b;
    let (steps, flags) = if size_a != size_b {
        scratch[0] = 0;
        (7, Flags::cmp(size_a, size_b))
    } else if size_a <= 128 {
        // The small storage layout has two inline words. The real routine
        // compares word two iff word one matches, even for zero bit counts.
        let first = read(memory, a, 8)?;
        let other = read(memory, b, 8)?;
        let (eq, steps, flags) = if first != other {
            (false, 30, Flags::cmp(first, other))
        } else {
            let second = read(memory, a, 16)?;
            let other = read(memory, b, 16)?;
            (second == other, 36, Flags::cmp(second, other))
        };
        scratch[0] = u64::from(eq);
        scratch[1] = 0;
        scratch[2] = 1;
        scratch[3] = 0;
        (steps, flags)
    } else {
        // Out-of-line bitset: ceiling(size / 64) words, short-circuiting on
        // the first mismatch. No read is issued for the words the guest skips.
        let floor = size_a >> 6;
        let extra = u64::from(size_a & 63 != 0);
        let words = floor + extra;
        let pa = read(memory, a, 8)?;
        let pb = read(memory, b, 8)?;
        let first = read(memory, pa, 0)?;
        let other = read(memory, pb, 0)?;
        scratch[1] = pa;
        scratch[2] = pb;
        scratch[3] = floor;
        scratch[4] = extra;
        scratch[5] = first;
        scratch[6] = other;
        if first != other {
            scratch[0] = 0;
            (19, Flags::cmp(first, other))
        } else {
            scratch[3] = words;
            let mut steps = 18;
            let mut i = 1u64;
            loop {
                // Three loop-control instructions, plus the five-instruction
                // epilogue for a match or eight more to test a word and exit.
                if i == words {
                    steps += 8;
                    scratch[4] = i;
                    scratch[5] = i;
                    scratch[0] = 1;
                    break (steps, Flags::cmp(i, words));
                }
                if steps + 8 + 5 > limit {
                    return None;
                }
                let offset = i.checked_mul(8)?;
                let left = read(memory, pa, offset)?;
                let right = read(memory, pb, offset)?;
                scratch[4] = i;
                scratch[5] = i + 1;
                scratch[6] = left;
                scratch[7] = right;
                steps += 8;
                if left != right {
                    steps += 5;
                    scratch[0] = 0;
                    break (steps, Flags::cmp(i, words));
                }
                i += 1;
            }
        }
    };
    (steps <= limit).then_some(Comparison {
        scratch,
        flags,
        steps,
    })
}

fn run(cpu: &mut CpuState, memory: &GuestMemory) -> Option<u32> {
    if cpu.pc != SCAN || !verified(memory) {
        return None;
    }
    let mut retired = 0;
    while cpu.pc == SCAN && retired + 8 < BOUND {
        let current = cpu.x[21];
        let key = cpu.x[20];
        let remaining = cpu.x[23];
        // Restrict to the observed, full-record array scan ABI. The original
        // instruction path deals with malformed cursors, wrap, and faults.
        let Some(next) = current.checked_add(40) else {
            break;
        };
        if remaining == 0 || remaining % 40 != 0 || current.checked_add(remaining).is_none() {
            break;
        }
        let Some(comparison) = compare(
            memory,
            current,
            key,
            cpu.x[8..16].try_into().unwrap(),
            BOUND - retired - 8,
        ) else {
            break;
        };
        let found = comparison.scratch[0] != 0;
        // These are the two MOVs, BL, comparator, TBNZ, and, for a
        // mismatch, ADD/SUBS/B.NE (plus final MOV on exhaustion).
        retired += 4 + comparison.steps;
        cpu.x[0] = comparison.scratch[0];
        cpu.x[1] = key;
        cpu.x[30] = RETURN;
        cpu.x[8..16].copy_from_slice(&comparison.scratch);
        comparison.flags.set(cpu);
        if found {
            cpu.pc = END;
        } else {
            retired += 3;
            cpu.x[21] = next;
            cpu.x[23] = remaining - 40;
            Flags::cmp(remaining, 40).set(cpu);
            if cpu.x[23] == 0 {
                retired += 1;
                cpu.x[21] = cpu.x[22];
                cpu.pc = END;
            }
        }
        debug_assert!(retired <= BOUND);
    }
    // A failed guard before any complete iteration leaves the entire CPU
    // untouched. If a later record faults, the scalar path resumes exactly
    // at its first instruction and reports the normal fault.
    if retired != 0 {
        use std::sync::atomic::{AtomicBool, Ordering};
        static REPORTED: AtomicBool = AtomicBool::new(false);
        if !REPORTED.load(Ordering::Relaxed) && !REPORTED.swap(true, Ordering::Relaxed) {
            eprintln!(
                "[warmup-scan] first verified native scan retired {retired} guest instructions"
            );
        }
        Some(retired)
    } else {
        None
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use wineglass_runtime::{StubRegistry, EXIT_SENTINEL};

    const RECORDS: u64 = 0x1_0000;
    const KEY: u64 = 0x5_0000;
    const BACKING: u64 = 0x6_0000;
    const STRIDE: u64 = 0x400;

    #[derive(Clone)]
    struct Key {
        bits: u64,
        words: Vec<u64>,
    }

    fn inline(bits: u64, first: u64, second: u64) -> Key {
        Key {
            bits,
            words: vec![first, second],
        }
    }

    fn outline(bits: u64, words: &[u64]) -> Key {
        Key {
            bits,
            words: words.to_vec(),
        }
    }

    fn record(memory: &mut GuestMemory, address: u64, backing: u64, key: &Key) {
        memory.write_u64(address + 32, key.bits).unwrap();
        if key.bits <= 128 {
            memory.write_u64(address + 8, key.words[0]).unwrap();
            memory.write_u64(address + 16, key.words[1]).unwrap();
        } else {
            memory.map_region(backing, STRIDE);
            for (i, &word) in key.words.iter().enumerate() {
                memory.write_u64(backing + i as u64 * 8, word).unwrap();
            }
            memory.write_u64(address + 8, backing).unwrap();
        }
    }

    fn setup(records: &[Key], key: &Key) -> Machine {
        let mut memory = GuestMemory::new();
        for addr in [SCAN, COMPARE, BASE + 0x1488] {
            memory.map_region(addr & !0xfff, 0x1000);
        }
        memory.write_bytes(SCAN, &SCAN_BYTES).unwrap();
        memory.write_bytes(COMPARE, &COMPARE_BYTES).unwrap();
        memory.write_bytes(BASE + 0x1488, &UUID).unwrap();
        memory.write_u32(END, 0xd61f_0380).unwrap(); // BR X28 (test completion)
        memory.map_region(RECORDS, (records.len() * 40) as u64);
        memory.map_region(KEY, 40);
        for (i, item) in records.iter().enumerate() {
            record(
                &mut memory,
                RECORDS + i as u64 * 40,
                BACKING + i as u64 * STRIDE,
                item,
            );
        }
        record(
            &mut memory,
            KEY,
            BACKING + records.len() as u64 * STRIDE,
            key,
        );
        let mut cpu = CpuState::new(SCAN, 0x8_0000);
        for (i, x) in cpu.x.iter_mut().enumerate() {
            *x = 0xf100_0000_0000_0000 + i as u64 * 31;
        }
        for (i, x) in cpu.fp.iter_mut().enumerate() {
            *x = 0x7ff8_0000_0000_0000 + i as u64;
        }
        for (i, x) in cpu.fp_hi.iter_mut().enumerate() {
            *x = 0x1234_5678_0000_0000 + i as u64;
        }
        (cpu.n, cpu.z, cpu.c, cpu.v) = (true, false, false, true);
        cpu.x[20] = KEY;
        cpu.x[21] = RECORDS;
        cpu.x[22] = RECORDS + (records.len() * 40) as u64;
        cpu.x[23] = (records.len() * 40) as u64;
        cpu.x[28] = EXIT_SENTINEL;
        Machine::new(cpu, memory, StubRegistry::new(), vec![])
    }

    #[test]
    fn instruction_recipes_match_verified_fingerprints() {
        assert_eq!(crc32fast::hash(&SCAN_BYTES), 0x92b058f0);
        assert_eq!(crc32fast::hash(&COMPARE_BYTES), 0x6a2a6964);
    }

    fn compare_path(records: &[Key], key: &Key) {
        let mut native = setup(records, key);
        let mut scalar = setup(records, key);
        let mut iterations = 0;
        while native.cpu.pc == SCAN {
            let retired = run(&mut native.cpu, &native.memory).expect("known bounded scan");
            assert!(retired > 0 && retired <= BOUND);
            let _ = scalar.run(retired as u64);
            // Debug includes private FP environment as well as all public
            // integer/SIMD registers, status flags, PC and SP.
            assert_eq!(format!("{:?}", native.cpu), format!("{:?}", scalar.cpu));
            iterations += 1;
            assert!(iterations <= records.len());
        }
        assert_eq!(native.cpu.pc, END);
    }

    #[test]
    fn differential_inline_and_size_mismatch_scans() {
        for bits in [0, 1, 63, 64, 65, 128] {
            let key = inline(bits, u64::MAX, 1 << 63);
            let unequal_size = if bits == 128 { 127 } else { bits + 1 };
            let mut rows = vec![
                inline(unequal_size, u64::MAX, 1 << 63),
                inline(bits, 0, 1 << 63),
                inline(bits, u64::MAX, 0),
                key.clone(),
                inline(bits, 3, 5),
            ];
            compare_path(&rows, &key);
            rows.remove(3);
            compare_path(&rows, &key);
            // Long enough to cross the native block's budget repeatedly.
            compare_path(&[rows.clone(), rows.clone(), rows].concat(), &key);
        }
    }

    #[test]
    fn differential_out_of_line_bitsets() {
        for bits in [129, 191, 192, 193, 256, 511] {
            let words = ((bits + 63) / 64) as usize;
            let good: Vec<u64> = (0..words)
                .map(|i| (i as u64).wrapping_mul(123456789) ^ u64::MAX)
                .collect();
            let key = outline(bits, &good);
            let mut rows = Vec::new();
            for index in 0..words {
                let mut mismatch = good.clone();
                mismatch[index] ^= 0x8000_0000_0000_0000;
                rows.push(outline(bits, &mismatch));
            }
            compare_path(&rows, &key);
            rows.push(key.clone());
            compare_path(&rows, &key);
        }
    }

    #[test]
    fn guard_failures_are_transactional_and_later_fault_keeps_completed_steps() {
        let key = inline(128, 1, 2);
        let bad = inline(128, 3, 4);
        for mutate in 0..5 {
            let mut machine = setup(&[bad.clone(), key.clone()], &key);
            match mutate {
                0 => machine.memory.write_u32(SCAN + 8, 0xd503_201f).unwrap(),
                1 => machine.memory.write_u32(COMPARE + 4, 0xd503_201f).unwrap(),
                2 => machine.cpu.x[21] = 0x123,
                3 => machine.cpu.x[21] = u64::MAX - 15,
                _ => machine.cpu.x[23] = 1,
            }
            let before = format!("{:?}", machine.cpu);
            assert!(run(&mut machine.cpu, &machine.memory).is_none());
            assert_eq!(format!("{:?}", machine.cpu), before);
        }
        let mut native = setup(&[bad.clone()], &key);
        let mut scalar = setup(&[bad], &key);
        // Only first row mapped. Preserve its completed mismatch and stop
        // before any action at the inaccessible second row.
        native.cpu.x[23] = 80;
        scalar.cpu.x[23] = 80;
        let retired = run(&mut native.cpu, &native.memory).unwrap();
        assert_eq!(retired, 37);
        let _ = scalar.run(retired as u64);
        assert_eq!(format!("{:?}", native.cpu), format!("{:?}", scalar.cpu));
        assert_eq!(native.cpu.pc, SCAN);
        let before = format!("{:?}", native.cpu);
        assert!(run(&mut native.cpu, &native.memory).is_none());
        assert_eq!(format!("{:?}", native.cpu), before);

        let long = outline(32 * 64, &[3; 32]);
        let mut native = setup(&[long.clone()], &long);
        let before = format!("{:?}", native.cpu);
        assert!(run(&mut native.cpu, &native.memory).is_none());
        assert_eq!(format!("{:?}", native.cpu), before);
    }

    #[test]
    fn native_block_matches_scalar_with_arbitrary_instruction_budgets() {
        let key = inline(128, 77, 11);
        let mut records = vec![inline(128, 5, 11); 20];
        records.push(key.clone());
        let mut native = setup(&records, &key);
        let mut scalar = setup(&records, &key);
        native.native_block = Some((SCAN, BOUND, run));
        // Some deadlines stop inside CMP/TBNZ or a bitset load; others have
        // enough room for several native scan iterations. The Machine must
        // honor exact step limits regardless of which path is selected.
        for limit in [1, 37, 2, 128, 255, 127, 43, 3, 5, 1, 7] {
            let _ = native.run(limit);
            let _ = scalar.run(limit);
            assert_eq!(native.steps, scalar.steps);
            assert_eq!(format!("{:?}", native.cpu), format!("{:?}", scalar.cpu));
        }
    }

    #[test]
    #[ignore = "run manually with WINEGLASS_FAST_INSTRUCTION_SLICE=1"]
    fn scan_benchmark() {
        use std::{hint::black_box, time::Instant};
        assert_eq!(
            std::env::var("WINEGLASS_FAST_INSTRUCTION_SLICE").as_deref(),
            Ok("1")
        );
        let key = inline(128, 7, 11);
        let records = vec![inline(128, 5, 11); 4096];
        let mut scalar = setup(&records, &key);
        let mut native = setup(&records, &key);
        native.native_block = Some((SCAN, BOUND, run));
        let initial = scalar.cpu.clone();
        let mut samples = [Vec::new(), Vec::new()];
        for _ in 0..=20 {
            for (i, m) in [&mut scalar, &mut native].into_iter().enumerate() {
                m.cpu = initial.clone();
                let before = m.steps;
                let start = Instant::now();
                black_box(m.run_unlimited().unwrap());
                samples[i].push(start.elapsed().as_secs_f64() * 1000.);
                assert_eq!(m.steps - before, 4096 * 37 + 2);
            }
            assert_eq!(format!("{:?}", scalar.cpu), format!("{:?}", native.cpu));
        }
        for (i, times) in samples.iter_mut().enumerate() {
            times.remove(0);
            times.sort_by(f64::total_cmp);
            println!(
                "shader-scan {} median_ms={:.4}",
                if i == 0 { "scalar" } else { "native" },
                times[times.len() / 2]
            );
        }
    }
}
