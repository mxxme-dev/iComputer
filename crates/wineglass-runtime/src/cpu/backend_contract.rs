//! Test-only backend contract for a future optional ARM64 translation engine.
//!
//! The scalar interpreter remains the oracle. The second implementation runs
//! existing fast-interpreter slots only; no host code generation or external
//! dependencies. A translated engine can implement SliceEngine and be tested
//! against identical initial states and all budget/fault/dispatch boundaries.
use super::*;

const CODE: u64 = 0x1000;
const LEAF: u64 = 0x1080;
const DATA: u64 = 0x3000;
const STACK: u64 = 0x5000;
const TOP: u64 = STACK + PAGE;
const PAGE: u64 = 4096;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Role {
    Main,
    Worker,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Boundary {
    Budget,
    Exit,
    Stub,
    Callback,
    NativeBlock,
    NativeCall,
    NativeEdge,
    Observed,
    ExclusiveState,
    Fetch,
    ScalarInstruction(u32),
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct SliceReport {
    charged: u64,
    pc: u64,
    stop: Result<Boundary, ExecError>,
}
trait SliceEngine {
    fn slice(&self, machine: &mut Machine, role: Role, requested: u32) -> SliceReport;
}

// The same explicit entry policy applies to both engines. No code bytes are
// taken as instructions until they pass the ordinary checked guest fetch.
// This initial contract deliberately excludes atomics, system, SIMD, traps,
// guest/import callbacks and observed or accelerated native entry points.
fn eligible(word: u32) -> bool {
    let mask = |m, v| word & m == v;
    let sf = word >> 31;
    let opc = word >> 29 & 3;
    // Canonical integer ALU/field instructions exercised by these fixtures.
    mask(0x1f80_0000, 0x1100_0000) // add/sub immediate
        || mask(0x1fe0_fc00, 0x0b00_0000) // unshifted add/sub register
        || mask(0x1fe0_fc00, 0x0a00_0000) // unshifted logical register
        || (mask(0x7f80_0000, 0x5280_0000) && (sf == 1 || word >> 22 & 1 == 0))
        || (mask(0x1f80_0000, 0x1300_0000) && sf == 1 && word >> 22 & 1 == 1 && opc != 3)
        || (mask(0x1f80_0000, 0x1200_0000) && sf == 1
            && decode_bitmask(word >> 22 & 1, word >> 16 & 63, word >> 10 & 63).is_some())
        || mask(0xffe0_0c00, 0x9a80_0400) // CSINC/CSET
        // Regular GPR pair and unsigned displacement loads/stores only.
        || (mask(0x3e00_0000, 0x2800_0000)
            && matches!(word >> 30, 0 | 2)
            && word >> 23 & 3 != 0)
        || mask(0x3f80_0000, 0x3900_0000)
        || mask(0x7c00_0000, 0x1400_0000) // B/BL
        || mask(0xff00_0010, 0x5400_0000)
        || mask(0x7e00_0000, 0x3400_0000)
        || mask(0x7e00_0000, 0x3600_0000)
        || mask(0xffff_fc1f, 0xd65f_0000) // RET
        || mask(0xffff_fc1f, 0xd61f_0000) // BR
        || mask(0xffff_fc1f, 0xd63f_0000) // BLR
}

fn boundary(machine: &mut Machine) -> Option<Boundary> {
    let pc = machine.cpu.pc;
    if pc == EXIT_SENTINEL {
        return Some(Boundary::Exit);
    }
    if pc == stub_callbacks::CALLBACK_RETURN || !machine.guest_callbacks.is_empty() {
        return Some(Boundary::Callback);
    }
    if machine.stub_range.contains(&pc) {
        return Some(Boundary::Stub);
    }
    if machine.trace || machine.instruction_observer.is_some() || machine.display_profile.is_some()
    {
        return Some(Boundary::Observed);
    }
    if machine
        .native_block
        .is_some_and(|(entry, _, _)| entry == pc)
    {
        return Some(Boundary::NativeBlock);
    }
    if machine.has_native_call_site(pc) {
        return Some(Boundary::NativeCall);
    }
    if machine
        .native_branch_observer
        .as_ref()
        .is_some_and(|(edges, _)| edges.iter().any(|&(from, _, _)| from == pc))
    {
        return Some(Boundary::NativeEdge);
    }
    if machine.memory.reservation.is_some() {
        return Some(Boundary::ExclusiveState);
    }
    // A code fetch failure is the existing scalar dispatcher's responsibility;
    // no fabricated instruction or advancement.
    let Ok(word) = machine.memory.instruction(pc) else {
        return Some(Boundary::Fetch);
    };
    if pc & 3 != 0 || !eligible(word) {
        return Some(Boundary::ScalarInstruction(word));
    }
    None
}

fn cap(machine: &Machine, role: Role, requested: u32) -> u64 {
    match role {
        Role::Main => {
            u64::from(requested).min(machine.next_thread_slice.saturating_sub(machine.steps))
        }
        Role::Worker => u64::from(requested), // the caller owns the worker's remaining scheduler slots
    }
}
fn run_slots(
    machine: &mut Machine,
    role: Role,
    requested: u32,
    mut slot: impl FnMut(&mut Machine, Role) -> Result<(), ExecError>,
) -> SliceReport {
    let start = machine.steps;
    let max = cap(machine, role, requested);
    let stop = loop {
        if machine.steps - start >= max {
            break Ok(Boundary::Budget);
        }
        if let Some(why) = boundary(machine) {
            break Ok(why);
        }
        let previous = machine.steps;
        if let Err(error) = slot(machine, role) {
            // The existing scalar interpreter charges a faulting instruction
            // once; no successful/failed access may charge additional slots.
            assert!(machine.steps - previous <= 1);
            break Err(error);
        }
        assert_eq!(machine.steps - previous, 1, "one admitted instruction");
    };
    SliceReport {
        charged: machine.steps - start,
        pc: machine.cpu.pc,
        stop,
    }
}

struct Scalar;
impl SliceEngine for Scalar {
    fn slice(&self, m: &mut Machine, r: Role, requested: u32) -> SliceReport {
        run_slots(m, r, requested, |m, _| {
            assert_eq!(m.step_with_memory_fault_pc()?, None);
            Ok(())
        })
    }
}
struct FastScalar;
impl SliceEngine for FastScalar {
    fn slice(&self, m: &mut Machine, r: Role, requested: u32) -> SliceReport {
        run_slots(m, r, requested, |m, role| {
            let n = match role {
                Role::Main => m.try_unobserved_core::<false>(1)?,
                Role::Worker => m.try_unobserved_core::<true>(1)?,
            };
            assert_eq!(n, 1);
            Ok(())
        })
    }
}

// Linked records of two words (type field + next pointer), genuinely walked
// by nested A64 BL/RET and stack frame pairs. No title-specific guest text.
// leaf returns 1 for a matching field, 0 otherwise.
const MAIN_WORDS: [u32; 15] = [
    0xa9bf7bfd, 0x910003fd, 0xa9bf53f3, 0xaa0003f3, 0xd2800014, 0xb40000d3, 0xaa1303e0, 0x94000019,
    0x8b000294, 0xf9400673, 0x17fffffb, 0xaa1403e0, 0xa8c153f3, 0xa8c17bfd, 0xd65f03c0,
];
const LEAF_WORDS: [u32; 6] = [
    0xa9402408, 0xd350fd0a, 0x92401d4a, 0xf1001d5f, 0x9a9f17e0, 0xd65f03c0,
];
fn write_words(memory: &mut GuestMemory, pc: u64, words: &[u32]) {
    for (i, &word) in words.iter().enumerate() {
        memory.write_u32(pc + i as u64 * 4, word).unwrap();
    }
}
fn fixture(fast: bool, nodes: usize) -> Machine {
    assert!(nodes * 16 < 4096);
    let mut memory = GuestMemory::new();
    for pc in [CODE, DATA, STACK] {
        memory.map_region(pc, PAGE);
    }
    write_words(&mut memory, CODE, &MAIN_WORDS);
    write_words(&mut memory, LEAF, &LEAF_WORDS);
    for i in 0..nodes {
        let p = DATA + i as u64 * 16;
        let ty = if i % 3 == 0 { 7 } else { 12 };
        memory.write_u64(p, (ty << 16) | 0xab).unwrap();
        memory
            .write_u64(p + 8, if i + 1 == nodes { 0 } else { p + 16 })
            .unwrap();
    }
    let mut cpu = CpuState::new(CODE, TOP);
    for i in 0..31 {
        cpu.x[i] = (i as u64 + 1) * 0x102030405;
    }
    for i in 0..32 {
        cpu.fp[i] = i as u64 * 0x12345678;
        cpu.fp_hi[i] = !(i as u64);
    }
    cpu.x[0] = if nodes == 0 { 0 } else { DATA };
    cpu.x[30] = EXIT_SENTINEL;
    cpu.n = true;
    cpu.c = true;
    cpu.v = true;
    let mut m = Machine::new(cpu, memory, StubRegistry::new(), vec![]);
    m.fast_instruction_slice = fast;
    m.fast_worker_slice = fast;
    m.fast_pair_probe = fast;
    m.fast_gc_scan = false;
    m.fast_audio_dsp = false;
    m.decoded_blocks = None;
    m.next_thread_slice = u64::MAX;
    m
}
fn same(a: &Machine, b: &Machine) {
    // All architectural state including raw FP upper lanes/environment/NZCV.
    assert_eq!(format!("{:?}", a.cpu), format!("{:?}", b.cpu));
    assert_eq!(a.steps, b.steps);
    assert_eq!(a.next_thread_slice, b.next_thread_slice);
    assert_eq!(a.memory.reservation, b.memory.reservation);
    for p in [CODE, DATA, STACK] {
        assert_eq!(
            a.memory.read_bytes(p, PAGE as usize),
            b.memory.read_bytes(p, PAGE as usize)
        );
    }
}
fn compare_with(
    a: &mut Machine,
    b: &mut Machine,
    role: Role,
    budget: u32,
    candidate: &impl SliceEngine,
) -> SliceReport {
    let ra = Scalar.slice(a, role, budget);
    let rb = candidate.slice(b, role, budget);
    assert_eq!(ra, rb);
    same(a, b);
    assert!(ra.charged <= u64::from(budget));
    ra
}
fn both(a: &mut Machine, b: &mut Machine, role: Role, budget: u32) -> SliceReport {
    compare_with(a, b, role, budget, &FastScalar)
}

#[test]
fn traversal_matches_all_small_entry_and_return_budget_cuts() {
    for role in [Role::Main, Role::Worker] {
        for nodes in [0, 1, 7, 23] {
            for first in 0..=45 {
                let (mut a, mut b) = (fixture(false, nodes), fixture(true, nodes));
                let saved = [a.cpu.x[19], a.cpu.x[20], a.cpu.x[29], a.cpu.x[30]];
                let initial_fp = a.cpu.fp;
                let initial_hi = a.cpu.fp_hi;
                let r = both(&mut a, &mut b, role, first);
                if r.stop == Ok(Boundary::Budget) {
                    for lim in [1, 2, 7, 3, 11, 8, 2, 19, 256, 256] {
                        let r = both(&mut a, &mut b, role, lim);
                        if r.stop != Ok(Boundary::Budget) {
                            assert_eq!(r.stop, Ok(Boundary::Exit));
                            break;
                        }
                    }
                }
                assert_eq!(a.cpu.pc, EXIT_SENTINEL);
                assert_eq!(a.cpu.x[0], (nodes as u64 + 2) / 3);
                assert_eq!(a.cpu.sp, TOP);
                assert_eq!([a.cpu.x[19], a.cpu.x[20], a.cpu.x[29], a.cpu.x[30]], saved);
                assert_eq!(a.cpu.fp, initial_fp);
                assert_eq!(a.cpu.fp_hi, initial_hi);
            }
        }
    }
}

#[test]
fn budget_zero_scheduler_and_worker_quantum_stop_before_next_word() {
    let (mut a, mut b) = (fixture(false, 7), fixture(true, 7));
    for m in [&mut a, &mut b] {
        m.next_thread_slice = m.steps + 3;
    }
    assert_eq!(both(&mut a, &mut b, Role::Main, 0).charged, 0);
    let r = both(&mut a, &mut b, Role::Main, 128);
    assert_eq!(
        (r.charged, r.pc, r.stop),
        (3, CODE + 12, Ok(Boundary::Budget))
    );
    let r = both(&mut a, &mut b, Role::Main, 99);
    assert_eq!(r.charged, 0);
    // Worker uses only the explicitly supplied remaining scheduling slots,
    // not the main deadline. Real scheduling remains outside the adapter.
    let r = both(&mut a, &mut b, Role::Worker, 2);
    assert_eq!((r.charged, r.pc), (2, CODE + 20));
}

fn forbidden_native(_: &mut CpuState, _: &GuestMemory) -> Option<u32> {
    panic!("native block crossed")
}
fn forbidden_call(_: u64, _: &mut CpuState, _: &mut GuestMemory) -> bool {
    panic!("native call crossed")
}
fn forbidden_edge(_: u64, _: &CpuState, _: &mut GuestMemory) {
    panic!("native edge crossed")
}
fn forbidden_observation(_: &CpuState, _: &GuestMemory) {
    panic!("observed code crossed")
}

#[test]
fn never_cross_callbacks_stubs_native_hooks_or_atomic_system_instructions() {
    for why in [
        Boundary::Exit,
        Boundary::Stub,
        Boundary::Callback,
        Boundary::NativeBlock,
        Boundary::NativeCall,
        Boundary::NativeEdge,
        Boundary::Observed,
        Boundary::ExclusiveState,
    ] {
        let (mut a, mut b) = (fixture(false, 7), fixture(true, 7));
        for m in [&mut a, &mut b] {
            match why {
                Boundary::Exit => m.cpu.pc = EXIT_SENTINEL,
                Boundary::Stub => {
                    m.stub_range = 0x7000..=0x7fff;
                    m.cpu.pc = 0x7000;
                }
                Boundary::Callback => m.cpu.pc = stub_callbacks::CALLBACK_RETURN,
                Boundary::NativeBlock => m.native_block = Some((CODE, 1, forbidden_native)),
                Boundary::NativeCall => {
                    m.native_calls = Some((vec![CODE], Box::new(forbidden_call)))
                }
                Boundary::NativeEdge => {
                    m.native_branch_observer =
                        Some((vec![(CODE, 0, CODE + 4)], Box::new(forbidden_edge)))
                }
                Boundary::Observed => m.set_instruction_observer(Some(forbidden_observation)),
                Boundary::ExclusiveState => m.memory.reservation = Some((DATA, 8)),
                _ => unreachable!(),
            }
        }
        let r = both(&mut a, &mut b, Role::Main, 128);
        assert_eq!((r.charged, r.stop), (0, Ok(why)));
    }
    // SVC, BRK, LDAXR, STLXR, DMB, WFE, MRS TPIDR, and unsupported word.
    for word in [
        0xd4001001, 0xd43e0000, 0x885ffd09, 0x880afc09, 0xd5033bbf, 0xd503205f, 0xd53bd040, 0,
    ] {
        let (mut a, mut b) = (fixture(false, 7), fixture(true, 7));
        for m in [&mut a, &mut b] {
            m.memory.write_u32(CODE + 4, word).unwrap();
        }
        let r = both(&mut a, &mut b, Role::Main, 128);
        assert_eq!(
            (r.charged, r.pc, r.stop),
            (1, CODE + 4, Ok(Boundary::ScalarInstruction(word)))
        );
    }
    // BL instruction must not cross a native hook registered at the actual call site.
    let (mut a, mut b) = (fixture(false, 7), fixture(true, 7));
    for m in [&mut a, &mut b] {
        m.native_calls = Some((vec![CODE + 28], Box::new(forbidden_call)));
    }
    let r = both(&mut a, &mut b, Role::Main, 128);
    assert_eq!((r.pc, r.stop), (CODE + 28, Ok(Boundary::NativeCall)));
    let (mut a, mut b) = (fixture(false, 7), fixture(true, 7));
    for m in [&mut a, &mut b] {
        m.set_indexed_native_calls(vec![CODE + 28, CODE + 28], Box::new(forbidden_call));
    }
    let r = both(&mut a, &mut b, Role::Main, 128);
    assert_eq!((r.pc, r.stop), (CODE + 28, Ok(Boundary::NativeCall)));
}

#[test]
fn checked_pair_faults_and_instruction_mutation_keep_exact_state() {
    for role in [Role::Main, Role::Worker] {
        // Two-word LDP fault at second lane, and STP partial first lane followed by
        // fault on second. Original scalar's exact architectural/fault state is oracle.
        for word in [0xa9402408, 0xa9002408] {
            let (mut a, mut b) = (fixture(false, 7), fixture(true, 7));
            for m in [&mut a, &mut b] {
                m.cpu.pc = LEAF;
                m.cpu.x[0] = DATA + PAGE - 8;
                m.memory.write_u32(LEAF, word).unwrap();
            }
            let saved = [a.cpu.x[8], a.cpu.x[9]];
            let r = both(&mut a, &mut b, role, 16);
            assert_eq!(r.charged, 1);
            if word == 0xa9002408 {
                assert_eq!(a.memory.read_u64(DATA + PAGE - 8), Ok(saved[0]));
            } else {
                assert_eq!([a.cpu.x[8], a.cpu.x[9]], saved);
            }
            assert!(matches!(r.stop,Err(ExecError::GuestMemoryFault{pc:LEAF,
                error:MemoryError::Unmapped{addr,len:8},..}) if addr==DATA+PAGE));
        }
    }
    let (mut a, mut b) = (fixture(false, 7), fixture(true, 7));
    let r = both(&mut a, &mut b, Role::Main, 1);
    assert_eq!(r.pc, CODE + 4);
    // Replace a previously fetched instruction, then force return from its new value.
    for m in [&mut a, &mut b] {
        m.memory.write_u32(CODE + 4, 0xd2800540).unwrap();
    }
    assert_eq!(both(&mut a, &mut b, Role::Main, 1).charged, 1);
    assert_eq!(a.cpu.x[0], 42);
    // Mapping revocation is a real fetch boundary; scalar dispatcher then faults.
    for m in [&mut a, &mut b] {
        let scratch = m.memory.allocate_scratch(PAGE).unwrap();
        m.memory.write_u32(scratch, 0x91000442).unwrap();
        m.cpu.pc = scratch;
        let _ = m.memory.instruction(scratch).unwrap();
        m.memory.release_scratch(scratch);
    }
    let r = both(&mut a, &mut b, Role::Main, 4);
    assert_eq!((r.charged, r.stop), (0, Ok(Boundary::Fetch)));
    assert_eq!(a.step_with_memory_fault_pc(), b.step_with_memory_fault_pc());
    same(&a, &b);
}

#[test]
fn actual_pthread_scheduler_owns_yield_resume_and_shared_memory() {
    let (mut a, mut b) = (fixture(false, 7), fixture(true, 7));
    const THREAD_PTR: u64 = DATA + 0x800;
    const COUNTER: u64 = DATA + 0x810;
    const ENTRY: u64 = CODE + 0x100;
    for m in [&mut a, &mut b] {
        // Worker really updates shared memory and returns through EXIT_SENTINEL.
        write_words(
            &mut m.memory,
            ENTRY,
            &[0xf9400002, 0x91000442, 0xf9000002, 0xd2800000, 0xd65f03c0],
        );
        m.memory.write_u64(COUNTER, 41).unwrap();
        m.pthread_call(
            "pthread_create",
            [THREAD_PTR, 0, ENTRY, COUNTER, 0, 0, 0, 0],
            CODE,
        )
        .unwrap();
        assert_eq!(m.cpu.x[0], 0);
        m.cpu.x[0] = DATA;
        m.next_thread_slice = m.steps + 2;
    }
    let r = both(&mut a, &mut b, Role::Main, 128);
    assert_eq!((r.charged, r.stop), (2, Ok(Boundary::Budget)));
    let main = format!("{:?}", a.cpu);
    a.pump_pthreads().unwrap();
    b.pump_pthreads().unwrap();
    assert_eq!(format!("{:?}", a.cpu), main);
    same(&a, &b);
    assert_eq!(a.memory.read_u64(COUNTER), Ok(42));
    // Advance only after scheduler relinquishes and assigns the next slice.
    for m in [&mut a, &mut b] {
        m.next_thread_slice = m.steps + 2;
    }
    assert_eq!(both(&mut a, &mut b, Role::Main, 128).charged, 2);
}

#[test]
fn branch_can_land_on_boundary_but_never_consume_it_or_hide_null_target() {
    let (mut a, mut b) = (fixture(false, 1), fixture(true, 1));
    for m in [&mut a, &mut b] {
        m.stub_range = 0x7000..=0x7fff;
        m.memory.write_u32(CODE, 0x14001800).unwrap(); // B 0x7000
    }
    let r = both(&mut a, &mut b, Role::Main, 100);
    assert_eq!((r.charged, r.pc, r.stop), (1, 0x7000, Ok(Boundary::Stub)));
    let r = both(&mut a, &mut b, Role::Main, 100);
    assert_eq!(r.charged, 0);

    let (mut a, mut b) = (fixture(false, 1), fixture(true, 1));
    for m in [&mut a, &mut b] {
        m.memory.write_u32(CODE, 0xd65f03c0).unwrap();
        m.cpu.x[30] = 0;
    }
    let r = both(&mut a, &mut b, Role::Main, 100);
    assert_eq!(r.charged, 1);
    assert!(matches!(
        r.stop,
        Err(ExecError::GuestNullControlTransfer {
            source_pc: CODE,
            ..
        })
    ));

    // The branch observer on a real leaf RET is handed back intact.
    let (mut a, mut b) = (fixture(false, 1), fixture(true, 1));
    for m in [&mut a, &mut b] {
        m.native_branch_observer = Some((
            vec![(LEAF + 20, 0xd65f03c0, CODE + 32)],
            Box::new(forbidden_edge),
        ));
    }
    let r = both(&mut a, &mut b, Role::Main, 100);
    assert_eq!((r.pc, r.stop), (LEAF + 20, Ok(Boundary::NativeEdge)));
}
