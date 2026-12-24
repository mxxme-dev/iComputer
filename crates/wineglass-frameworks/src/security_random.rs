//! Security.framework's default generator. Do not claim success for an unfilled
//! buffer or substitute a predictable generator if host entropy is unavailable.
use crate::{GuestMemory, StubOutcome, StubRegistry};
use wineglass_runtime::stubs::stub_handler;

const PARAM: i32 = -50; // errSecParam
const UNAVAILABLE: i32 = -25291; // errSecNotAvailable

fn copy_with(
    m: &mut GuestMemory,
    generator: u64,
    len: u64,
    dst: u64,
    mut fill: impl FnMut(&mut [u8]) -> Result<(), ()>,
) -> i32 {
    if generator != 0 || (len != 0 && (dst == 0 || !m.is_mapped(dst, len))) {
        return PARAM;
    }
    let mut buffer = [0u8; 1024];
    let mut offset = 0u64;
    while offset < len {
        let n = (len - offset).min(buffer.len() as u64) as usize;
        if fill(&mut buffer[..n]).is_err() {
            return UNAVAILABLE;
        }
        if m.write_bytes(dst + offset, &buffer[..n]).is_err() {
            return PARAM;
        }
        offset += n as u64;
    }
    0
}

pub(super) fn install(reg: &mut StubRegistry) {
    // No OS keychain is exposed to the guest. Report the unavailable service
    // explicitly, and never return success or a fabricated credential.
    for name in ["SecItemCopyMatching", "SecItemAdd"] {
        reg.register(
            name,
            stub_handler(|a, m, _| {
                if a.args[1] != 0 && m.write_u64(a.args[1], 0).is_err() {
                    return StubOutcome::Return(PARAM as u32 as u64);
                }
                StubOutcome::Return(UNAVAILABLE as u32 as u64)
            }),
        );
    }
    for name in ["SecItemUpdate", "SecItemDelete"] {
        reg.register(
            name,
            stub_handler(|_, _, _| StubOutcome::Return(UNAVAILABLE as u32 as u64)),
        );
    }
    // The exported constant is data containing NULL, not a callable import.
    reg.register_data_word_u32("kSecRandomDefault", 0);
    reg.register(
        "SecRandomCopyBytes",
        stub_handler(|a, m, _| {
            let rc = copy_with(m, a.args[0], a.args[1], a.args[2], |bytes| {
                getrandom::fill(bytes).map_err(|_| ())
            });
            StubOutcome::Return(rc as u32 as u64)
        }),
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn security_random_mapped_bounds_error_and_real_registration() {
        let mut m = GuestMemory::new();
        m.map_region(0x1000, 0x1000);
        m.write_bytes(0x1000, &[0x5a; 1100]).unwrap();
        // Deterministic test-only fixture checks both chunk boundaries without
        // making any assertion about what a genuine random output looks like.
        assert_eq!(
            copy_with(&mut m, 0, 1050, 0x1001, |b| {
                b.fill(0x61);
                Ok(())
            }),
            0
        );
        assert_eq!(m.read_u8(0x1000).unwrap(), 0x5a);
        assert_eq!(m.read_bytes(0x1001, 1050).unwrap(), vec![0x61; 1050]);
        assert_eq!(m.read_u8(0x1001 + 1050).unwrap(), 0x5a);
        assert_eq!(copy_with(&mut m, 0, 4, 0x1001, |_| Err(())), UNAVAILABLE);
        assert_eq!(copy_with(&mut m, 1, 1, 0x1001, |_| panic!()), PARAM);
        assert_eq!(copy_with(&mut m, 0, 4, 0x1fff, |_| panic!()), PARAM);
        let mut r = StubRegistry::new();
        install(&mut r);
        assert_eq!(r.data_word_u32("_kSecRandomDefault"), Some(0));
        assert_eq!(
            r.dispatch(
                "_SecRandomCopyBytes",
                [0, 32, 0x1020, 0, 0, 0, 0, 0],
                0,
                0,
                0,
                &mut m
            ),
            Some(StubOutcome::Return(0))
        );
        assert_eq!(
            r.dispatch(
                "_SecRandomCopyBytes",
                [0, 0, 0, 0, 0, 0, 0, 0],
                0,
                0,
                0,
                &mut m
            ),
            Some(StubOutcome::Return(0))
        );
    }
}
