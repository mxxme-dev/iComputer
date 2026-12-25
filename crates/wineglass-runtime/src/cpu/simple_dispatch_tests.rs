use super::*;

const PC: u64 = 0x1000;

fn machine() -> Machine {
    let mut m = Machine::new(
        CpuState::new(PC + 4, 0x6000),
        GuestMemory::new(),
        StubRegistry::new(),
        vec![],
    );
    m.fast_instruction_slice = true;
    m
}
fn rng(s: &mut u64) -> u64 {
    *s ^= *s << 13;
    *s ^= *s >> 7;
    *s ^= *s << 17;
    *s
}
fn read(c: &CpuState, n: u32) -> u64 {
    if n == 31 {
        0
    } else {
        c.x[n as usize]
    }
}
fn write(c: &mut CpuState, n: u32, v: u64) {
    if n != 31 {
        c.x[n as usize] = v;
    }
}
fn seed_cpu(seed: &mut u64) -> CpuState {
    let mut c = CpuState::new(PC + 4, 0x6000);
    for reg in &mut c.x {
        *reg = rng(seed);
    }
    c.x[0] = 0;
    c.x[1] = 1;
    c.x[2] = u64::MAX;
    c.x[3] = 0x8000_0000;
    c.x[4] = 0x8000_0000_0000_0000;
    c.x[5] = 0x7fff_ffff;
    c.x[6] = 0x7fff_ffff_ffff_ffff;
    for reg in &mut c.fp {
        *reg = rng(seed);
    }
    for reg in &mut c.fp_hi {
        *reg = rng(seed);
    }
    let f = rng(seed);
    (c.n, c.z, c.c, c.v) = (f & 1 != 0, f & 2 != 0, f & 4 != 0, f & 8 != 0);
    c
}
fn same(a: &CpuState, b: &CpuState, word: u32) {
    assert_eq!(format!("{a:?}"), format!("{b:?}"), "word={word:08x}");
}
#[test]
fn narrow_move_wide_matches_independent_bits_and_legacy() {
    let (mut fast, mut legacy) = (machine(), machine());
    let mut seed = 0x8a6e0021fb14f7bdu64;
    for sf in 0..=1 {
        for opc in [0, 2, 3] {
            for hw in 0..if sf == 1 { 4 } else { 2 } {
                for rd in [0, 1, 7, 30, 31] {
                    for imm in [0, 1, 0x8000, 0xffff, 0x1234] {
                        let w =
                            0x12800000 | (sf << 31) | (opc << 29) | (hw << 21) | (imm << 5) | rd;
                        let init = seed_cpu(&mut seed);
                        let mut expected = init.clone();
                        let bit = hw * 16;
                        let field = u64::from(imm) << bit;
                        let val = match opc {
                            0 => !field,
                            2 => field,
                            3 => (read(&init, rd) & !(0xffffu64 << bit)) | field,
                            _ => unreachable!(),
                        };
                        write(
                            &mut expected,
                            rd,
                            if sf == 1 { val } else { val as u32 as u64 },
                        );
                        fast.cpu = init.clone();
                        legacy.cpu = init;
                        assert!(fast.execute_simple(w, PC));
                        assert_eq!(legacy.execute_legacy(w, PC, PC + 4), Ok(()));
                        same(&fast.cpu, &expected, w);
                        same(&legacy.cpu, &expected, w);
                    }
                }
            }
        }
    }
}
#[test]
fn narrow_shifted_add_sub_matches_independent_nzcv_and_legacy() {
    let (mut fast, mut legacy) = (machine(), machine());
    let mut seed = 0x5ba79cf212a0d334u64;
    for i in 0..3840 {
        let r = rng(&mut seed);
        let sf = (i & 1) as u32;
        let sub = (i >> 1 & 1) as u32;
        let flags = (i >> 2 & 1) as u32;
        let ty = (i / 8 % 3) as u32;
        let width = if sf == 1 { 64 } else { 32 };
        let amount = if i % 3 == 0 {
            0
        } else {
            (r >> 19) as u32 % width
        };
        let rn = if i % 5 == 0 { 31 } else { (r & 31) as u32 };
        let rm = if i % 7 == 0 { 31 } else { (r >> 5 & 31) as u32 };
        let rd = if i % 11 == 0 {
            31
        } else {
            (r >> 10 & 31) as u32
        };
        let w = 0x0b000000
            | (sf << 31)
            | (sub << 30)
            | (flags << 29)
            | (ty << 22)
            | (rm << 16)
            | (amount << 10)
            | (rn << 5)
            | rd;
        let init = seed_cpu(&mut seed);
        let mut expected = init.clone();
        let mask = if sf == 1 { u64::MAX } else { u32::MAX as u64 };
        let a = read(&init, rn) & mask;
        let raw = read(&init, rm) & mask;
        let b = match ty {
            0 => raw.wrapping_shl(amount) & mask,
            1 => raw >> amount,
            _ => {
                if sf == 1 {
                    ((raw as i64) >> amount) as u64
                } else {
                    ((raw as i32) >> amount) as u32 as u64
                }
            }
        };
        let result = if sub != 0 {
            a.wrapping_sub(b) & mask
        } else {
            a.wrapping_add(b) & mask
        };
        if flags != 0 {
            let sign = 1u64 << (width - 1);
            expected.z = result == 0;
            expected.n = result & sign != 0;
            expected.c = if sub != 0 {
                a >= b
            } else {
                u128::from(a) + u128::from(b) > u128::from(mask)
            };
            let sa = a & sign != 0;
            let sb = b & sign != 0;
            let sr = result & sign != 0;
            expected.v = if sub != 0 {
                sa != sb && sa != sr
            } else {
                sa == sb && sa != sr
            };
        }
        write(&mut expected, rd, result);
        fast.cpu = init.clone();
        legacy.cpu = init;
        assert!(fast.execute_simple(w, PC), "allocated {w:08x}");
        assert_eq!(legacy.execute_legacy(w, PC, PC + 4), Ok(()));
        same(&fast.cpu, &expected, w);
        same(&legacy.cpu, &expected, w);
    }
}
#[test]
fn narrow_compare_test_branches_preserve_width_bit_and_wrapping_target() {
    let (mut fast, mut legacy) = (machine(), machine());
    let mut seed = 0xd01cad8152be1083u64;
    for sf in 0..=1 {
        for nz in 0..=1 {
            for rt in [0, 1, 2, 3, 4, 30, 31] {
                for disp in [-262144i64, -1024, -1, 0, 1, 262143] {
                    let pc = if disp > 0 { u64::MAX - 3 } else { PC };
                    let w = 0x34000000
                        | (sf << 31)
                        | (nz << 24)
                        | (((disp as u32) & 0x7ffff) << 5)
                        | rt;
                    let mut init = seed_cpu(&mut seed);
                    init.pc = pc.wrapping_add(4);
                    let mut expected = init.clone();
                    let v = read(&init, rt);
                    let zero = if sf == 1 { v == 0 } else { v as u32 == 0 };
                    if zero != (nz != 0) {
                        expected.pc = pc.wrapping_add((disp * 4) as u64);
                    }
                    fast.cpu = init.clone();
                    legacy.cpu = init;
                    assert!(fast.execute_simple(w, pc));
                    assert!(legacy.execute_branch(w, pc, pc.wrapping_add(4)));
                    same(&fast.cpu, &expected, w);
                    same(&legacy.cpu, &expected, w);
                }
            }
        }
    }
    for bit in [0, 1, 7, 15, 31, 32, 63] {
        for nz in 0..=1 {
            for rt in [0, 1, 2, 3, 4, 30, 31] {
                for disp in [-8192i64, -1024, -1, 0, 1, 8191] {
                    let pc = if disp > 0 { u64::MAX - 3 } else { PC };
                    let w = 0x36000000
                        | ((bit >> 5) << 31)
                        | (nz << 24)
                        | ((bit & 31) << 19)
                        | (((disp as u32) & 0x3fff) << 5)
                        | rt;
                    let mut init = seed_cpu(&mut seed);
                    init.pc = pc.wrapping_add(4);
                    let mut expected = init.clone();
                    if ((read(&init, rt) >> bit) & 1 != 0) == (nz != 0) {
                        expected.pc = pc.wrapping_add((disp * 4) as u64);
                    }
                    fast.cpu = init.clone();
                    legacy.cpu = init;
                    assert!(fast.execute_simple(w, pc));
                    assert!(legacy.execute_branch(w, pc, pc.wrapping_add(4)));
                    same(&fast.cpu, &expected, w);
                    same(&legacy.cpu, &expected, w);
                }
            }
        }
    }
}
#[test]
fn narrow_new_route_declines_reserved_and_extended_forms() {
    let mut fast = machine();
    for w in [
        0x32800000, 0x52c00000, 0x52e00000, 0x0b008000, 0x0bc00000, 0x8bc00000, 0x8b206000,
    ] {
        let before = fast.cpu.clone();
        assert!(!fast.execute_simple(w, PC), "reserved/extended {w:08x}");
        same(&fast.cpu, &before, w);
    }
}
#[test]
fn narrow_branch_stops_at_stub_and_preserves_null_fault_on_both_roles() {
    for worker in [false, true] {
        for target in [0u64, 0x2000] {
            let mut m = machine();
            m.cpu.pc = PC;
            m.cpu.x[0] = 0;
            m.memory.map_region(PC, 4096);
            let imm = (target as i64 - PC as i64) / 4;
            m.memory
                .write_u32(PC, 0xb4000000 | (((imm as u32) & 0x7ffff) << 5))
                .unwrap();
            m.stub_range = 0x2000..=0x2fff;
            let result = if worker {
                m.try_unobserved_core::<true>(16)
            } else {
                m.try_unobserved_core::<false>(16)
            };
            assert_eq!(m.steps, 1);
            assert_eq!(m.cpu.pc, target);
            if target == 0 {
                assert!(matches!(
                    result,
                    Err(ExecError::GuestNullControlTransfer { source_pc: PC, .. })
                ));
            } else {
                assert_eq!(result, Ok(1));
            }
        }
    }
}


#[test]
fn logical_immediate_table_matches_original_decoder_exhaustively() {
    for n in 0..=1 {
        for r in 0..64 {
            for s in 0..64 {
                assert_eq!(
                    decode_bitmask(n, r, s),
                    decode_bitmask_reference(n, r, s),
                    "n={n} r={r} s={s}",
                );
            }
        }
    }
}
