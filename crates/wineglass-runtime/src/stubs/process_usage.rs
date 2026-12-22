//! Darwin LP64 getrusage. The two POSIX process CPU timevals are supported;
//! the fourteen additional implementation-defined long fields are zero.
use super::{stub_handler, GuestMemory, StubOutcome, StubRegistry};
use std::time::Duration;

const SIZE: usize = 16 * 2 + 8 * 14;
const EIO: u32 = 5;
const EFAULT: u32 = 14;
const EINVAL: u32 = 22;
const ENOTSUP: u32 = 45;
const EOVERFLOW: u32 = 84;

fn error(errno: u32) -> StubOutcome {
    StubOutcome::ReturnWithErrno {
        value: u64::MAX,
        errno,
    }
}

fn getrusage(
    which: i32,
    dest: u64,
    mem: &mut GuestMemory,
    sample: impl FnOnce() -> Option<(Duration, Duration)>,
) -> StubOutcome {
    match which {
        0 => (),
        // Wineglass doesn't maintain guest child-process accounting. Don't
        // substitute unrelated host helper processes or claim success.
        -1 => return error(ENOTSUP),
        _ => return error(EINVAL),
    }
    if dest == 0 || !mem.is_mapped(dest, SIZE as u64) {
        return error(EFAULT);
    }
    let Some((user, system)) = sample() else {
        return error(EIO);
    };
    let mut image = [0; SIZE];
    for (offset, t) in [(0, user), (16, system)] {
        let Ok(sec) = i64::try_from(t.as_secs()) else {
            return error(EOVERFLOW);
        };
        image[offset..offset + 8].copy_from_slice(&sec.to_le_bytes());
        // Darwin arm64 timeval: signed 64-bit seconds, signed 32-bit
        // microseconds, four bytes padding.
        image[offset + 8..offset + 12].copy_from_slice(&(t.subsec_micros() as i32).to_le_bytes());
    }
    match mem.write_bytes(dest, &image) {
        Ok(()) => StubOutcome::Return(0),
        Err(_) => error(EFAULT),
    }
}

pub(super) fn install(reg: &mut StubRegistry) {
    reg.register(
        "getrusage",
        stub_handler(|a, mem, _| {
            getrusage(
                a.args[0] as i32,
                a.args[1],
                mem,
                wineglass_host::process_usage::process_cpu_times,
            )
        }),
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn writes_darwin_cpu_timevals_and_exactly_144_initialized_bytes() {
        let mut m = GuestMemory::new();
        m.map_region(0x1000, 0x1000);
        m.write_bytes(0x1100, &[0xa5; SIZE + 2]).unwrap();
        let result = getrusage(0, 0x1101, &mut m, || {
            Some((
                Duration::new(0x1_0000_0002, 123_456_789),
                Duration::new(4, 999_999_999),
            ))
        });
        assert_eq!(result, StubOutcome::Return(0));
        assert_eq!(m.read_u64(0x1101).unwrap(), 0x1_0000_0002);
        assert_eq!(m.read_u64(0x1109).unwrap(), 123_456);
        assert_eq!(m.read_u64(0x1111).unwrap(), 4);
        assert_eq!(m.read_u64(0x1119).unwrap(), 999_999);
        assert_eq!(m.read_bytes(0x1121, SIZE - 32).unwrap(), vec![0; SIZE - 32]);
        assert_eq!(m.read_u8(0x1100).unwrap(), 0xa5);
        assert_eq!(m.read_u8(0x1101 + SIZE as u64).unwrap(), 0xa5);
    }

    #[test]
    fn rejects_invalid_addresses_selectors_and_failed_samples_without_partial_output() {
        let mut m = GuestMemory::new();
        m.map_region(0x1000, 0x1000);
        let old = [0x5a; SIZE];
        m.write_bytes(0x2000 - SIZE as u64, &old).unwrap();
        for (which, dest, errno) in [
            (0, 0, EFAULT),
            (0, 0x1fff, EFAULT),
            (1, 0x1000, EINVAL),
            (-1, 0x1000, ENOTSUP),
        ] {
            assert_eq!(
                getrusage(which, dest, &mut m, || panic!("unexpected host sample")),
                error(errno)
            );
        }
        let dest = 0x2000 - SIZE as u64;
        assert_eq!(getrusage(0, dest, &mut m, || None), error(EIO));
        assert_eq!(
            getrusage(0, dest, &mut m, || Some((
                Duration::from_secs(u64::MAX),
                Duration::ZERO
            ))),
            error(EOVERFLOW)
        );
        assert_eq!(m.read_bytes(dest, SIZE).unwrap(), old.to_vec());
    }
}
