use wineglass_runtime::{
    CpuState, GuestMemory, Machine, ResolvedImport, StubRegistry, HEAP_BASE, HEAP_SIZE,
};

const GROW: u64 = 0x1000;
const MALLOC: u64 = 0x1010;
const FREE: u64 = 0x1020;
const STR: u64 = 0x2000;
const LONG: u64 = 1 << 63;

fn fixture() -> Machine {
    let stubs = StubRegistry::with_builtins();
    let imports = [
        (
            GROW,
            "__ZNSt3__112basic_stringIcNS_11char_traitsIcEENS_9allocatorIcEEE9__grow_byEmmmmmm",
        ),
        (MALLOC, "_malloc"),
        (FREE, "_free"),
    ]
    .into_iter()
    .map(|(stub_addr, name)| ResolvedImport {
        stub_addr,
        name: name.into(),
        library: None,
        known: stubs.has_handler(name),
    })
    .collect();
    let mut mem = GuestMemory::new();
    mem.map_region(STR, 24);
    mem.map_region(HEAP_BASE, HEAP_SIZE);
    let mut m = Machine::new(CpuState::new(GROW, 0), mem, stubs, imports);
    m.auto_stub = true;
    m
}

fn alloc(m: &mut Machine, size: u64) -> u64 {
    let ptr = m.call_guest_callback(MALLOC, &[size], &[], 12).unwrap() as u64;
    assert!(ptr >= HEAP_BASE);
    ptr
}

#[test]
fn legacy_grow_relocates_small_binary_string_without_setting_size() {
    let mut m = fixture();
    let payload: [u8; 22] = *b"ABC\x00DEFGHIJKLMN\xffOPQRST";
    m.memory.write_bytes(STR, &payload).unwrap();
    m.memory.write_bytes(STR + 23, &[22]).unwrap();
    let unspecified_long_size = m.memory.read_u64(STR + 8).unwrap();

    assert_eq!(
        m.call_guest_callback(GROW, &[STR, 22, 1, 22, 22, 0, 0], &[], 12)
            .unwrap(),
        0
    );

    // From 22 capacity, libc++ rounds 2*22+1 up to 48 allocated bytes.
    assert_eq!(m.memory.read_u64(STR + 16).unwrap(), LONG | 48);
    assert_eq!(m.memory.read_u64(STR + 8).unwrap(), unspecified_long_size);
    let ptr = m.memory.read_u64(STR).unwrap();
    assert_eq!(m.memory.read_bytes(ptr, 22).unwrap(), payload);
    // Appending code, not the legacy grow helper, publishes the size and NUL.
    m.memory.write_bytes(ptr + 22, b"!\0").unwrap();
    m.memory.write_u64(STR + 8, 23).unwrap();
    assert_eq!(m.memory.read_bytes(ptr + 22, 2).unwrap(), b"!\0");
}

#[test]
fn legacy_grow_copies_only_prefix_and_shifted_tail_and_releases_old_long_storage() {
    let mut m = fixture();
    let old = alloc(&mut m, 48);
    m.memory
        .write_bytes(old, b"abcdefghijklmnopqrstuvwxyzABCD\0")
        .unwrap();
    m.memory.write_u64(STR, old).unwrap();
    m.memory.write_u64(STR + 8, 30).unwrap();
    m.memory.write_u64(STR + 16, LONG | 48).unwrap();

    let reuse = alloc(&mut m, 96);
    m.memory.write_bytes(reuse, &[0xcc; 96]).unwrap();
    m.call_guest_callback(FREE, &[reuse], &[], 12).unwrap();

    // Existing bytes [5,8) are removed; reserve an untouched 24-byte gap.
    assert_eq!(
        m.call_guest_callback(GROW, &[STR, 47, 5, 30, 5, 3, 24], &[], 12)
            .unwrap(),
        0
    );
    assert_eq!(m.memory.read_u64(STR).unwrap(), reuse);
    assert_eq!(m.memory.read_u64(STR + 8).unwrap(), 30);
    assert_eq!(m.memory.read_u64(STR + 16).unwrap(), LONG | 96);
    assert_eq!(m.memory.read_bytes(reuse, 5).unwrap(), b"abcde");
    assert_eq!(m.memory.read_bytes(reuse + 5, 24).unwrap(), [0xcc; 24]);
    assert_eq!(
        m.memory.read_bytes(reuse + 29, 22).unwrap(),
        b"ijklmnopqrstuvwxyzABCD"
    );
    assert_eq!(m.memory.read_bytes(reuse + 51, 1).unwrap(), [0xcc]);
    assert_eq!(alloc(&mut m, 48), old);
}

#[test]
fn impossible_growth_stops_without_changing_the_string() {
    for args in [
        [STR, 22, u64::MAX, 5, 3, 0, 0], // Capacity overflows.
        [STR, 22, 1, 5, 4, u64::MAX, 0], // Invalid erase span.
        [STR, 22, 1, 5, 5, 0, 72],       // The supplied gap cannot fit.
    ] {
        // Each invalid operation terminates its guest process.
        let mut m = fixture();
        m.memory.write_bytes(STR, b"short").unwrap();
        m.memory.write_bytes(STR + 23, &[5]).unwrap();
        let old = m.memory.read_bytes(STR, 24).unwrap();
        assert!(matches!(
            m.call_guest_callback(GROW, &args, &[], 12),
            Err(wineglass_runtime::ExecError::GuestProcessExit { status: 134, .. })
        ));
        assert_eq!(m.memory.read_bytes(STR, 24).unwrap(), old);
    }
}
