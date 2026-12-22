use wineglass_runtime::{
    CpuState, GuestMemory, Machine, ResolvedImport, StubRegistry, EXIT_SENTINEL, HEAP_BASE,
    HEAP_SIZE,
};

const ALLOC: u64 = 0x2000;
const FREE: u64 = 0x2010;
const THROW: u64 = 0x2020;
const RETHROW: u64 = 0x2030;
const BODY: u64 = 0x4000;

fn fixture() -> Machine {
    let stubs = StubRegistry::with_builtins();
    let imports = [
        (ALLOC, "___cxa_allocate_exception"),
        (FREE, "___cxa_free_exception"),
        (THROW, "___cxa_throw"),
        (RETHROW, "___cxa_rethrow"),
        (0x2040, "_malloc"),
    ]
    .into_iter()
    .map(|(stub_addr, name)| ResolvedImport {
        name: name.into(),
        library: None,
        stub_addr,
        known: stubs.has_handler(name),
    })
    .collect();
    let mut mem = GuestMemory::new();
    mem.map_region(HEAP_BASE, HEAP_SIZE);
    mem.map_region(BODY, 16);
    let mut m = Machine::new(CpuState::new(ALLOC, 0), mem, stubs, imports);
    m.auto_stub = true; // Default CLI behavior, including unimplemented imports.
    m
}

#[test]
fn guest_can_construct_an_exception_in_the_returned_storage() {
    // Tiny, standalone ARM64 constructor: store a field, read it back, return.
    let mut m = fixture();
    m.cpu.x[0] = 8;
    m.cpu.x[19] = 42;
    m.cpu.x[20] = EXIT_SENTINEL;
    m.cpu.x[30] = BODY;
    m.memory.write_u32(BODY, 0xf9000013).unwrap(); // str x19, [x0]
    m.memory.write_u32(BODY + 4, 0xf9400000).unwrap(); // ldr x0, [x0]
    m.memory.write_u32(BODY + 8, 0xd61f0280).unwrap(); // br x20
    assert_eq!(
        m.run(16).expect("constructor writes its field").exit_code,
        42
    );
}

#[test]
fn releasing_an_exception_makes_its_storage_available_again() {
    let mut m = fixture();
    // The guest heap is sparse. Reserve most of its address space (no writes)
    // so only one exception object fits; this checks cleanup, not free-list order.
    let reserve = m
        .call_guest_callback(0x2040, &[HEAP_SIZE - 2 * 1024 * 1024], &[], 8)
        .unwrap();
    assert!(reserve > 0);
    let size = 600 * 1024;
    let alloc = |m: &mut Machine| {
        let p = m.call_guest_callback(ALLOC, &[size], &[], 8).unwrap() as u64;
        assert!(p >= HEAP_BASE && p % 16 == 0 && m.memory.is_mapped(p, size));
        p
    };
    let p = alloc(&mut m);
    m.memory.write_u64(p + size - 8, 12).unwrap();
    m.call_guest_callback(FREE, &[p], &[], 8).unwrap();
    let q = alloc(&mut m);
    assert_eq!(
        m.memory.read_u64(q + size - 8).unwrap(),
        0,
        "fresh object storage"
    );
    m.memory.write_u64(q + size - 8, 37).unwrap();
    assert_eq!(m.memory.read_u64(q + size - 8).unwrap(), 37);
}

#[test]
fn impossible_exception_allocation_terminates_without_a_null_return() {
    let mut m = fixture();
    m.cpu.x[0] = u64::MAX;
    m.cpu.x[30] = BODY; // A returning allocator would reach this (uninitialized) instruction.
    assert_eq!(m.run(8).expect("out of storage terminates").exit_code, 134);
}

#[test]
fn an_unimplemented_throw_or_rethrow_stops_instead_of_resuming_after_the_call() {
    for (entry, name) in [(THROW, "__cxa_throw"), (RETHROW, "__cxa_rethrow")] {
        let mut m = fixture();
        let err = m
            .call_guest_callback(entry, &[], &[], 8)
            .expect_err("throw must not return");
        let msg = err.to_string();
        assert!(msg.contains(name) && msg.contains("unwind"), "{msg}");
    }
}
