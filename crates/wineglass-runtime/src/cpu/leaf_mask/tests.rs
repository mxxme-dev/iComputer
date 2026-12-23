use super::*;
use crate::cpu::EXIT_SENTINEL;
use crate::{Machine, StubRegistry};
const LEAF: u64 = 0x1000;
const DATA: u64 = 0x3000;
const MAIN: u64 = 0x1200;
const INPUT: u64 = DATA + 0x40;
const WORDS: [u32; 20] = [
    0xb9400808, 0x53107d09, 0x51003929, 0x12001d2a, 0x7100415f, 0x54000082, 0x52980a2a, 0x1ac92549,
    0x37000109, 0x12101d08, 0x7145411f, 0x540000e1, 0xf9400008, 0xf9400108, 0xb9400908, 0x37f80068,
    0x52800020, 0xd65f03c0, 0x52800000, 0xd65f03c0,
];
fn words(m: &mut GuestMemory, pc: u64, w: &[u32]) {
    for (i, &v) in w.iter().enumerate() {
        m.write_u32(pc + 4 * i as u64, v).unwrap();
    }
}
fn fixture(enabled: bool, w: &[u32; 20], ty: u32, flag: u32) -> Machine {
    let mut m = GuestMemory::new();
    m.map_region(LEAF, 4096);
    m.map_region(DATA, 4096);
    m.map_region(0x5000, 4096);
    words(&mut m, LEAF, w);
    m.write_u64(INPUT, DATA + 0x100).unwrap();
    m.write_u32(INPUT + 8, (ty << 16) | 0xab).unwrap();
    m.write_u64(DATA + 0x100, DATA + 0x180).unwrap();
    m.write_u32(DATA + 0x188, flag).unwrap();
    let mut cpu = CpuState::new(LEAF, 0x6000);
    for i in 0..31 {
        cpu.x[i] = (i as u64 + 1) * 0x102030405;
    }
    for i in 0..32 {
        cpu.fp[i] = i as u64 * 0x12345678;
        cpu.fp_hi[i] = !(i as u64);
    }
    cpu.x[0] = INPUT;
    cpu.x[30] = EXIT_SENTINEL;
    cpu.n = true;
    cpu.z = true;
    cpu.c = false;
    cpu.v = true;
    let mut m = Machine::new(cpu, m, StubRegistry::new(), vec![]);
    m.fast_instruction_slice = true;
    m.fast_worker_slice = true;
    m.fast_pair_probe = true;
    m.fast_gc_scan = false;
    m.fast_audio_dsp = false;
    m.decoded_blocks = None;
    m.leaf_mask = enabled.then(|| Box::new(Cache::default()));
    m
}
fn same(a: &Machine, b: &Machine) {
    assert_eq!(format!("{:?}", a.cpu), format!("{:?}", b.cpu));
    assert_eq!(a.steps, b.steps);
    assert_eq!(a.memory.reservation, b.memory.reservation);
    for pc in [LEAF, DATA, 0x5000] {
        assert_eq!(a.memory.read_bytes(pc, 4096), b.memory.read_bytes(pc, 4096));
    }
}
fn step(a: &mut Machine, b: &mut Machine, budget: u32, worker: bool) {
    let run = |m: &mut Machine| {
        if worker {
            m.try_unobserved_core::<true>(budget)
        } else {
            m.try_unobserved_core::<false>(budget)
        }
    };
    assert_eq!(run(a), run(b));
    same(a, b);
}
#[test]
fn all_type_bits_flags_and_budget_cuts_match() {
    // All byte tags, both pointer flag states, every likely branch outcome.
    for ty in 0..=255 {
        for flag in [0, 0x80000000] {
            for budget in [0, 1, 6, 9, 10, 11, 12, 14, 15, 17, 18, 20] {
                let (mut a, mut b) = (
                    fixture(false, &WORDS, ty, flag),
                    fixture(true, &WORDS, ty, flag),
                );
                step(&mut a, &mut b, budget, ty & 1 != 0);
                if budget == 20 {
                    let stats = b.leaf_mask.as_ref().unwrap();
                    assert_eq!(stats.calls, 1);
                    assert_eq!(stats.steps, a.steps);
                }
            }
        }
    }
}
#[test]
fn variable_immediates_and_relocation_match_actual_words() {
    let mut w = WORDS;
    w[0] = 0xb9401008; // [x0,#16]
    w[2] = 0x51001529; // sub w9,w9,#5
    w[4] = 0x7100215f; // cmp w10,#8
    w[6] = 0x528006aa; // movz w10,#53
    w[10] = 0x7146011f; // cmp w8,#0x180,lsl#12
    w[12] = 0xf9400408; // [x0,#8]
    w[13] = 0xf9400508; // [x8,#8]
    w[14] = 0xb9400d08; // [x8,#12]
    w[15] = (w[15] & !0x00f80000) | (7 << 19); // TBNZ W8,#7
    w[16] = 0x52800800; // MOV W0,#64
    w[18] = 0x52a00020; // MOVZ W0,#1,LSL#16
    assert!(Leaf::parse(&w).is_some());
    for ty in [0, 5, 6, 8, 11, 12, 24, 128, 255] {
        for flag in [0, 128] {
            let (mut a, mut b) = (fixture(false, &w, ty, flag), fixture(true, &w, ty, flag));
            for m in [&mut a, &mut b] {
                words(&mut m.memory, LEAF + 0x300, &w);
                m.cpu.pc = LEAF + 0x300;
                m.memory.write_u64(INPUT + 8, DATA + 0x100).unwrap();
                m.memory.write_u32(INPUT + 16, (ty << 16) | 0xab).unwrap();
                m.memory.write_u64(DATA + 0x108, DATA + 0x180).unwrap();
                m.memory.write_u32(DATA + 0x18c, flag).unwrap();
            }
            step(&mut a, &mut b, 20, false);
            assert_eq!(b.leaf_mask.as_ref().unwrap().calls, 1);
        }
    }
}
#[test]
fn checked_faults_decline_atomically_and_content_changes_revalidate() {
    for fault in 0..4 {
        for worker in [false, true] {
            let (mut a, mut b) = (
                fixture(false, &WORDS, 0x15, 0),
                fixture(true, &WORDS, 0x15, 0),
            );
            for m in [&mut a, &mut b] {
                match fault {
                    0 => m.cpu.x[0] = 0x9000,
                    1 => m.memory.write_u64(INPUT, 0x9000).unwrap(),
                    2 => m.memory.write_u64(DATA + 0x100, 0x9000).unwrap(),
                    _ => {
                        m.cpu.x[0] = u64::MAX - 3;
                    }
                }
            }
            step(&mut a, &mut b, 20, worker);
            assert_eq!(b.leaf_mask.as_ref().unwrap().calls, 0);
        }
    }
    let (mut a, mut b) = (
        fixture(false, &WORDS, 0xe, 0),
        fixture(true, &WORDS, 0xe, 0),
    );
    step(&mut a, &mut b, 20, false);
    assert_eq!(b.leaf_mask.as_ref().unwrap().calls, 1);
    for m in [&mut a, &mut b] {
        // Mutate an instruction on the previously taken path, valid generic
        // alternative. Positive hit must compare the complete code.
        m.cpu.pc = LEAF;
        m.cpu.x[0] = INPUT;
        m.memory.write_u32(LEAF + 16 * 4, 0x52800aa0).unwrap();
    }
    step(&mut a, &mut b, 20, false);
    assert_eq!(b.cpu.x[0], 85);
    assert_eq!(b.leaf_mask.as_ref().unwrap().calls, 2);
    for m in [&mut a, &mut b] {
        // Valid instruction outside the recognized pattern; never retire stale leaf.
        m.cpu.pc = LEAF;
        m.cpu.x[0] = INPUT;
        m.memory.write_u32(LEAF + 16 * 4, 0xaa1f03e0).unwrap();
    }
    step(&mut a, &mut b, 20, false);
    assert_eq!(b.cpu.x[0], 0);
    assert_eq!(b.leaf_mask.as_ref().unwrap().calls, 2);
    // After bounded negative cooldown the valid changed code is re-admitted.
    for m in [&mut a, &mut b] {
        m.memory.write_u32(LEAF + 16 * 4, 0x52800020).unwrap();
    }
    for _ in 0..66 {
        for m in [&mut a, &mut b] {
            m.cpu.pc = LEAF;
            m.cpu.x[0] = INPUT;
        }
        step(&mut a, &mut b, 20, false);
    }
    assert!(b.leaf_mask.as_ref().unwrap().calls > 2);
}
fn native_lsr(c: &mut CpuState, _: &GuestMemory) -> Option<u32> {
    c.x[9] = u64::from((c.x[8] as u32) >> 16);
    c.pc += 4;
    Some(1)
}
fn observer(_pc: u64, _c: &CpuState, m: &mut GuestMemory) {
    m.write_u64(DATA + 0x200, 99).unwrap();
}
#[test]
fn special_entries_budget_and_null_return_remain_scalar() {
    for case in 0..5 {
        let (mut a, mut b) = (
            fixture(false, &WORDS, 0xe, 0),
            fixture(true, &WORDS, 0xe, 0),
        );
        for m in [&mut a, &mut b] {
            match case {
                0 => m.native_block = Some((LEAF + 4, 1, native_lsr)),
                1 => {
                    m.native_branch_observer = Some((
                        vec![(LEAF + 17 * 4, 0xd65f03c0, EXIT_SENTINEL)],
                        Box::new(observer),
                    ))
                }
                2 => m.stub_range = LEAF + 4..=LEAF + 4,
                3 => m.cpu.x[30] = 0,
                4 => m.memory.reservation = Some((DATA, 8)),
                _ => unreachable!(),
            }
        }
        step(&mut a, &mut b, 20, false);
        if case < 4 {
            assert_eq!(b.leaf_mask.as_ref().unwrap().calls, 0);
        }
        if case == 1 {
            assert_eq!(a.memory.read_u64(DATA + 0x200).unwrap(), 99);
        }
        if case == 4 {
            assert_eq!(b.memory.reservation, Some((DATA, 8)));
        }
    }
    // A code-page revocation/remap cannot recreate a stale trusted leaf.
    let mut m = fixture(true, &WORDS, 0xe, 0);
    let pc = m.memory.allocate_scratch(4096).unwrap();
    words(&mut m.memory, pc, &WORDS);
    m.cpu.pc = pc;
    assert_eq!(m.try_unobserved_core::<false>(20).unwrap(), 11);
    m.memory.release_scratch(pc);
    m.cpu.pc = pc;
    assert!(m.try_unobserved_core::<false>(20).is_err());
    assert_eq!(m.memory.allocate_scratch(4096), Some(pc));
    m.memory.write_u32(pc, 0xd65f03c0).unwrap();
    m.cpu.pc = pc;
    assert_eq!(m.try_unobserved_core::<false>(20).unwrap(), 1);
    assert_eq!(m.leaf_mask.as_ref().unwrap().calls, 1);
}
#[test]
fn periodic_coverage_is_observed_not_estimated() {
    let mut m = fixture(true, &WORDS, 0xe, 0);
    m.begin_callback_pc_bins();
    assert_eq!(m.try_unobserved_core::<false>(20).unwrap(), 11);
    let report = m
        .finish_callback_pc_bins(std::time::Duration::from_secs(2))
        .unwrap();
    assert!(report.contains("leaf_mask_calls=1 leaf_mask_steps=11 leaf_mask_pct=100.0"));
}

