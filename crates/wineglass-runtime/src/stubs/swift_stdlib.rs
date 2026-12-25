//! Small Swift runtime entry points with concrete semantics, not zero stubs.
use super::{stub_handler, StubOutcome, StubRegistry};
use crate::memory::GuestMemory;
const MAX_RANDOM: u64 = 16 * 1024 * 1024;
fn random(mem: &mut GuestMemory, dst: u64, count: u64) -> StubOutcome {
    if count == 0 {
        return StubOutcome::Return(0);
    }
    if count > MAX_RANDOM || dst == 0 || dst.checked_add(count).is_none() {
        return StubOutcome::Exit(134);
    }
    let mut bytes = vec![0u8; count as usize];
    if getrandom::fill(&mut bytes).is_err() || mem.write_contiguous_bytes(dst, &bytes).is_err() {
        eprintln!("[Swift] could not fill random guest buffer");
        return StubOutcome::Exit(134);
    }
    StubOutcome::Return(0)
}
pub(super) fn install(reg: &mut StubRegistry) {
    // Swift's documented system RNG fills the caller's buffer and cannot silently fail.
    reg.register(
        "swift_stdlib_random",
        stub_handler(|a, mem, _| random(mem, a.args[0], a.args[1])),
    );
    // These are nonreturning runtime traps, never return null or pretend success.
    for name in ["swift_deletedMethodError", "swift_unexpectedError"] {
        reg.register(
            name,
            stub_handler(move |_, _, _| {
                eprintln!("[Swift] fatal guest runtime operation: {name}");
                StubOutcome::Exit(134)
            }),
        );
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn stdlib_random_fills_guest_bytes_and_rejects_unmapped() {
        let mut m = GuestMemory::new();
        m.map_region(0x10000, 0x1000);
        assert_eq!(random(&mut m, 0x10000, 64), StubOutcome::Return(0));
        let a = m.read_bytes(0x10000, 64).unwrap();
        assert_eq!(random(&mut m, 0x10000, 64), StubOutcome::Return(0));
        let b = m.read_bytes(0x10000, 64).unwrap();
        assert_ne!(a, b);
        assert_eq!(random(&mut m, 0, 64), StubOutcome::Exit(134));
        assert_eq!(random(&mut m, 0x20000, 64), StubOutcome::Exit(134));
        assert_eq!(random(&mut m, 0, 0), StubOutcome::Return(0));
    }
}
