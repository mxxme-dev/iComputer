//! Legacy Darwin OSAtomic operations over the cooperative guest's memory.
//! Guest threads execute one instruction or stub at a time; the read-modify-write
//! is therefore indivisible with respect to other guest contexts.
use super::{stub_handler, GuestMemory, StubOutcome, StubRegistry};

fn add(mem: &mut GuestMemory, ptr: u64, delta: u32) -> Option<u64> {
    if ptr & 3 != 0 {
        return None;
    }
    let new = mem.read_u32(ptr).ok()?.wrapping_add(delta);
    mem.write_u32(ptr, new).ok()?;
    Some(u64::from(new))
}
fn add64(mem: &mut GuestMemory, ptr: u64, delta: u64) -> Option<u64> {
    if ptr & 7 != 0 {
        return None;
    }
    let new = mem.read_u64(ptr).ok()?.wrapping_add(delta);
    mem.write_u64(ptr, new).ok()?;
    Some(new)
}
fn compare_swap(mem: &mut GuestMemory, ptr: u64, old: u64, new: u64, wide: bool) -> Option<u64> {
    if wide {
        if ptr & 7 != 0 {
            return None;
        }
        if mem.read_u64(ptr).ok()? != old {
            return Some(0);
        }
        mem.write_u64(ptr, new).ok()?;
    } else {
        if ptr & 3 != 0 {
            return None;
        }
        if mem.read_u32(ptr).ok()? != old as u32 {
            return Some(0);
        }
        mem.write_u32(ptr, new as u32).ok()?;
    }
    Some(1)
}
pub(super) fn install(reg: &mut StubRegistry) {
    for (name, wide) in [
        ("OSAtomicCompareAndSwap32", false),
        ("OSAtomicCompareAndSwap32Barrier", false),
        ("OSAtomicCompareAndSwapInt", false),
        ("OSAtomicCompareAndSwapIntBarrier", false),
        ("OSAtomicCompareAndSwap64", true),
        ("OSAtomicCompareAndSwap64Barrier", true),
        ("OSAtomicCompareAndSwapLong", true),
        ("OSAtomicCompareAndSwapLongBarrier", true),
        ("OSAtomicCompareAndSwapPtr", true),
        ("OSAtomicCompareAndSwapPtrBarrier", true),
    ] {
        reg.register(
            name,
            stub_handler(move |a, mem, _| {
                compare_swap(mem, a.args[2], a.args[0], a.args[1], wide)
                    .map_or(StubOutcome::Exit(139), StubOutcome::Return)
            }),
        );
    }
    // Guest threads share the single cooperative memory execution order.
    reg.register(
        "OSMemoryBarrier",
        stub_handler(|_, _, _| StubOutcome::Return(0)),
    );

    for (name, op) in [
        ("OSAtomicAdd64", 0),
        ("OSAtomicAdd64Barrier", 0),
        ("OSAtomicIncrement64", 1),
        ("OSAtomicIncrement64Barrier", 1),
        ("OSAtomicDecrement64", 2),
        ("OSAtomicDecrement64Barrier", 2),
    ] {
        reg.register(
            name,
            stub_handler(move |a, mem, _| {
                let (ptr, delta) = match op {
                    1 => (a.args[0], 1),
                    2 => (a.args[0], u64::MAX),
                    _ => (a.args[1], a.args[0]),
                };
                add64(mem, ptr, delta).map_or(StubOutcome::Exit(139), StubOutcome::Return)
            }),
        );
    }

    for (name, op) in [
        ("OSAtomicIncrement32", 1),
        ("OSAtomicIncrement32Barrier", 1),
        ("OSAtomicDecrement32", 2),
        ("OSAtomicDecrement32Barrier", 2),
        ("OSAtomicAdd32", 3),
        ("OSAtomicAdd32Barrier", 3),
    ] {
        reg.register(
            name,
            stub_handler(move |a, mem, _| {
                let (ptr, delta) = match op {
                    1 => (a.args[0], 1),
                    2 => (a.args[0], u32::MAX),
                    _ => (a.args[1], a.args[0] as u32),
                };
                add(mem, ptr, delta).map_or(StubOutcome::Exit(139), StubOutcome::Return)
            }),
        );
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn osatomic_64_and_compare_exchange() {
        let mut m = GuestMemory::new();
        m.map_region(0x1000, 4096);
        m.write_u64(0x1000, u64::MAX).unwrap();
        assert_eq!(add64(&mut m, 0x1000, 2), Some(1));
        assert_eq!(compare_swap(&mut m, 0x1000, 0, 9, true), Some(0));
        assert_eq!(compare_swap(&mut m, 0x1000, 1, 9, true), Some(1));
        assert_eq!(m.read_u64(0x1000).unwrap(), 9);
        assert_eq!(compare_swap(&mut m, 0x1000, 9, 3, false), Some(1));
        assert_eq!(m.read_u64(0x1000).unwrap(), 3);
        assert_eq!(compare_swap(&mut m, 0x1001, 3, 7, false), None);
    }
    #[test]
    fn osatomic_mutates_and_returns_new_value() {
        let mut r = StubRegistry::new();
        install(&mut r);
        let mut m = GuestMemory::new();
        m.map_region(0x1000, 4096);
        m.write_u32(0x1000, 2).unwrap();
        assert_eq!(
            r.dispatch(
                "OSAtomicIncrement32Barrier",
                [0x1000, 0, 0, 0, 0, 0, 0, 0],
                0,
                0,
                0,
                &mut m
            ),
            Some(StubOutcome::Return(3))
        );
        assert_eq!(
            r.dispatch(
                "OSAtomicDecrement32Barrier",
                [0x1000, 0, 0, 0, 0, 0, 0, 0],
                0,
                0,
                0,
                &mut m
            ),
            Some(StubOutcome::Return(2))
        );
        assert_eq!(m.read_u32(0x1000).unwrap(), 2);
        assert_eq!(add(&mut m, 0x1000, u32::MAX - 2), Some(u32::MAX as u64));
        assert_eq!(add(&mut m, 0x1000, 1), Some(0));
    }
}
