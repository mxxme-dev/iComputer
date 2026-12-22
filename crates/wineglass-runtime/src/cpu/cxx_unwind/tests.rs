use super::*;
use crate::{ResolvedImport, StubRegistry, EXIT_SENTINEL, HEAP_BASE, HEAP_SIZE};
const B: u64 = 0x10000;
const CODE: u64 = B + 0x100;
const I: u64 = B + 0x1000;
const L: u64 = B + 0x2000;
const SLOT: u64 = B + 0x3000;
const TI: u64 = SLOT + 16;
const P: u64 = B + 0x5000;
const THROW: u64 = P + 16;
const BEGIN: u64 = P + 32;
const END: u64 = P + 48;
const ALLOC: u64 = P + 64;
const FP: u64 = B + 0x4700;
const LAND: u64 = CODE + 0x60;
fn bl(at: u64, to: u64) -> u32 {
    0x9400_0000 | (((to as i64 - at as i64) / 4) as u32 & 0x03ff_ffff)
}
fn w(buf: &mut [u8], pos: usize, v: u32) {
    buf[pos..pos + 4].copy_from_slice(&v.to_le_bytes())
}
fn h(buf: &mut [u8], pos: usize, v: u16) {
    buf[pos..pos + 2].copy_from_slice(&v.to_le_bytes())
}
fn fixture(compressed: bool, cleanup: bool) -> (Machine, u64) {
    let stubs = StubRegistry::with_builtins();
    let imports = [
        (P, "___gxx_personality_v0"),
        (THROW, "___cxa_throw"),
        (BEGIN, "___cxa_begin_catch"),
        (END, "___cxa_end_catch"),
        (ALLOC, "___cxa_allocate_exception"),
        (P + 80, "__ZTVN10__cxxabiv117__class_type_infoE"),
        (P + 96, "__ZTVN10__cxxabiv119__pointer_type_infoE"),
    ]
    .into_iter()
    .map(|(stub_addr, name)| ResolvedImport {
        name: name.into(),
        library: None,
        stub_addr,
        known: stubs.has_handler(name),
    })
    .collect();
    let mut m = Machine::new(
        CpuState::new(THROW, FP - 0x40),
        GuestMemory::new(),
        stubs,
        imports,
    );
    m.memory.map_region(B, 0x5000);
    m.memory.map_region(HEAP_BASE, HEAP_SIZE);
    m.memory.write_u32(B, 0xfeed_facf).unwrap();
    m.memory.write_u32(B + 4, 0x0100_000c).unwrap();
    m.memory.write_u64(TI, P + 80 + 16).unwrap();
    m.set_main_stack_bounds(B + 0x5000, 0x1000);
    // Compact v1 header, two common encodings, gxx personality slot, one
    // top-level page plus its sentinel and one LSDA index for the caller.
    let mut info = [0u8; 144];
    for (j, v) in [1, 28, 2, 36, 1, 40, 2].into_iter().enumerate() {
        w(&mut info, 4 * j, v)
    }
    w(&mut info, 28, 0x0400_0101);
    w(&mut info, 32, 0x5400_0000);
    w(&mut info, 36, 0x3008);
    for (j, v) in [0x100, 80, 64, 0x180, 0, 72, 0x140, 0x2000]
        .into_iter()
        .enumerate()
    {
        w(&mut info, 40 + 4 * j, v)
    }
    if compressed {
        w(&mut info, 80, 3);
        h(&mut info, 84, 12);
        h(&mut info, 86, 2);
        h(&mut info, 88, 20);
        w(&mut info, 92, 0);
        w(&mut info, 96, 0x01000040)
    } else {
        w(&mut info, 80, 2);
        h(&mut info, 84, 8);
        h(&mut info, 86, 2);
        w(&mut info, 88, 0x100);
        w(&mut info, 92, 0x0400_0101);
        w(&mut info, 96, 0x140);
        w(&mut info, 100, 0x5400_0000)
    }
    let mut ls = [0xff, 0x9b, 13, 1, 4, 0, 16, 32, 1, 1, 0, 0, 0, 0, 0, 0];
    if cleanup {
        ls[8] = 0
    } // action=0 with nonzero landing pad: cleanup, not catch.
    w(&mut ls, 12, (SLOT - (L + 12)) as u32);
    m.memory.write_bytes(I, &info).unwrap();
    m.memory.write_bytes(L, &ls).unwrap();
    m.memory.write_u64(SLOT, TI).unwrap();
    m.memory.write_u64(SLOT + 8, P).unwrap();
    m.register_cxx_unwind_image(B, vec![CODE..CODE + 0x80], I..I + 144, L..L + 16);
    let obj = m.call_guest_callback(ALLOC, &[8], &[], 16).unwrap() as u64;
    m.memory.write_u64(obj, 42).unwrap();
    m.cpu.x[29] = FP;
    m.cpu.x[30] = CODE + 0x40; // exact boundary: belongs to inner frame.
    m.memory.write_u64(FP, FP + 0x80).unwrap();
    m.memory.write_u64(FP + 8, CODE + 0x48).unwrap();
    for (j, v) in [101u64, 202, 303, 404].into_iter().enumerate() {
        m.memory.write_u64(FP - (j as u64 + 1) * 8, v).unwrap()
    }
    m.cpu.x[22] = EXIT_SENTINEL;
    m.cpu.x[0] = obj;
    m.cpu.x[1] = TI;
    m.auto_stub = true;
    for (j, word) in [
        bl(LAND, BEGIN),
        0xf940_0015,
        bl(LAND + 8, END),
        0xaa15_03e0,
        0xd61f_02c0,
    ]
    .into_iter()
    .enumerate()
    {
        m.memory.write_u32(LAND + j as u64 * 4, word).unwrap()
    }
    (m, obj)
}
#[test]
fn cxx_unwind_executes_the_guest_typed_landing_pad() {
    for packed in [false, true] {
        let (mut m, obj) = fixture(packed, false);
        m.step().unwrap();
        assert_eq!(m.cpu.pc, LAND);
        assert_eq!(&m.cpu.x[..2], &[obj - 32, 1]);
        assert_eq!(
            (m.cpu.x[19], m.cpu.x[20], m.cpu.fp[8], m.cpu.fp[9]),
            (101, 202, 303, 404)
        );
        assert_eq!((m.cpu.sp, m.cpu.x[29]), (FP + 16, FP + 0x80));
        assert_eq!(m.run(16).unwrap().exit_code, 42);
    }
}
#[test]
fn cxx_unwind_declines_mismatch_cleanup_unknown_frames_and_corrupt_stack_without_installing_context(
) {
    for case in 0..7 {
        let (mut m, _) = fixture(true, case == 0);
        match case {
            1 => m.cpu.x[1] = TI + 8,
            2 => w(&mut m.cxx_images[0].info, 28, 0x03000000),
            3 => {
                m.memory.write_u64(FP, FP - 16).unwrap();
            }
            4 => m.cpu.x[2] = CODE,
            5 => m.memory.write_u64(TI, P + 96 + 16).unwrap(), // exact pointer RTTI still requires an adjusted payload
            6 => w(&mut m.cxx_images[0].info, 28, 0x0500_0000), // authenticated frame unsupported
            _ => {}
        }
        let old = m.cpu.clone();
        let err = m.step().unwrap_err().to_string();
        assert!(err.contains("unwind"), "{err}");
        assert_eq!(m.cpu.x, old.x);
        assert_eq!(m.cpu.sp, old.sp);
        assert_eq!(m.cpu.fp, old.fp);
    }
}
