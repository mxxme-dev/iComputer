//! Foundation's resilient UUID and Date value APIs used by the guest.
//! UUID uses secure system entropy and the RFC 4122 version/variant bits.
//! The Swift UUID tuple is 16 bytes, preserved in network byte order; its
//! canonical uppercase String is generated locally, not a fixed identifier.
use super::swift_immutable_strings::Cache;
use super::{stub_handler, GuestMemory, StubOutcome, StubRegistry};
const UNIX_TO_REFERENCE: f64 = 978307200.0; // 2001-01-01 00:00 UTC
const DATE_FUTURE: f64 = 63113904000.0; // Foundation Date.swift reference-date interval
const UUID_INIT: &str = "$s10Foundation4UUIDVACycfC";
const UUID_STRING: &str = "$s10Foundation4UUIDV10uuidStringSSvg";
const DATE_DISTANT: &str = "$s10Foundation4DateV13distantFutureACvgZ";
fn random_uuid() -> Option<[u8; 16]> {
    let mut bytes = [0u8; 16];
    getrandom::fill(&mut bytes).ok()?;
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    Some(bytes)
}
fn uuid_string(mem: &GuestMemory, addr: u64) -> Option<String> {
    use std::fmt::Write;
    let bytes = mem.read_bytes(addr, 16).ok()?;
    let mut out = String::with_capacity(36);
    for (i, b) in bytes.iter().enumerate() {
        if [4, 6, 8, 10].contains(&i) {
            out.push('-');
        }
        write!(&mut out, "{b:02X}").ok()?;
    }
    Some(out)
}
fn unix_seconds(now: std::time::SystemTime) -> f64 {
    match now.duration_since(std::time::UNIX_EPOCH) {
        Ok(duration) => duration.as_secs_f64(),
        Err(before) => -before.duration().as_secs_f64(),
    }
}
pub(super) fn install(reg: &mut StubRegistry) {
    // Actual resilient Date.init ABI: indirect result x8; interval measured
    // in seconds relative to Foundation's 2001 reference date.
    reg.register(
        "$s10Foundation4DateVACycfC",
        stub_handler(|a, mem, _| {
            let dst = a.all_regs[8];
            let reference = unix_seconds(std::time::SystemTime::now()) - UNIX_TO_REFERENCE;
            if dst == 0 || mem.write_u64(dst, reference.to_bits()).is_err() {
                return StubOutcome::Exit(134);
            }
            StubOutcome::Return(0)
        }),
    );
    // Resilient Date self in x20, Double getter returns in d0.
    reg.register(
        "$s10Foundation4DateV21timeIntervalSince1970Sdvg",
        stub_handler(|a, mem, _| {
            let src = a.all_regs[20];
            if src == 0 {
                return StubOutcome::Exit(134);
            }
            let Ok(bits) = mem.read_u64(src) else {
                return StubOutcome::Exit(134);
            };
            StubOutcome::ReturnFloat((f64::from_bits(bits) + UNIX_TO_REFERENCE).to_bits())
        }),
    );

    reg.register(
        UUID_INIT,
        stub_handler(|a, mem, _| {
            let dst = a.all_regs[8]; // resilient result is indirect via x8
            if dst == 0 || !mem.is_mapped(dst, 16) {
                return StubOutcome::Exit(134);
            }
            let Some(uuid) = random_uuid() else {
                return StubOutcome::Exit(134);
            };
            if mem.write_bytes(dst, &uuid).is_err() {
                return StubOutcome::Exit(134);
            }
            StubOutcome::Return(0)
        }),
    );
    let mut strings = Cache::default();
    reg.register(
        UUID_STRING,
        stub_handler(move |a, mem, _| {
            let Some(pair) = uuid_string(mem, a.all_regs[20]).and_then(|s| strings.encode(mem, &s))
            else {
                return StubOutcome::Exit(134);
            };
            StubOutcome::Return2(pair.0, pair.1)
        }),
    );
    reg.register(
        DATE_DISTANT,
        stub_handler(|a, mem, _| {
            let dst = a.all_regs[8]; // Date is resilient, indirect result even though payload is Double
            if dst == 0 || mem.write_u64(dst, DATE_FUTURE.to_bits()).is_err() {
                return StubOutcome::Exit(134);
            }
            StubOutcome::Return(0)
        }),
    );
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn date_epoch_and_reference_interval_are_exact() {
        use std::time::{Duration, UNIX_EPOCH};
        assert_eq!(unix_seconds(UNIX_EPOCH), 0.0);
        assert_eq!(
            unix_seconds(UNIX_EPOCH + Duration::from_secs(978307200)) - UNIX_TO_REFERENCE,
            0.0
        );
        assert_eq!(unix_seconds(UNIX_EPOCH - Duration::from_millis(1500)), -1.5);
    }
    #[test]
    fn uuid_random_version_variant_and_canonical_bytes() {
        let a = random_uuid().unwrap();
        let b = random_uuid().unwrap();
        assert_eq!(a[6] >> 4, 4);
        assert_eq!(a[8] >> 6, 2);
        assert_ne!(a, b);
        let mut m = GuestMemory::new();
        m.map_region(0x10000, 0x1000);
        m.write_bytes(
            0x10000,
            &[
                0x01, 0x23, 0x45, 0x67, 0x89, 0xab, 0x4c, 0xde, 0x81, 0x23, 0x45, 0x67, 0x89, 0xab,
                0xcd, 0xef,
            ],
        )
        .unwrap();
        assert_eq!(
            uuid_string(&m, 0x10000).as_deref(),
            Some("01234567-89AB-4CDE-8123-456789ABCDEF")
        );
        assert!(uuid_string(&m, 0).is_none());
    }
}
