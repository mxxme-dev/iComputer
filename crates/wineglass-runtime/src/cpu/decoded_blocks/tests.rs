use super::*;
use crate::{Machine, StubRegistry};
const CODE: u64 = 0x1000;
fn make(words: &[u32], lab: bool, fast: bool) -> Machine {
    let mut m = GuestMemory::new();
    m.map_region(CODE, 4096);
    m.map_region(0x3000, 4096);
    m.map_region(0x4000, 4096);
    for (i, &w) in words.iter().enumerate() {
        m.write_u32(CODE + 4 * i as u64, w).unwrap();
    }
    let mut c = CpuState::new(CODE, 0x3e00);
    c.x[0] = 0x3040;
    c.x[1] = 0x3100;
    c.x[2] = 0xffff_ffff_ffff_fff4;
    c.x[30] = EXIT_SENTINEL;
    for i in 0..96 {
        m.write_u64(0x3040 + i * 8, i * 17 + 2).unwrap()
    }
    let mut m = Machine::new(c, m, StubRegistry::new(), vec![]);
    m.fast_instruction_slice = fast;
    m.fast_worker_slice = fast;
    m.fast_pair_probe = true;
    m.fast_audio_dsp = true;
    m.fast_gc_scan = true;
    m.decoded_blocks = lab.then(|| Box::new(Cache::default()));
    m
}
fn equal(a: &Machine, b: &Machine) {
    assert_eq!(a.steps, b.steps);
    assert_eq!(a.next_thread_slice, b.next_thread_slice);
    assert_eq!(format!("{:?}", a.cpu), format!("{:?}", b.cpu));
    assert_eq!(a.memory.reservation, b.memory.reservation);
    for p in [CODE, 0x3000, 0x4000] {
        assert_eq!(a.memory.read_bytes(p, 4096), b.memory.read_bytes(p, 4096))
    }
}
fn check(words: &[u32], budget: u64, setup: impl Fn(&mut Machine)) {
    let (mut a, mut b) = (make(words, false, false), make(words, true, true));
    setup(&mut a);
    setup(&mut b);
    assert_eq!(a.run_to_exit(budget), b.run_to_exit(budget));
    equal(&a, &b)
}
#[test]
fn budget_fault_register_flags_and_ram_parity() {
    let words = [
        0xf9400008, 0x91000508, 0xeb02011f, 0x54000041, 0xaa0803ea, 0xf9000028, 0x8b08014a,
        0xf1000442, 0xb5ffff02, 0xd65f03c0,
    ];
    for n in 1..=89 {
        for start in [0x3040, 0x3ffc, 0x3ff8, 0x4ffd, u64::MAX - 3] {
            check(&words, n, |m| {
                m.cpu.x[0] = start;
                m.cpu.x[2] = 7;
                m.memory.reservation = Some((0x3100, 8));
            })
        }
    }
    // LDP next element from separate owner is legal; inaccessible second lane faults before register update.
    for a in [0x3031, 0x3ff8, 0x4ff8] {
        for budget in 1..=5 {
            check(
                &[0x91000442, 0xa9402809, 0x91000529, 0xd65f03c0],
                budget,
                |m| m.cpu.x[0] = a,
            )
        }
    }
    // Both valid and reserved instructions outside the prototype fall straight back.
    for w in [0xd503201f, 0, 0x1e202800, 0x94000001, 0xd65f03c0] {
        check(&[0x91000442, 0x91000442, w, 0xd65f03c0], 6, |_| {})
    }
}
#[test]
fn randomized_supported_operations_match_scalar_with_boundaries() {
    let mut seed = 0x9821ca7450fee3u64;
    let mut rand = || {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        seed
    };
    for _ in 0..128 {
        let mut words = Vec::new();
        for _ in 0..20 {
            let v = rand();
            let d = ((v >> 2) % 32) as u32;
            let n = ((v >> 7) % 32) as u32;
            let m = ((v >> 12) % 32) as u32;
            let wide = (v as u32 & 1) << 31;
            let op = match v % 7 {
                0 => {
                    0x11000000
                        | wide
                        | ((v as u32 & 3) << 29)
                        | ((v as u32 & 4095) << 10)
                        | (n << 5)
                        | d
                }
                1 => 0x0b000000 | wide | ((v as u32 & 3) << 29) | (m << 16) | (n << 5) | d,
                2 => 0x0a000000 | wide | (((v >> 17) as u32 & 3) << 29) | (m << 16) | (n << 5) | d,
                3 => 0x52800000 | wide | ((v as u32 & 0xffff) << 5) | d,
                4 => 0x54000040 | ((v >> 19) as u32 & 15),
                5 => 0x34000040 | wide | (((v >> 21) as u32 & 1) << 24) | n,
                _ => {
                    0x36000040
                        | wide
                        | (((v >> 21) as u32 & 1) << 24)
                        | (((v >> 19) as u32 & 31) << 19)
                        | n
                }
            };
            words.push(op);
        }
        words.extend([0xd65f03c0, 0xd65f03c0]);
        for budget in [2, 3, 7, 13, 16, 19, 23] {
            check(&words, budget, |m| {
                m.cpu.sp = 0x1234;
                m.cpu.x[30] = EXIT_SENTINEL;
            })
        }
    }
}
#[test]
fn self_modification_revoke_and_special_entry_do_not_stale_cache() {
    let mut m = make(&[0x91000442, 0x91000442, 0x17fffffe], true, true);
    m.cpu.x[2] = 0;
    assert_eq!(m.try_unobserved_slice(3).unwrap(), 3);
    assert_eq!(m.cpu.x[2], 2);
    m.memory.write_u32(CODE + 4, 0x91001042).unwrap();
    assert_eq!(m.try_unobserved_slice(3).unwrap(), 3);
    assert_eq!(m.cpu.x[2], 7);
    m.stub_range = CODE + 4..=CODE + 4;
    assert_eq!(m.try_unobserved_slice(3).unwrap(), 1);
    assert_eq!((m.cpu.x[2], m.cpu.pc), (8, CODE + 4));
    m.stub_range = 0x9000..=0xa000;
    m.cpu.pc = CODE;
    m.set_instruction_observer(Some(|_, _| {}));
    assert_eq!(m.try_unobserved_slice(3).unwrap(), 0);
    m.set_instruction_observer(None);
    let page = m.memory.allocate_scratch(4096).unwrap();
    for (i, w) in [0x91000442, 0x91000442, 0x17fffffe].into_iter().enumerate() {
        m.memory.write_u32(page + i as u64 * 4, w).unwrap()
    }
    m.cpu.pc = page;
    assert_eq!(m.try_unobserved_slice(3).unwrap(), 3);
    m.memory.release_scratch(page);
    m.cpu.pc = page;
    assert!(m.try_unobserved_slice(3).is_err());
    assert_eq!(m.memory.allocate_scratch(4096), Some(page));
    m.memory.write_u32(page, 0x91000c42).unwrap();
    m.memory.write_u32(page + 4, 0x91000c42).unwrap();
    let x = m.cpu.x[2];
    assert_eq!(m.try_unobserved_slice(2).unwrap(), 2);
    assert_eq!(m.cpu.x[2], x + 6);
    // A terminal store overwrites the following instruction before it is fetched.
    check(&[0x91000442, 0xb9000001, 0x91000442, 0xd65f03c0], 5, |m| {
        m.cpu.x[0] = CODE + 8;
        m.cpu.x[1] = 0x91001042;
    });
}
#[test]
fn negative_entry_revalidates_its_full_decision_after_code_write() {
    let mut m = make(&[0x91000442, 0xd503201f, 0x17fffffe], true, true);
    let before = m.cpu.x[2];
    assert_eq!(m.try_unobserved_slice(3).unwrap(), 3);
    assert_eq!(m.decoded_blocks.as_ref().unwrap().steps, 0);
    assert_eq!(m.try_unobserved_slice(3).unwrap(), 3);
    m.memory.write_u32(CODE + 4, 0x91000842).unwrap();
    assert_eq!(m.try_unobserved_slice(3).unwrap(), 3);
    assert_eq!(m.decoded_blocks.as_ref().unwrap().steps, 3);
    assert_eq!(m.cpu.x[2], before.wrapping_add(5));
}
#[test]
fn cold_phases_resume_opt_in_and_keep_worker_cap_and_code_visibility() {
    let mut m = make(
        &[0x1e602800, 0x1e604000, 0xf1000442, 0x54ffffa1, 0xd65f03c0],
        true,
        true,
    );
    m.cpu.x[2] = 250_000;
    let mut n = 0;
    while n < 12 {
        assert_eq!(m.try_unobserved_core::<true>(128).unwrap(), 128);
        n += 1;
    }
    assert!(m.decoded_blocks.as_ref().unwrap().retry_at > m.steps);
    let until = m.decoded_blocks.as_ref().unwrap().retry_at;
    m.cpu.pc = CODE;
    m.memory.write_u32(CODE, 0x91000508).unwrap();
    m.memory.write_u32(CODE + 4, 0x91000508).unwrap();
    m.memory.write_u32(CODE + 8, 0x17fffffe).unwrap();
    let reg = m.cpu.x[8];
    assert_eq!(m.try_unobserved_core::<true>(3).unwrap(), 3);
    assert_eq!(m.cpu.x[8], reg + 2);
    assert_eq!(m.decoded_blocks.as_ref().unwrap().steps, 0);
    while m.steps < until {
        assert_eq!(m.try_unobserved_core::<true>(96).unwrap(), 96);
    }
    let old = m.decoded_blocks.as_ref().unwrap().steps;
    assert_eq!(m.try_unobserved_core::<true>(15).unwrap(), 15);
    assert!(m.decoded_blocks.as_ref().unwrap().steps > old);
}
#[test]
fn sampled_coverage_counts_completed_blocks_only_when_enabled() {
    for enabled in [false, true] {
        let mut machine = make(&[0x91000442, 0x91000442, 0x17fffffe], enabled, true);
        machine.begin_callback_pc_bins();
        assert_eq!(machine.try_unobserved_slice(9).unwrap(), 9);
        let report = machine
            .finish_callback_pc_bins(std::time::Duration::from_secs(2))
            .unwrap();
        if enabled {
            assert!(report.contains("decoded_steps=9 decoded_pct=100.0"));
            assert!(report.contains("decoded_validated_hits=2 decoded_compiles=1"));
        } else {
            assert!(!report.contains("decoded_steps="));
        }
    }
}
#[test]
#[ignore = "isolated, same-binary decoded-block A/B; not whole-game FPS"]
fn decoded_block_bench() {
    use std::{hint::black_box, time::Instant};
    const ITERS: u64 = 120000;
    // Generated fixture: common positive displacement GPR loads, CMP branches,
    // MOV aliases and arithmetic like the sampled main-thread bins, no game code.
    let mixes = [
        (
            "load_compare",
            vec![
                0xf9400008, 0xf9400409, 0xeb09011f, 0x54000040, 0x9100054a, 0x8b08014a, 0xaa0a03eb,
                0xb940080c, 0x8b0c016b, 0xf900002b, 0xf1000442, 0x54fffEA1, 0xd65f03c0,
            ],
        ),
        (
            "integer_control",
            vec![
                0x91000408, 0x8b080108, 0xaa0803e9, 0xca09010a, 0xeb0a013f, 0x54000040, 0x9100042b,
                0x8b0b016b, 0xf1000442, 0x54fffEE1, 0xd65f03c0,
            ],
        ),
        // Alternating eligible integer/load basic blocks and opaque floating-point
        // instructions. Includes the existing fast interpreter's B.NE loop boundary.
        (
            "mixed_fp_integer",
            vec![
                0xf9400008, 0x91000508, 0xeb08011f, 0x54000041, 0x1e602800, 0x1e604000, 0x91000529,
                0xfd400000, 0x1e602800, 0xf9000028, 0xf1000442, 0x54fffea1, 0xd65f03c0,
            ],
        ),
        (
            "short_fp_fallback",
            vec![
                0xfd400000, 0x1e602800, 0xfd000020, 0x1e604000, 0xf1000442, 0x54ffff61, 0xd65f03c0,
            ],
        ),
    ];
    for (name, words) in mixes {
        let run = |m: &mut Machine| {
            let before = m.steps;
            let start = Instant::now();
            let result = m.call_guest_callback(
                CODE,
                &[0x3040, 0x3100, black_box(ITERS)],
                &[],
                ITERS * 20 + 1024,
            );
            assert_eq!(result, Ok(0x3040), "{name}: {result:?}");
            let d = m.steps - before;
            (start.elapsed().as_secs_f64() * 1e9 / d as f64, d)
        };
        let (mut a, mut b) = (make(&words, false, true), make(&words, true, true));
        let (mut av, mut bv, mut ratios) = (Vec::new(), Vec::new(), Vec::new());
        for i in 0..11 {
            let ((ta, sa), (tb, sb)) = if i % 2 == 0 {
                (run(&mut a), run(&mut b))
            } else {
                let v = run(&mut b);
                (run(&mut a), v)
            };
            assert_eq!(sa, sb);
            assert_eq!(
                a.memory.read_bytes(0x3100, 24),
                b.memory.read_bytes(0x3100, 24)
            );
            if i > 0 {
                av.push(ta);
                bv.push(tb);
                ratios.push(ta / tb);
            }
        }
        for v in [&mut av, &mut bv, &mut ratios] {
            v.sort_by(f64::total_cmp);
        }
        let bcache = b.decoded_blocks.as_ref().unwrap();
        println!("fixture={name} ref_ns={:.3} block_ns={:.3} paired_speedup={:.3} covered={:.2}% compiled={} hits={}",(av[4]+av[5])/2.,(bv[4]+bv[5])/2.,(ratios[4]+ratios[5])/2.,100.*bcache.steps as f64/b.steps as f64,bcache.builds,bcache.hits);
    }
}

