//! Scoped opaque existential metadata for the compiler-emitted FirebaseSessions
//! SettingsCacheClient protocol, used as FIRAllocatedUnfairLock's value argument.
//! Swift ABI Metadata.h (TargetExistentialTypeMetadata) and MetadataValues.h:
//! three inline buffer words, dynamic type, and one real conformance witness.
//! Only inline copyable payloads are supported; boxed values and enum/buffer
//! witnesses trap instead of pretending to have full Swift existential runtime.
use super::{descriptor_name, module_is_firebase, relative};
use crate::{GuestCallback, GuestCallbackResult, StubOutcome};
use std::collections::HashMap;
use wineglass_runtime::GuestMemory;

#[derive(Default)]
pub(super) struct SettingsMetadataCache(std::sync::Mutex<HashMap<u64, u64>>);

fn identify(mem: &GuestMemory, addr: u64, name: &[u8]) -> Option<(u64, u64)> {
    // Two indirect symbolic context refs with an opaque existential argument:
    // FIRAllocatedUnfairLock<any SettingsCacheClient>.
    if name.len() != 14 || name[0] != 2 || name[5] != b'y' || name[6] != 2 || &name[11..] != b"_pG"
    {
        return None;
    }
    let lock = mem.read_u64(relative(mem, addr.checked_add(1)?)?).ok()?;
    let proto = mem.read_u64(relative(mem, addr.checked_add(7)?)?).ok()?;
    if mem.read_u32(lock).ok()? != 0x800000d0
        || descriptor_name(mem, lock).as_deref() != Some("FIRAllocatedUnfairLock")
        || !module_is_firebase(mem, lock)
    {
        return None;
    }
    // Real unconstrained Swift protocol descriptor, not an ObjC protocol.
    if mem.read_u32(proto).ok()? != 0x10043
        || descriptor_name(mem, proto).as_deref() != Some("SettingsCacheClient")
        || mem.read_u32(proto + 12).ok()? != 0
        || mem.read_u32(proto + 16).ok()? != 8
    {
        return None;
    }
    let parent = relative(mem, proto.checked_add(4)?)?;
    if mem.read_u32(parent).ok()? & 0x1f != 0
        || descriptor_name(mem, parent).as_deref() != Some("FirebaseSessions")
    {
        return None;
    }
    Some((lock, proto))
}
fn bind(mem: &mut GuestMemory, proto: u64) -> Option<u64> {
    wineglass_runtime::swift_existential::bind_inline_opaque(mem, Some(proto))
}
impl SettingsMetadataCache {
    pub(super) fn lookup(
        &self,
        mem: &mut GuestMemory,
        addr: u64,
        name: &[u8],
    ) -> Option<StubOutcome> {
        let (lock, proto) = identify(mem, addr, name)?;
        let accessor = relative(mem, lock.checked_add(12)?)?;
        if !mem.is_image_executable(accessor) {
            return Some(StubOutcome::Exit(134));
        }
        let mut cache = self.0.lock().unwrap();
        let existential = if let Some(&meta) = cache.get(&proto) {
            meta
        } else {
            let Some(meta) = bind(mem, proto) else {
                return Some(StubOutcome::Exit(134));
            };
            cache.insert(proto, meta);
            meta
        };
        drop(cache);
        Some(StubOutcome::GuestCallback(GuestCallback::new(
            accessor,
            [0x3f, existential, 0, 0, 0, 0, 0, 0],
            move |ret, mem| {
                let meta = ret.x[0];
                if ret.x[1] != 0x3f
                    || !mem.is_mapped(meta, 112)
                    || mem.read_u64(meta + 64).ok() != Some(lock)
                    || mem.read_u64(meta + 80).ok() != Some(existential)
                    || mem.read_u64(meta + 88).ok() != Some(16)
                    || mem.read_u64(meta + 96).ok() != Some(24)
                    || mem.read_u32(meta + 48).ok() != Some(64)
                    || meta
                        .checked_sub(8)
                        .and_then(|p| mem.read_u64(p).ok())
                        .is_none_or(|v| !mem.is_native_swift_vwt(v))
                    || meta
                        .checked_sub(16)
                        .and_then(|p| mem.read_u64(p).ok())
                        .is_none_or(|d| !mem.is_image_executable(d))
                {
                    return GuestCallbackResult::Fail(
                        "invalid SettingsCacheClient lock compiler metadata",
                    );
                }
                eprintln!("[wineglass:swift] SettingsCacheClient existential lock compiler metadata: 64-byte instance");
                GuestCallbackResult::Return(meta)
            },
        )))
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn exact_settings_existential_metadata_and_dynamic_witnesses() {
        let mut mem = GuestMemory::new();
        mem.map_region(0x10000, 0x2000);
        let (addr, slots, lock, proto, m1, m2) = (
            0x10100u64, 0x10200u64, 0x10300u64, 0x10400u64, 0x10500u64, 0x10600u64,
        );
        let mut bytes = [0u8; 14];
        bytes[0] = 2;
        bytes[1..5].copy_from_slice(&((slots as i64 - addr as i64 - 1) as i32).to_le_bytes());
        bytes[5] = b'y';
        bytes[6] = 2;
        bytes[7..11].copy_from_slice(&((slots as i64 + 8 - addr as i64 - 7) as i32).to_le_bytes());
        bytes[11..].copy_from_slice(b"_pG");
        mem.write_bytes(addr, &bytes).unwrap();
        mem.write_u64(slots, lock).unwrap();
        mem.write_u64(slots + 8, proto).unwrap();
        for (d, flag, label) in [
            (lock, 0x800000d0, "FIRAllocatedUnfairLock"),
            (proto, 0x10043, "SettingsCacheClient"),
            (m1, 0, "FirebaseCoreInternal"),
            (m2, 0, "FirebaseSessions"),
        ] {
            mem.write_u32(d, flag).unwrap();
            mem.write_u32(d + 8, 0x78).unwrap();
            mem.write_bytes(d + 0x80, format!("{label}\0").as_bytes())
                .unwrap();
        }
        mem.write_u32(lock + 4, (m1 as i64 - lock as i64 - 4) as u32)
            .unwrap();
        mem.write_u32(proto + 4, (m2 as i64 - proto as i64 - 4) as u32)
            .unwrap();
        mem.write_u32(proto + 16, 8).unwrap();
        assert_eq!(identify(&mem, addr, &bytes), Some((lock, proto)));
        // Confirm the public import routes through LockMetadataCache to the
        // actual compiler-accessor callback, rather than a nil fallback.
        let accessor = 0x11000u64;
        mem.write_u32(lock + 12, (accessor as i64 - lock as i64 - 12) as u32)
            .unwrap();
        mem.mark_image_executable(accessor, 4);
        let mut registry = crate::StubRegistry::with_builtins();
        crate::install_framework_stubs(
            &mut registry,
            std::sync::Arc::new(std::sync::Mutex::new(crate::FrameworkState::new())),
        );
        assert!(matches!(
            registry.dispatch(
                "_swift_getTypeByMangledNameInContext",
                [addr, 14, 0, 0, 0, 0, 0, 0],
                0,
                0,
                0,
                &mut mem
            ),
            Some(StubOutcome::GuestCallback(_))
        ));
        let meta = bind(&mut mem, proto).unwrap();
        let w = mem.read_u64(meta - 8).unwrap();
        assert_eq!(mem.read_u64(meta).unwrap(), 0x303);
        assert_eq!(mem.read_u32(meta + 8).unwrap(), 0x80000001);
        assert_eq!(mem.read_u32(meta + 12).unwrap(), 1);
        assert_eq!(mem.read_u64(meta + 16).unwrap(), proto);
        assert_eq!(mem.read_u64(w + 64).unwrap(), 40);
        assert_eq!(mem.read_u64(w + 72).unwrap(), 40);
        for (off, op) in [(0x10, 0xf9400929), (0x20, 0xf9401129)] {
            let code = mem.read_u64(w + off).unwrap();
            assert_eq!(mem.read_u32(code + 52).unwrap(), 0xa901a002);
            assert_eq!(mem.read_u32(code + 56).unwrap(), op);
        }
        let d = mem.read_u64(w + 8).unwrap();
        assert_eq!(mem.read_u32(d + 52).unwrap(), 0xf9400529);
        bytes[13] = b'x';
        assert!(identify(&mem, addr, &bytes).is_none());
    }
}
