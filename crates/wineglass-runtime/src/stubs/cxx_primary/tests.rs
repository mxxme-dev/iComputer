use super::*;
use crate::stubs::StubOutcome;
use crate::{HEAP_BASE, HEAP_SIZE};

fn fixture() -> (StubRegistry, GuestMemory) {
    let mut m = GuestMemory::new();
    m.map_region(HEAP_BASE, HEAP_SIZE);
    (StubRegistry::with_builtins(), m)
}

fn call(r: &mut StubRegistry, m: &mut GuestMemory, sym: &str, a: u64) -> StubOutcome {
    r.dispatch(sym, [a, 0, 0, 0, 0, 0, 0, 0], 0, 0, 0, m)
        .unwrap()
}

fn alloc(r: &mut StubRegistry, m: &mut GuestMemory) -> u64 {
    match call(r, m, "___cxa_allocate_exception", 16) {
        StubOutcome::Return(object) => object,
        other => panic!("allocation failed: {other:?}"),
    }
}

fn commit(r: &mut StubRegistry, m: &mut GuestMemory, thread: u64, p: u64) -> Option<u64> {
    r.cxx_commit_primary(thread, m, p, 0x2100, 0, 2, 0x2200, 0x2300, 0x2400)
}

#[test]
fn primary_exact_object_lives_until_last_supported_catch() {
    let (mut r, mut m) = fixture();
    let p = alloc(&mut r, &mut m);
    let base = p - HEADER as u64;
    m.write_u64(p, 0x1234).unwrap();
    let unwind = commit(&mut r, &mut m, 7, p).unwrap();
    assert_eq!(unwind, p - 32);
    assert_eq!(m.read_u64(unwind).unwrap(), 0x434c_4e47_432b_2b00);
    for (offset, value) in [
        (8, 1),
        (16, 0x2100),
        (24, 0),
        (64, 0x2200),
        (72, 0x2300),
        (80, 0x2400),
        (88, p),
    ] {
        assert_eq!(m.read_u64(base + offset).unwrap(), value);
    }
    assert_eq!(m.read_u32(base + 60).unwrap(), 2);
    assert!(!r.cxx_end(7, &mut m), "pending is not caught");
    assert_eq!(r.cxx_begin(8, &mut m, unwind), None);
    assert_eq!(r.cxx_begin(7, &mut m, p), None);
    assert_eq!(r.cxx_begin(7, &mut m, unwind), Some(p));
    assert_eq!(m.read_u32(base + 56).unwrap(), 1);
    assert_eq!(
        m.read_u64(p).unwrap(),
        0x1234,
        "payload must survive unwinding"
    );
    assert_eq!(r.cxx_begin(7, &mut m, unwind), None, "duplicate begin");
    assert_eq!(
        call(&mut r, &mut m, "___cxa_free_exception", p),
        StubOutcome::Exit(134)
    );
    assert!(!r.cxx_end(8, &mut m));
    assert!(r.cxx_end(7, &mut m));

    // An ordinary allocation can reuse the released block exactly once. A stale
    // catch/free must not release that new owner or make overlapping allocations.
    assert_eq!(
        call(&mut r, &mut m, "_malloc", 144),
        StubOutcome::Return(base)
    );
    assert!(!r.cxx_end(7, &mut m));
    assert_eq!(
        call(&mut r, &mut m, "__cxa_free_exception", p),
        StubOutcome::Exit(134)
    );
    assert_eq!(
        call(&mut r, &mut m, "_malloc_size", base),
        StubOutcome::Return(144)
    );
    assert_ne!(
        call(&mut r, &mut m, "_malloc", 144),
        StubOutcome::Return(base)
    );
}

#[test]
fn primary_refuses_foreign_storage_nontrivial_destructors_and_nested_throws_atomically() {
    let (mut r, mut m) = fixture();
    let p = alloc(&mut r, &mut m);
    let q = alloc(&mut r, &mut m);
    let fake = match call(&mut r, &mut m, "_malloc", 144) {
        StubOutcome::Return(base) => base + HEADER as u64,
        other => panic!("ordinary allocation failed: {other:?}"),
    };
    assert_eq!(commit(&mut r, &mut m, 2, fake), None);
    assert_eq!(
        call(&mut r, &mut m, "___cxa_free_exception", fake),
        StubOutcome::Exit(134)
    );
    assert_eq!(
        call(&mut r, &mut m, "_malloc_size", fake - HEADER as u64),
        StubOutcome::Return(144)
    );
    let before = m.read_array::<HEADER>(p - HEADER as u64).unwrap();
    for (ty, destructor, selector) in [(0, 0, 1), (12, 0xbeef, 1), (12, 0, 0), (12, 0, u32::MAX)] {
        assert_eq!(
            r.cxx_commit_primary(2, &mut m, p, ty, destructor, selector, 1, 2, 3),
            None
        );
        assert_eq!(m.read_array::<HEADER>(p - HEADER as u64).unwrap(), before);
    }
    // Hidden storage isn't in the ordinary malloc ownership map.
    assert_eq!(
        call(&mut r, &mut m, "_free", p - HEADER as u64),
        StubOutcome::Return(0)
    );
    let pu = commit(&mut r, &mut m, 2, p).unwrap();
    assert_eq!(
        commit(&mut r, &mut m, 3, p),
        None,
        "same object cannot escape twice"
    );
    assert_eq!(commit(&mut r, &mut m, 2, q), None, "nested throw");
    let qu = commit(&mut r, &mut m, 3, q).unwrap();
    assert_eq!(r.cxx_begin(2, &mut m, qu), None);
    assert_eq!(r.cxx_begin(2, &mut m, pu), Some(p));
    assert_eq!(r.cxx_begin(3, &mut m, qu), Some(q));
    assert!(r.cxx_end(3, &mut m));
    assert!(r.cxx_end(2, &mut m));
}

#[test]
fn primary_detects_modified_ownership_before_freeing() {
    let (mut r, mut m) = fixture();
    let p = alloc(&mut r, &mut m);
    let base = p - HEADER as u64;
    let u = commit(&mut r, &mut m, 1, p).unwrap();
    assert_eq!(r.cxx_begin(1, &mut m, u), Some(p));
    m.write_u64(base + 8, 2).unwrap();
    assert!(
        !r.cxx_end(1, &mut m),
        "cannot discard an unmodeled reference"
    );
    m.write_u64(base + 8, 1).unwrap();
    assert!(r.cxx_end(1, &mut m));
}