#[test]
fn generation_hits_require_current_resident_page_and_fall_back_exactly() {
    let words = [0x91000442, 0x91000442, 0x17fffffe];
    let mut m = make(&words, true, true);
    m.decoded_blocks.as_mut().unwrap().generations = true;
    m.cpu.x[2] = 0;
    let slot = (((CODE >> 2) ^ (CODE >> 11)) as usize) & (SLOTS - 1);
    let stamp = |m: &Machine| {
        m.decoded_blocks.as_ref().unwrap().slots[slot]
            .as_ref()
            .unwrap()
            .generation
    };
    assert_eq!(m.try_unobserved_slice(3).unwrap(), 3);
    let initial_stamp = stamp(&m).unwrap();
    assert_eq!(m.try_unobserved_slice(3).unwrap(), 3);
    assert_eq!(m.cpu.x[2], 4);
    assert_eq!(m.decoded_blocks.as_ref().unwrap().stamp_hits, 1);
    assert_eq!(stamp(&m), Some(initial_stamp));

    // The common resident-page register store is another writer which
    // invalidates code, even when changing only a lookahead word.
    assert!(m
        .memory
        .try_register_access(CODE + 4, 2, true, 0x91001042)
        .is_some());
    assert_eq!(m.memory.cached_instruction_generation(CODE), None);
    assert_eq!(m.try_unobserved_slice(3).unwrap(), 3);
    assert_eq!(m.cpu.x[2], 9);
    let written_stamp = stamp(&m).unwrap();
    assert_ne!(written_stamp, initial_stamp);

    // Evict the raw-code cache page with two aliases in its two-way set.
    // The decoded block may survive but must not trust the old stamp.
    for n in 1..=2 {
        let other = CODE + n * crate::memory::CODE_ALIAS_STRIDE;
        m.memory.map_region(other, PAGE_SIZE);
        m.memory.write_u32(other, 0xd503201f).unwrap();
        assert_eq!(m.memory.instruction(other), Ok(0xd503201f));
    }
    assert_eq!(m.memory.cached_instruction_generation(CODE), None);
    let old_hits = m.decoded_blocks.as_ref().unwrap().stamp_hits;
    assert_eq!(m.try_unobserved_slice(3).unwrap(), 3);
    assert_eq!(m.cpu.x[2], 14);
    assert_ne!(stamp(&m), Some(written_stamp));
    assert_eq!(m.decoded_blocks.as_ref().unwrap().stamp_hits, old_hits);

    // Replace the entire public GuestMemory with another fresh cache.
    // Globally unique stamps must never alias the prior memory's page.
    let old_stamp = stamp(&m).unwrap();
    let mut fresh = GuestMemory::new();
    fresh.map_region(CODE, PAGE_SIZE);
    for (i, w) in [words[0], 0x91000842, words[2]].into_iter().enumerate() {
        fresh.write_u32(CODE + 4 * i as u64, w).unwrap();
    }
    m.memory = fresh;
    assert_eq!(m.try_unobserved_slice(3).unwrap(), 3);
    assert_eq!(m.cpu.x[2], 17);
    assert_ne!(stamp(&m), Some(old_stamp));
}

