use super::*;

fn make(words: &[u32], fast: bool) -> Machine {
    let mut m = GuestMemory::new();
    m.map_region(0x1000, 0x1000);
    m.map_region(0x3000, 0x1000);
    for (i, &v) in words.iter().enumerate() {
        m.write_u32(0x1000 + 4 * i as u64, v).unwrap();
    }
    let mut cpu = CpuState::new(0x1000, 0x3f00);
    cpu.x[0] = 0x3010;
    cpu.x[1] = 0x1234;
    cpu.x[2] = 0x54321;
    cpu.x[30] = EXIT_SENTINEL;
    let mut machine = Machine::new(cpu, m, StubRegistry::new(), vec![]);
    machine.fast_instruction_slice = fast;
    machine
}
fn check(words: &[u32], budget: u64, setup: impl Fn(&mut Machine)) {
    let (mut a, mut b) = (make(words, false), make(words, true));
    setup(&mut a);
    setup(&mut b);
    let ra = a.run_to_exit(budget);
    let rb = b.run_to_exit(budget);
    assert_eq!(ra, rb);
    assert_eq!(a.steps, b.steps);
    assert_eq!(a.memory.reservation, b.memory.reservation);
    assert_eq!(a.next_thread_slice, b.next_thread_slice);
    assert_eq!(format!("{:?}", a.cpu), format!("{:?}", b.cpu));
    for page in [0x1000, 0x3000] {
        assert_eq!(
            a.memory.read_bytes(page, 4096).unwrap(),
            b.memory.read_bytes(page, 4096).unwrap()
        );
    }
}
#[test]
fn slice_preserves_architecture_boundaries_and_errors() {
    // Loop over load / add / store / arithmetic / back-branch, with exact budget cutoffs.
    let loopcode = [0xf9400003, 0x91000463, 0xf9000003, 0x9b027c24, 0x17fffffc];
    for n in [
        0, 1, 2, 3, 4, 5, 7, 31, 32, 63, 64, 65, 191, 1024, 2047, 2048, 2049, 2891,
    ] {
        check(&loopcode, n, |_| {});
    }
    for words in [
        &[0xd65f03c0][..],
        &[0xd61f0020],
        &[0xd63f0040],
        &[0x00000000],
        &[0xf9400003],
    ] {
        for v in [0, EXIT_SENTINEL, EXIT_SENTINEL - 16, 0x2001, u64::MAX] {
            check(words, 256, |m| {
                m.cpu.x[0] = v;
                m.cpu.x[1] = v;
                m.cpu.x[2] = v;
            });
        }
    }
    // A code store changes the next fetched word even inside one slice.
    check(&[0xb9000001, 0x91000442, 0xd65f03c0], 12, |m| {
        m.cpu.x[0] = 0x1004;
        m.cpu.x[1] = 0x91000842;
    });
}
#[test]
fn slice_stays_out_of_observed_and_stub_execution() {
    let mut m = make(&[0x14000000], true);
    assert_eq!(m.try_unobserved_slice(63).unwrap(), 63);
    m.set_instruction_observer(Some(|_, _| {}));
    assert_eq!(m.try_unobserved_slice(63).unwrap(), 0);
    m.set_instruction_observer(None);
    m.trace = true;
    assert_eq!(m.try_unobserved_slice(63).unwrap(), 0);
    m.trace = false;
    m.stub_range = 0x1000..=0x2000;
    assert_eq!(m.try_unobserved_slice(63).unwrap(), 0);
    m.cpu.pc = EXIT_SENTINEL;
    assert_eq!(m.try_unobserved_slice(63).unwrap(), 0);
}

#[test]
fn exact_native_branch_observer_tracks_real_call_return_and_slice_budgets() {
    use std::sync::{Arc, Mutex};
    let words = [0x94000002, 0xd503201f, 0xd65f03c0];
    for fast in [false, true] {
        for replaced in [false, true] {
            let mut m = make(&words, fast);
            let observed = Arc::new(Mutex::new(Vec::new()));
            let output = observed.clone();
            m.native_branch_observer = Some((
                vec![
                    (0x1000, 0x94000002, 0x1008),
                    (0x1008, 0xd65f03c0, 0x1004),
                    (0x1000, 0x94000003, 0x100c),
                ],
                Box::new(move |source, cpu, _| {
                    output.lock().unwrap().push((source, cpu.pc, cpu.x[30]))
                }),
            ));
            if replaced {
                m.native_calls = Some((vec![0x1000], Box::new(|_, _, _| true)));
            }
            let before = m.memory.read_bytes(0x1000, 4096).unwrap();
            let _ = m.run_to_exit(1);
            if replaced {
                assert!(observed.lock().unwrap().is_empty());
                assert_eq!(m.cpu.pc, 0x1004);
            } else {
                assert_eq!(*observed.lock().unwrap(), vec![(0x1000, 0x1008, 0x1004)]);
                assert_eq!(m.cpu.pc, 0x1008);
                let _ = m.run_to_exit(2);
                assert_eq!(
                    *observed.lock().unwrap(),
                    vec![(0x1000, 0x1008, 0x1004), (0x1008, 0x1004, 0x1004)]
                );
                assert_eq!(m.cpu.pc, 0x1004);
            }
            assert_eq!(m.memory.read_bytes(0x1000, 4096).unwrap(), before);
        }
    }
}