fn bench_fixture(enabled: bool, mode: u32) -> Machine {
    let mut w = WORDS;
    if mode == 3 {
        w[18] = 0xaa1f03e0;
    } // repeated near-miss shape (same false result)
    if mode == 4 {
        w[0] = 0x91000442;
        w[1] = 0x91000442;
    } // unrelated first word; ordinary fallback
    let mut m = fixture(enabled, &w, 0xe, 0);
    // Save nonvolatile registers/LR, then call leaf on genuine ring of records.
    words(
        &mut m.memory,
        MAIN,
        &[
            0xa9bf7bfd, 0x910003fd, 0xa9bf53f3, 0xaa0003f3, 0xaa0103f4, 0xaa1303e0, 0x97ffff7a,
            0xf9400a73, 0xd1000694, 0xb5ffff94, 0xa8c153f3, 0xa8c17bfd, 0xd65f03c0,
        ],
    );
    m.memory.map_region(0x7000, 8192);
    for i in 0..128 {
        let p = 0x7000 + i * 24;
        let ty = match mode {
            0 => 0xe,
            1 => 0x15,
            _ => [0xe, 0x15, 0x10, 0x90][(i % 4) as usize],
        };
        m.memory.write_u64(p, DATA + 0x100).unwrap();
        m.memory.write_u32(p + 8, ty << 16).unwrap();
        m.memory
            .write_u64(p + 16, 0x7000 + ((i + 1) % 128) * 24)
            .unwrap();
    }
    m.native_calls = Some((
        (0..6).map(|i| 0x9000 + i * 4).collect(),
        Box::new(|_, _, _| false),
    ));
    m.native_branch_observer = Some((
        (0..8)
            .map(|i| (0xa000 + i * 4, 0xd65f03c0, 0xb000))
            .collect(),
        Box::new(|_, _, _| {}),
    ));
    m
}
#[test]
#[ignore = "isolated native CPU A/B; not whole-game FPS"]
fn leaf_mask_bench() {
    use std::{hint::black_box, time::Instant};
    let iterations = 180000u64;
    for (mode, name) in [
        "direct",
        "dependent_reads",
        "mixed",
        "near_miss",
        "unrelated",
    ]
    .into_iter()
    .enumerate()
    {
        let (mut a, mut b) = (
            bench_fixture(false, mode as u32),
            bench_fixture(true, mode as u32),
        );
        let (mut av, mut bv, mut ratio) = (vec![], vec![], vec![]);
        for i in 0..11 {
            let run = |m: &mut Machine| {
                let steps = m.steps;
                let t = Instant::now();
                let result = m.call_guest_callback(
                    MAIN,
                    &[0x7000, black_box(iterations)],
                    &[],
                    iterations * 40 + 1000,
                );
                let n = m.steps - steps;
                assert!(result.is_ok(), "{name}: {result:?}");
                (t.elapsed().as_secs_f64() * 1e9 / n as f64, n, result)
            };
            let (r1, r2) = if i % 2 == 0 {
                (run(&mut a), run(&mut b))
            } else {
                let r = run(&mut b);
                (run(&mut a), r)
            };
            assert_eq!((r1.1, r1.2), (r2.1, r2.2));
            same(&a, &b);
            if i > 0 {
                av.push(r1.0);
                bv.push(r2.0);
                ratio.push(r1.0 / r2.0);
            }
        }
        for v in [&mut av, &mut bv, &mut ratio] {
            v.sort_by(f64::total_cmp);
        }
        let c = b.leaf_mask.as_ref().unwrap();
        println!("leaf={name} ref_ns={:.3} accelerated_ns={:.3} speedup={:.3} calls={} charged_share={:.2}%",(av[4]+av[5])/2.,(bv[4]+bv[5])/2.,(ratio[4]+ratio[5])/2.,c.calls,100.*c.steps as f64/b.steps as f64);
    }
}

#[test]
fn cold_phase_cooldown_skips_probe_then_admits_hot_new_code() {
    let mut m = bench_fixture(true, 3);
    m.cpu.pc = MAIN;
    m.cpu.x[0] = 0x7000;
    m.cpu.x[1] = 100000;
    while m.steps < 4096 {
        assert_eq!(m.try_unobserved_core::<false>(128).unwrap(), 128);
    }
    let until = m.leaf_mask.as_ref().unwrap().retry_at;
    assert!(until > m.steps);
    m.memory.write_u32(LEAF + 18 * 4, 0x52800000).unwrap(); // restore exact shape
    let mut saw = false;
    while m.steps < until + 2048 {
        if m.steps < until {
            assert_eq!(m.leaf_mask.as_ref().unwrap().calls, 0);
        }
        assert_eq!(m.try_unobserved_core::<false>(128).unwrap(), 128);
        saw |= m.leaf_mask.as_ref().unwrap().calls > 0;
    }
    assert!(saw);
}
