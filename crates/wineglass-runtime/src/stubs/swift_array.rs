//! Swift generic array initialization uses actual element value witnesses.
use super::{stub_handler, GuestCallback, GuestCallbackResult, StubOutcome, StubRegistry};
use crate::memory::GuestMemory;
const MAX_BYTES: u64 = 256 * 1024 * 1024;
const MAX_CALLBACK_ELEMENTS: u64 = 65536;
#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    Copy,
    TakeNoAlias,
    TakeForward,
    TakeBackward,
}
#[derive(Clone, Copy)]
struct Layout {
    stride: u64,
    size: u64,
    flags: u32,
    witness: u64,
}
fn layout(mem: &GuestMemory, metadata: u64, mode: Mode) -> Option<Layout> {
    if metadata & 7 != 0 || !mem.is_mapped(metadata, 8) {
        return None;
    }
    let vwt = mem.read_u64(metadata.checked_sub(8)?).ok()?;
    if vwt == 0 || vwt & 7 != 0 || !mem.is_mapped(vwt, 88) {
        return None;
    }
    let size = mem.read_u64(vwt + 0x40).ok()?;
    let stride = mem.read_u64(vwt + 0x48).ok()?;
    let flags = mem.read_u32(vwt + 0x50).ok()?;
    let mask = u64::from(flags & 0xff);
    if stride == 0
        || size > stride
        || stride > MAX_BYTES
        || mask > 15
        || !(mask + 1).is_power_of_two()
        || stride & mask != 0
        || flags & 0x400000 != 0
    {
        return None;
    }
    let witness = mem
        .read_u64(vwt + if mode == Mode::Copy { 0x10 } else { 0x20 })
        .ok()?;
    Some(Layout {
        stride,
        size,
        flags,
        witness,
    })
}
fn fail() -> StubOutcome {
    eprintln!("[Swift] unsupported or invalid generic array initialization");
    StubOutcome::Exit(134)
}
fn element_callback(
    dst: u64,
    src: u64,
    metadata: u64,
    l: Layout,
    idx: u64,
    left: u64,
    backward: bool,
) -> GuestCallback {
    GuestCallback::new(
        l.witness,
        [
            dst + idx * l.stride,
            src + idx * l.stride,
            metadata,
            0,
            0,
            0,
            0,
            0,
        ],
        move |_, _| {
            if left == 1 {
                return GuestCallbackResult::Return(0);
            }
            let next = if backward { idx - 1 } else { idx + 1 };
            GuestCallbackResult::Call(element_callback(
                dst,
                src,
                metadata,
                l,
                next,
                left - 1,
                backward,
            ))
        },
    )
}
fn initialize(mem: &mut GuestMemory, args: [u64; 8], mode: Mode) -> StubOutcome {
    let [dst, src, count, metadata, ..] = args;
    if count == 0 {
        return StubOutcome::Return(0);
    }
    let Some(l) = layout(mem, metadata, mode) else {
        return fail();
    };
    let Some(bytes) = l.stride.checked_mul(count).filter(|n| *n <= MAX_BYTES) else {
        return fail();
    };
    let (Some(dend), Some(send)) = (dst.checked_add(bytes), src.checked_add(bytes)) else {
        return fail();
    };
    let mask = u64::from(l.flags & 0xff);
    if (dst | src) & mask != 0 {
        return fail();
    }
    let overlaps = dst < send && src < dend;
    if overlaps
        && (matches!(mode, Mode::Copy | Mode::TakeNoAlias)
            || (mode == Mode::TakeForward && dst > src)
            || (mode == Mode::TakeBackward && dst < src))
    {
        return fail();
    }
    if dst == src {
        return StubOutcome::Return(0);
    }
    let bitwise = if mode == Mode::Copy {
        l.flags & 0x10000 == 0
    } else {
        l.flags & 0x100000 == 0
    };
    // For ordinary POD storage, copy only the value ranges, not padding beyond
    // the final element. The intervening stride bytes remain as-is in source.
    let used = (count - 1) * l.stride + l.size;
    if bitwise {
        // Strict API preflight: legacy libc memmove intentionally accepts an
        // unmapped source as a no-op, which is not valid Swift initialization.
        let copy = mem
            .read_contiguous_bytes(src, used as usize)
            .and_then(|bytes| mem.write_contiguous_bytes(dst, &bytes));
        return if copy.is_ok() {
            StubOutcome::Return(0)
        } else {
            fail()
        };
    }
    if count > MAX_CALLBACK_ELEMENTS
        || l.witness == 0
        || l.witness & 3 != 0
        || !mem.is_mapped(l.witness, 4)
        || !mem.is_mapped(dst, used)
        || !mem.is_mapped(src, used)
    {
        return fail();
    }
    let backward = mode == Mode::TakeBackward;
    StubOutcome::GuestCallback(element_callback(
        dst,
        src,
        metadata,
        l,
        if backward { count - 1 } else { 0 },
        count,
        backward,
    ))
}
pub(super) fn install(reg: &mut StubRegistry) {
    for (name, mode) in [
        ("swift_arrayInitWithCopy", Mode::Copy),
        ("swift_arrayInitWithTakeNoAlias", Mode::TakeNoAlias),
        ("swift_arrayInitWithTakeFrontToBack", Mode::TakeForward),
        ("swift_arrayInitWithTakeBackToFront", Mode::TakeBackward),
    ] {
        reg.register(
            name,
            stub_handler(move |a, mem, _| initialize(mem, a.args, mode)),
        );
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    fn fixture() -> GuestMemory {
        let mut m = GuestMemory::new();
        m.map_region(0x10000, 0x1000);
        m.write_u64(0x10100 - 8, 0x10200).unwrap();
        m.write_u64(0x10240, 8).unwrap();
        m.write_u64(0x10248, 8).unwrap();
        m.write_u32(0x10250, 7).unwrap();
        m
    }
    #[test]
    fn pod_copy_and_overlapping_take_obey_direction() {
        let mut m = fixture();
        let src = 0x10400;
        let dst = 0x10500;
        for i in 0..4 {
            m.write_u64(src + i * 8, i + 1).unwrap();
        }
        assert_eq!(
            initialize(&mut m, [dst, src, 4, 0x10100, 0, 0, 0, 0], Mode::Copy),
            StubOutcome::Return(0)
        );
        assert_eq!(m.read_u64(dst + 24).unwrap(), 4);
        assert_eq!(
            initialize(&mut m, [dst, 0x20000, 4, 0x10100, 0, 0, 0, 0], Mode::Copy),
            StubOutcome::Exit(134)
        );
        assert_eq!(
            initialize(
                &mut m,
                [src + 8, src, 3, 0x10100, 0, 0, 0, 0],
                Mode::TakeForward
            ),
            StubOutcome::Exit(134)
        );
        assert_eq!(
            initialize(
                &mut m,
                [src + 8, src, 3, 0x10100, 0, 0, 0, 0],
                Mode::TakeBackward
            ),
            StubOutcome::Return(0)
        );
        assert_eq!(m.read_u64(src + 24).unwrap(), 3);
        assert_eq!(
            initialize(&mut m, [0, 0, 0, 0, 0, 0, 0, 0], Mode::Copy),
            StubOutcome::Return(0)
        );
    }
    #[test]
    fn nonpod_copy_dispatches_actual_witness() {
        let mut m = fixture();
        m.write_u32(0x10250, 0x110007).unwrap();
        m.write_u64(0x10210, 0x10300).unwrap();
        m.write_u64(0x10220, 0x10304).unwrap();
        let StubOutcome::GuestCallback(cb) = initialize(
            &mut m,
            [0x10500, 0x10400, 2, 0x10100, 0, 0, 0, 0],
            Mode::Copy,
        ) else {
            panic!("witness required")
        };
        assert_eq!(cb.addr, 0x10300);
        assert_eq!(&cb.args[..3], &[0x10500, 0x10400, 0x10100]);
        let result = super::super::GuestCallbackReturn {
            x: [0; 8],
            fp: [0; 8],
        };
        let GuestCallbackResult::Call(next) = (cb.resume)(result, &mut m) else {
            panic!("second element")
        };
        assert_eq!(&next.args[..3], &[0x10508, 0x10408, 0x10100]);
        assert_eq!(
            (next.resume)(result, &mut m),
            GuestCallbackResult::Return(0)
        );
    }
}