#[test]
fn generation_partial_owner_and_scratch_revocation_keep_byte_fallback() {
    let mut m = make(&[0x91000442, 0x91000442, 0x17fffffe], true, true);
    m.decoded_blocks.as_mut().unwrap().generations = true;
    // A materialized but partially mapped page can still execute a bounded
    // exact-byte block, but cannot obtain a full-page generation.
    let address = 0x9000;
    m.memory.map_region(address, 64);
    for (i, w) in [0x91000442, 0x91000442, 0x17fffffe].into_iter().enumerate() {
        m.memory.write_u32(address + 4 * i as u64, w).unwrap();
    }
    m.cpu.pc = address;
    m.cpu.x[2] = 0;
    assert_eq!(m.try_unobserved_slice(3).unwrap(), 3);
    assert_eq!(m.try_unobserved_slice(3).unwrap(), 3);
    assert_eq!(m.cpu.x[2], 4);
    assert_eq!(m.memory.cached_instruction_generation(address), None);
    assert_eq!(m.decoded_blocks.as_ref().unwrap().stamp_hits, 0);

    // Scratch owner removal invalidates an actual previously stamped page.
    let scratch = m.memory.allocate_scratch(PAGE_SIZE).unwrap();
    for (i, w) in [0x91000442, 0x91000442, 0x17fffffe].into_iter().enumerate() {
        m.memory.write_u32(scratch + 4 * i as u64, w).unwrap();
    }
    m.cpu.pc = scratch;
    assert_eq!(m.try_unobserved_slice(3).unwrap(), 3);
    let before = m.memory.cached_instruction_generation(scratch).unwrap();
    // A second partial mapping survives revocation, but the old page bytes
    // and instruction-cache stamp do not.
    m.memory.map_region(scratch, 64);
    m.memory.release_scratch(scratch);
    assert_eq!(m.memory.cached_instruction_generation(scratch), None);
    for (i, w) in [0x91000442, 0x91001042, 0x17fffffe].into_iter().enumerate() {
        m.memory.write_u32(scratch + 4 * i as u64, w).unwrap();
    }
    let old_x = m.cpu.x[2];
    assert_eq!(m.try_unobserved_slice(3).unwrap(), 3);
    assert_eq!(m.cpu.x[2], old_x + 5);
    assert_eq!(m.memory.cached_instruction_generation(scratch), None);
    assert_ne!(
        Some(before),
        m.memory.cached_instruction_generation(scratch)
    );
}

#[test]
fn generation_terminal_store_cannot_execute_stale_lookahead() {
    let words = [0x91000442, 0xb9000001, 0x91000442, 0xd65f03c0];
    for budget in 1..=5 {
        let (mut reference, mut stamped) = (make(&words, false, false), make(&words, true, true));
        stamped.decoded_blocks.as_mut().unwrap().generations = true;
        for m in [&mut reference, &mut stamped] {
            m.cpu.x[0] = CODE + 8;
            m.cpu.x[1] = 0x91001042;
        }
        assert_eq!(reference.run_to_exit(budget), stamped.run_to_exit(budget));
        equal(&reference, &stamped);
    }
}