#[test]
fn short_back_edges_stay_in_slice_unless_bulk_loop_is_possible() {
    for (branch, first, len) in [(0x54ff_ff81, 0xf940_27ea, 5), (0x54ff_ff61, 0x3940_014c, 6)] {
        let mut words = vec![0x9100_0400; len];
        words[len - 2] = 0xf100_0421;
        words[len - 1] = branch;
        for budget in [len - 1, len, len + 1, 2 * len, 257] {
            check(&words, budget as u64, |m| m.cpu.x[1] = 2);
        }
        let mut m = make(&words, true);
        m.cpu.x[1] = 2;
        assert_eq!(
            m.try_unobserved_slice(2 * len as u32).unwrap(),
            2 * len as u32
        );
        assert_eq!(m.cpu.pc, 0x1000 + 4 * len as u64);
        m.memory.write_u32(0x1000, first).unwrap();
        m.cpu.pc -= 4;
        m.cpu.z = false;
        assert_eq!(m.try_unobserved_slice(1).unwrap(), 0);
        m.cpu.z = true;
        assert_eq!(m.try_unobserved_slice(1).unwrap(), 1);
    }
}

#[test]
fn resident_register_access_matches_scalar_on_edges_and_code_writes() {
    for size in 0..4 {
        for base in [0x3013, 0x3fff, 0x4000, 0x1008, u64::MAX - 3] {
            for reservation in [None, Some((0x3010, 8))] {
                let op = 0x3900_0001 | size << 30;
                let code = [op, op | (1 << 22) | 2, 0xd65f_03c0];
                check(&code, 3, |m| {
                    m.memory.write_u64(0x3010, 0x0123_4567_89ab_cdef).unwrap();
                    m.cpu.x[0] = base;
                    m.cpu.x[1] = 0xdead_beef_9100_0421;
                    m.memory.reservation = reservation;
                });
            }
        }
    }
}

#[test]
fn fp_pair_fast_path_matches_ordered_scalar_faults_and_writeback() {
    for op in [0x2d00_0400, 0x6d00_0400, 0x2c81_0400, 0x6d81_0400] {
        for load in [0, 1 << 22] {
            for base in [0x3013, 0x3ff8, 0x3ffc, 0x4000] {
                let code = [op | load, 0xd65f_03c0];
                let run = |fast| {
                    let mut m = make(&code, true);
                    m.fast_pair_probe = fast;
                    m.cpu.x[0] = base;
                    m.cpu.fp[0] = 0x1234_5678_89ab_cdef;
                    m.cpu.fp[1] = 0x9876_5432_1234_5678;
                    m.memory.write_u64(0x3ff8, u64::MAX).unwrap();
                    m.memory.reservation = Some((0x3ffc, 4));
                    let result = m.run_to_exit(4);
                    (
                        result,
                        m.steps,
                        format!("{:?}", m.cpu),
                        m.memory.reservation,
                        m.memory.read_bytes(0x3000, 4096).unwrap(),
                    )
                };
                assert_eq!(run(false), run(true));
            }
        }
    }
}

#[test]
fn indexed_native_sites_preserve_exact_dispatch_and_legacy_precedence() {
    // At 0x1000 the legacy hook takes precedence. At 0x1004 only indexed
    // hook handles. At 0x1008 the indexed hook declines and actual BL runs.
    let words = [0x94000004, 0x94000003, 0x94000002, 0xd503201f, 0x91000442];
    for fast in [false, true] {
        let mut m = make(&words, fast);
        m.native_calls = Some((
            vec![0x1000],
            Box::new(|_, cpu, _| {
                cpu.x[5] += 1;
                true
            }),
        ));
        let mut sites: Vec<_> = (0..1000).rev().map(|i| 0x2000 + i * 4).collect();
        sites.extend([0x1008, 0x1004, 0x1000, 0x1004]);
        m.set_indexed_native_calls(
            sites,
            Box::new(|at, cpu, _| {
                assert_ne!(at, 0x1000, "legacy successful replacement must fire first");
                assert_eq!(cpu.x[30], at + 4);
                cpu.x[6] += 1;
                at == 0x1004
            }),
        );
        assert!(m.has_native_call_site(0x1004));
        assert!(!m.has_native_call_site(0x100c));
        assert_eq!(m.try_unobserved_core::<true>(1).unwrap(), 0);
        assert_eq!((m.cpu.pc, m.steps), (0x1000, 0));
        let _ = m.run_to_exit(3);
        assert_eq!(
            (m.cpu.pc, m.steps, m.cpu.x[5], m.cpu.x[6]),
            (0x1010, 3, 1, 2)
        );
        // Reinstalling must discard old exact-site index.
        m.set_indexed_native_calls(vec![0x1010], Box::new(|_, _, _| true));
        assert!(!m.has_native_call_site(0x1004));
        assert!(m.has_native_call_site(0x1000)); // legacy remains installed
        assert!(m.has_native_call_site(0x1010));
    }
}
