//! Narrow Swift ABI support for the weak-container Optional.
//! The struct contains one native weak word; the enumerated empty case uses
//! byte +8 as its tag; Some uses actual compiler payload witnesses rather
//! than silently losing ARC ownership. This is not a generic Swift runtime.
#[path = "swift_optional_logger.rs"]
mod optional_logger;
#[path = "swift_settings_existential.rs"]
mod settings_existential;
use std::collections::HashMap;
use wineglass_runtime::memory::GuestMemory;

#[derive(Default)]
pub(super) struct MetadataCache(
    std::sync::Arc<std::sync::Mutex<HashMap<(u64, u64), u64>>>,
    optional_logger::Cache,
);

fn relative(mem: &GuestMemory, field: u64) -> Option<u64> {
    let offset = mem.read_u32(field).ok()? as i32 as i64;
    if offset == 0 {
        return None;
    }
    field.checked_add_signed(offset)
}
fn descriptor_name(mem: &GuestMemory, descriptor: u64) -> Option<String> {
    mem.read_cstring(relative(mem, descriptor.checked_add(8)?)?, 128)
        .ok()
}
fn module_is_firebase(mem: &GuestMemory, descriptor: u64) -> bool {
    let Some(field) = descriptor.checked_add(4) else {
        return false;
    };
    let Ok(raw) = mem.read_u32(field) else {
        return false;
    };
    if raw == 0 {
        return false;
    }
    let Some(mut parent) = field.checked_add_signed((raw & !1) as i32 as i64) else {
        return false;
    };
    if raw & 1 != 0 {
        let Ok(p) = mem.read_u64(parent) else {
            return false;
        };
        parent = p;
    }
    mem.read_u32(parent).ok().is_some_and(|f| f & 0x1f == 0)
        && descriptor_name(mem, parent).as_deref() == Some("FirebaseCoreInternal")
}
fn identify(mem: &GuestMemory, name_addr: u64, name: &[u8]) -> Option<(u64, u64)> {
    // Indirect symbolic nominal type, generic argument, direct symbolic nominal type,
    // generic application, Swift.Optional suffix. Exact descriptor identity, not PC.
    if name.len() != 14 || name[0] != 2 || name[5] != b'y' || name[6] != 1 || &name[11..] != b"GSg"
    {
        return None;
    }
    let weak = mem
        .read_u64(relative(mem, name_addr.checked_add(1)?)?)
        .ok()?;
    let storage = relative(mem, name_addr.checked_add(7)?)?;
    if mem.read_u32(weak).ok()? & 0x1f != 0x11 || mem.read_u32(storage).ok()? & 0x1f != 0x10 {
        return None;
    }
    if descriptor_name(mem, weak).as_deref() != Some("WeakContainer")
        || descriptor_name(mem, storage).as_deref() != Some("HeartbeatStorage")
        || !module_is_firebase(mem, weak)
        || !module_is_firebase(mem, storage)
    {
        return None;
    }
    Some((weak, storage))
}
// WeakContainer<HeartbeatStorage>, without the Optional suffix. Both symbolic
// references in this mangling are indirect nominal descriptors. Preserve the
// true compiler runtime metadata cache by calling their actual accessors.
fn identify_container(mem: &GuestMemory, addr: u64, name: &[u8]) -> Option<(u64, u64)> {
    if name.len() != 12 || name[0] != 2 || name[5] != b'y' || name[6] != 2 || name[11] != b'G' {
        return None;
    }
    let weak = mem.read_u64(relative(mem, addr.checked_add(1)?)?).ok()?;
    let storage = mem.read_u64(relative(mem, addr.checked_add(7)?)?).ok()?;
    if mem.read_u32(weak).ok()? != 0xd1
        || mem.read_u32(storage).ok()? & 0x9f != 0x10
        || descriptor_name(mem, weak).as_deref() != Some("WeakContainer")
        || descriptor_name(mem, storage).as_deref() != Some("HeartbeatStorage")
        || !module_is_firebase(mem, weak)
        || !module_is_firebase(mem, storage)
    {
        return None;
    }
    Some((weak, storage))
}

pub(super) fn lookup_container(
    mem: &GuestMemory,
    addr: u64,
    name: &[u8],
) -> Option<super::StubOutcome> {
    lookup_container_with(mem, addr, name, |metadata, _| {
        super::GuestCallbackResult::Return(metadata)
    })
}
pub(super) fn lookup_container_with<F>(
    mem: &GuestMemory,
    addr: u64,
    name: &[u8],
    completion: F,
) -> Option<super::StubOutcome>
where
    F: Fn(u64, &mut GuestMemory) -> super::GuestCallbackResult + Send + Sync + 'static,
{
    lookup_identity_with(mem, identify_container(mem, addr, name)?, completion)
}
fn lookup_identity_with<F>(
    mem: &GuestMemory,
    (weak, storage): (u64, u64),
    completion: F,
) -> Option<super::StubOutcome>
where
    F: Fn(u64, &mut GuestMemory) -> super::GuestCallbackResult + Send + Sync + 'static,
{
    use super::{GuestCallback, GuestCallbackResult, StubOutcome};
    let completion = std::sync::Arc::new(completion);
    let weak_accessor = relative(mem, weak.checked_add(12)?)?;
    let storage_accessor = relative(mem, storage.checked_add(12)?)?;
    if !mem.is_image_executable(weak_accessor) || !mem.is_image_executable(storage_accessor) {
        return Some(StubOutcome::Exit(134));
    }
    Some(StubOutcome::GuestCallback(GuestCallback::new(
        storage_accessor,
        [0; 8],
        move |ret, mem| {
            let argument = ret.x[0];
            if ret.x[1] != 0
                || !mem.is_mapped(argument, 80)
                || mem.read_u64(argument + 64).ok() != Some(storage)
                || argument
                    .checked_sub(8)
                    .and_then(|p| mem.read_u64(p).ok())
                    .is_none_or(|vwt| !mem.is_native_swift_vwt(vwt))
            {
                return GuestCallbackResult::Fail("weak container class argument metadata");
            }
            let completion = completion.clone();
            GuestCallbackResult::Call(GuestCallback::new(
                weak_accessor,
                [0, argument, 0, 0, 0, 0, 0, 0],
                move |ret, mem| {
                    let metadata = ret.x[0];
                    let Some(vwt) = metadata.checked_sub(8).and_then(|p| mem.read_u64(p).ok())
                    else {
                        return GuestCallbackResult::Fail("weak container missing value witnesses");
                    };
                    if ret.x[1] != 0
                        || !mem.is_mapped(metadata, 32)
                        || mem.read_u64(metadata).ok() != Some(0x200)
                        || mem.read_u64(metadata + 8).ok() != Some(weak)
                        || mem.read_u64(metadata + 16).ok() != Some(argument)
                        || mem.read_u64(metadata + 24).ok() != Some(0)
                        || !mem.is_mapped(vwt, 88)
                        || mem.read_u64(vwt + 64).ok() != Some(8)
                        || mem.read_u64(vwt + 72).ok() != Some(8)
                        || mem.read_u32(vwt + 80).ok() != Some(0x130007)
                        || mem
                            .read_u64(vwt + 16)
                            .ok()
                            .is_none_or(|p| !mem.is_image_executable(p))
                    {
                        return GuestCallbackResult::Fail(
                            "invalid weak container compiler metadata",
                        );
                    }
                    completion(metadata, mem)
                },
            ))
        },
    )))
}
// FIRAllocatedUnfairLock<Dictionary<String, WeakContainer<HeartbeatStorage>>>:
// lock and weak descriptors are indirect, the class argument is a direct
// symbolic nominal reference. Validate all source identities before invoking
// actual compiler metadata accessors.
fn identify_lock(mem: &GuestMemory, addr: u64, name: &[u8]) -> Option<(u64, u64, u64)> {
    if name.len() != 25
        || name[0] != 2
        || &name[5..11] != b"ySDySS"
        || name[11] != 2
        || name[16] != b'y'
        || name[17] != 1
        || &name[22..] != b"GGG"
    {
        return None;
    }
    let lock = mem.read_u64(relative(mem, addr.checked_add(1)?)?).ok()?;
    let weak = mem.read_u64(relative(mem, addr.checked_add(12)?)?).ok()?;
    let storage = relative(mem, addr.checked_add(18)?)?;
    for (descriptor, flag, label) in [
        (lock, 0x800000d0, "FIRAllocatedUnfairLock"),
        (weak, 0xd1, "WeakContainer"),
        (storage, 0x80000050, "HeartbeatStorage"),
    ] {
        if mem.read_u32(descriptor).ok()? != flag
            || descriptor_name(mem, descriptor).as_deref() != Some(label)
            || !module_is_firebase(mem, descriptor)
        {
            return None;
        }
    }
    Some((lock, weak, storage))
}
#[derive(Default)]
pub(super) struct LockMetadataCache(
    std::sync::Arc<std::sync::Mutex<super::swift_dictionary_storage::DictionaryValueCache>>,
    settings_existential::SettingsMetadataCache,
);
impl LockMetadataCache {
    pub(super) fn lookup(
        &self,
        a: &wineglass_runtime::stubs::StubArgs,
        mem: &mut GuestMemory,
        name: &[u8],
    ) -> Option<super::StubOutcome> {
        use super::{GuestCallback, GuestCallbackResult, StubOutcome};
        // Exact plain mangling Dictionary<String, Any> (SDK SD, String SS,
        // Any yp); reuse the same layout-only Dictionary metadata cache.
        if name == b"SDySSypG" {
            return Some(self.0.lock().unwrap().bind_any(a, mem).map_or_else(
                || {
                    eprintln!("[Swift] Dictionary<String,Any> metadata dependencies unavailable");
                    StubOutcome::Exit(134)
                },
                StubOutcome::Return,
            ));
        }
        if let Some(result) = self.1.lookup(mem, a.args[0], name) {
            return Some(result);
        }
        let (lock, weak, storage) = identify_lock(mem, a.args[0], name)?;
        let Some(types) = super::swift_dictionary_storage::dictionary_value_types(a, mem) else {
            eprintln!("[Swift] scoped lock Dictionary metadata dependencies unavailable");
            return Some(StubOutcome::Exit(134));
        };
        let accessor = relative(mem, lock.checked_add(12)?)?;
        if !mem.is_image_executable(accessor) {
            return Some(StubOutcome::Exit(134));
        }
        let cache = self.0.clone();
        lookup_identity_with(mem, (weak, storage), move |payload, mem| {
            let Some(dict) = cache.lock().unwrap().bind(mem, types, payload) else {
                return GuestCallbackResult::Fail("lock Dictionary specialization layout");
            };
            // Dictionary's modeled metadata is only layout-complete. The
            // actual compiler generic class accessor can instantiate its real
            // pattern using this layout, but must never promise complete Swift
            // reflection or protocol conformance for the SDK specialization.
            GuestCallbackResult::Call(GuestCallback::new(
                accessor,
                [0x3f, dict, 0, 0, 0, 0, 0, 0],
                move |ret, mem| {
                    let meta = ret.x[0];
                    if ret.x[1] != 0x3f
                        || !mem.is_mapped(meta, 112)
                        || mem.read_u64(meta + 64).ok() != Some(lock)
                        || mem.read_u64(meta + 80).ok() != Some(dict)
                        || mem.read_u64(meta + 88).ok() != Some(16)
                        || mem.read_u64(meta + 96).ok() != Some(24)
                        || mem.read_u32(meta + 48).ok() != Some(32)
                        || meta
                            .checked_sub(8)
                            .and_then(|p| mem.read_u64(p).ok())
                            .is_none_or(|vwt| !mem.is_native_swift_vwt(vwt))
                        || meta
                            .checked_sub(16)
                            .and_then(|p| mem.read_u64(p).ok())
                            .is_none_or(|d| !mem.is_image_executable(d))
                    {
                        return GuestCallbackResult::Fail(
                            "invalid actual scoped lock class metadata",
                        );
                    }
                    GuestCallbackResult::Return(meta)
                },
            ))
        })
    }
}
fn branch_cond(from: u64, to: u64, condition: u32) -> u32 {
    0x54000000 | ((((to as i64 - from as i64) / 4) as u32 & 0x7ffff) << 5) | condition
}
fn cbz(from: u64, to: u64, reg: u32, nonzero: bool) -> u32 {
    0x34000000
        | ((nonzero as u32) << 24)
        | ((((to as i64 - from as i64) / 4) as u32 & 0x7ffff) << 5)
        | reg
}
fn jump(from: u64, to: u64) -> u32 {
    0x14000000 | (((to as i64 - from as i64) / 4) as u32 & 0x3ffffff)
}
fn code(mem: &mut GuestMemory, p: u64, words: &[u32]) -> Option<()> {
    for (i, &word) in words.iter().enumerate() {
        mem.write_u32(p + i as u64 * 4, word).ok()?;
    }
    Some(())
}
fn allocate_optional(mem: &mut GuestMemory, payload: u64) -> Option<u64> {
    let vwt = mem.read_u64(payload.checked_sub(8)?).ok()?;
    if mem.read_u64(vwt + 64).ok()? != 8
        || mem.read_u64(vwt + 72).ok()? != 8
        || mem.read_u32(vwt + 80).ok()? != 0x130007
        || mem.read_u32(vwt + 84).ok()? != 0
    {
        return None;
    }
    // This is a layout-only Optional metadata record. No external Swift
    // Optional nominal descriptor is synthesized, and reflection remains
    // unsupported. The payload metadata is the actual compiler instantiation.
    let base = mem.allocate_scratch(4096)?;
    let metadata = base + 0x100;
    let witnesses = base + 0x200;
    let trap = base + 0x300;
    let destroy = trap + 0x20;
    let init_copy = trap + 0x60;
    let init_take = trap + 0xa0;
    let assign_copy = trap + 0xe0;
    let assign_take = trap + 0x160;
    let get_tag = trap + 0x1e0;
    let project = trap + 0x200;
    let inject = trap + 0x220;
    code(mem, trap, &[0xd4200000])?;
    // destroy: branch to real payload destroy only when tag == Some.
    code(
        mem,
        destroy,
        &[
            0x39402008,
            cbz(destroy + 4, destroy + 20, 8, false),
            0x7100051f,
            branch_cond(destroy + 12, trap, 1),
            0xd65f03c0,
            0xf9400821,
            0xf85f8029,
            0xf9400529,
            0xd61f0120,
        ],
    )?;
    for (p, off) in [(init_copy, 0x10u32), (init_take, 0x20)] {
        // Initialize None directly without ownership; Some delegates to the
        // real payload witness (including address-dependent weak take/copy).
        code(
            mem,
            p,
            &[
                0x39402028,
                cbz(p + 4, p + 28, 8, false),
                0x7100051f,
                branch_cond(p + 12, trap, 1),
                0xf900001f,
                0x39002008,
                0xd65f03c0,
                0x3900201f,
                0xf9400842,
                0xf85f8049,
                0xf9400129 | ((off / 8) << 10),
                0xd61f0120,
            ],
        )?;
    }
    for (p, init, off) in [
        (assign_copy, init_copy, 0x18u32),
        (assign_take, init_take, 0x28),
    ] {
        // Same address: no work. Both Some: actual payload assign. None ->
        // Some: actual payload initialize. Some -> None: destroy before tag.
        code(
            mem,
            p,
            &[
                0xeb01001f,
                branch_cond(p + 4, p + 100, 0),
                0x39402008,
                0x7100051f,
                branch_cond(p + 16, trap, 8),
                0x39402029,
                0x7100053f,
                branch_cond(p + 28, trap, 8),
                cbz(p + 32, p + 56, 9, true),
                cbz(p + 36, init, 8, true),
                0xf9400842,
                0xf85f8049,
                0xf9400129 | ((off / 8) << 10),
                0xd61f0120,
                cbz(p + 56, p + 88, 8, true),
                0xa9bf7be0,
                0xaa0203e1,
                0xf9400821,
                0xf85f8029,
                0xf9400529,
                0xd63f0120,
                0xa8c17be0,
                0xf900001f,
                0x52800028,
                0x39002008,
                0xd65f03c0,
            ],
        )?;
    }
    // getEnumTag / project only valid actual tags, inject assumes payload
    // storage was initialized (Some) or consumed (None) per Swift's ABI.
    code(
        mem,
        get_tag,
        &[
            0x39402000,
            0x7100041f,
            branch_cond(get_tag + 8, trap, 8),
            0xd65f03c0,
        ],
    )?;
    code(
        mem,
        project,
        &[0x39402008, cbz(project + 4, trap, 8, true), 0xd65f03c0],
    )?;
    code(
        mem,
        inject,
        &[
            0x7100043f,
            branch_cond(inject + 4, trap, 8),
            cbz(inject + 8, inject + 16, 1, false),
            0xf900001f,
            0x39002001,
            0xd65f03c0,
        ],
    )?;
    mem.write_u64(metadata - 8, witnesses).ok()?;
    mem.write_u64(metadata, 0x202).ok()?;
    mem.write_u64(metadata + 16, payload).ok()?;
    // Non-bitwise-takable implies non-inline ValueBuffer; buffer allocation
    // and nested-enum single-payload operations remain explicitly unsupported.
    for (off, val) in [
        (0, trap),
        (8, destroy),
        (0x10, init_copy),
        (0x18, assign_copy),
        (0x20, init_take),
        (0x28, assign_take),
        (0x30, trap),
        (0x38, trap),
        (0x40, 9),
        (0x48, 16),
        (0x50, 0x330007),
        (0x58, get_tag),
        (0x60, project),
        (0x68, inject),
    ] {
        mem.write_u64(witnesses + off, val).ok()?;
    }
    Some(metadata)
}
impl MetadataCache {
    pub(super) fn lookup(
        &mut self,
        mem: &mut GuestMemory,
        addr: u64,
        name: &[u8],
    ) -> Option<super::StubOutcome> {
        use super::{GuestCallbackResult, StubOutcome};
        if let Some(result) = self.1.lookup(mem, addr, name) {
            return Some(result);
        }
        let identity = identify(mem, addr, name)?;
        let cache = self.0.clone();
        if let Some(&meta) = cache.lock().unwrap().get(&identity) {
            return Some(StubOutcome::Return(meta));
        }
        lookup_identity_with(mem, identity, move |payload, mem| {
            let mut cache = cache.lock().unwrap();
            if let Some(&meta) = cache.get(&identity) {
                return GuestCallbackResult::Return(meta);
            }
            let Some(meta) = allocate_optional(mem, payload) else {
                return GuestCallbackResult::Fail("weak optional payload layout");
            };
            cache.insert(identity, meta);
            GuestCallbackResult::Return(meta)
        })
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn exact_lock_symbolic_expression_resolves_all_three_guest_descriptors() {
        let mut m = GuestMemory::new();
        m.map_region(0x10000, 0x2000);
        let (addr, slots, lock, weak, storage, module) = (
            0x10100u64, 0x10200u64, 0x10300u64, 0x10400u64, 0x10500u64, 0x10600u64,
        );
        let mut bytes = [0u8; 25];
        bytes[0] = 2;
        bytes[1..5].copy_from_slice(&((slots as i64 - addr as i64 - 1) as i32).to_le_bytes());
        bytes[5..11].copy_from_slice(b"ySDySS");
        bytes[11] = 2;
        bytes[12..16]
            .copy_from_slice(&((slots as i64 + 8 - addr as i64 - 12) as i32).to_le_bytes());
        bytes[16] = b'y';
        bytes[17] = 1;
        bytes[18..22].copy_from_slice(&((storage as i64 - addr as i64 - 18) as i32).to_le_bytes());
        bytes[22..].copy_from_slice(b"GGG");
        m.write_bytes(addr, &bytes).unwrap();
        m.write_u64(slots, lock).unwrap();
        m.write_u64(slots + 8, weak).unwrap();
        for (d, flag, label) in [
            (lock, 0x800000d0, "FIRAllocatedUnfairLock"),
            (weak, 0xd1, "WeakContainer"),
            (storage, 0x80000050, "HeartbeatStorage"),
            (module, 0, "FirebaseCoreInternal"),
        ] {
            m.write_u32(d, flag).unwrap();
            if d != module {
                m.write_u32(d + 4, (module as i64 - d as i64 - 4) as u32)
                    .unwrap();
            }
            m.write_u32(d + 8, 0x38).unwrap();
            m.write_bytes(d + 0x40, format!("{label}\0").as_bytes())
                .unwrap();
        }
        assert_eq!(identify_lock(&m, addr, &bytes), Some((lock, weak, storage)));
        bytes[17] = 2;
        assert!(identify_lock(&m, addr, &bytes).is_none());
        bytes[17] = 1;
        m.write_u64(slots + 8, storage).unwrap();
        assert!(identify_lock(&m, addr, &bytes).is_none());
    }
    #[test]
    fn exact_indirect_container_expression_uses_guest_accessors() {
        let mut m = GuestMemory::new();
        m.map_region(0x10000, 0x2000);
        let (name, slot, weak, storage, module) =
            (0x10100u64, 0x10200u64, 0x10300u64, 0x10400u64, 0x10500u64);
        let (weak_accessor, storage_accessor) = (0x11000u64, 0x11010u64);
        let mut bytes = [0u8; 12];
        bytes[0] = 2;
        bytes[1..5].copy_from_slice(&((slot as i64 - name as i64 - 1) as i32).to_le_bytes());
        bytes[5] = b'y';
        bytes[6] = 2;
        bytes[7..11].copy_from_slice(&((slot as i64 + 8 - name as i64 - 7) as i32).to_le_bytes());
        bytes[11] = b'G';
        m.write_bytes(name, &bytes).unwrap();
        m.write_u64(slot, weak).unwrap();
        m.write_u64(slot + 8, storage).unwrap();
        for (d, kind, label, accessor) in [
            (weak, 0xd1, "WeakContainer", weak_accessor),
            (storage, 0x80000050, "HeartbeatStorage", storage_accessor),
            (module, 0, "FirebaseCoreInternal", 0),
        ] {
            m.write_u32(d, kind).unwrap();
            if d != module {
                m.write_u32(d + 4, (module as i64 - d as i64 - 4) as u32)
                    .unwrap();
                m.write_u32(d + 12, (accessor as i64 - d as i64 - 12) as u32)
                    .unwrap();
            }
            m.write_u32(d + 8, 0x38).unwrap();
            m.write_bytes(d + 0x40, format!("{label}\0").as_bytes())
                .unwrap();
        }
        assert_eq!(identify_container(&m, name, &bytes), Some((weak, storage)));
        assert!(matches!(
            lookup_container(&m, name, &bytes),
            Some(super::super::StubOutcome::Exit(134))
        ));
        m.mark_image_executable(0x11000, 0x100);
        assert!(matches!(
            lookup_container(&m, name, &bytes),
            Some(super::super::StubOutcome::GuestCallback(_))
        ));
        bytes[6] = 1;
        assert!(lookup_container(&m, name, &bytes).is_none());
        bytes[6] = 2;
        m.write_u64(slot + 8, weak).unwrap();
        assert!(lookup_container(&m, name, &bytes).is_none());
    }
    #[test]
    fn accepts_only_exact_symbolic_optional_and_caches_metadata() {
        let mut m = GuestMemory::new();
        m.map_region(0x10000, 0x1000);
        let (name, slot, weak, storage, module) =
            (0x10100u64, 0x10200u64, 0x10300u64, 0x10400u64, 0x10500u64);
        let mut bytes = [0u8; 14];
        bytes[0] = 2;
        bytes[1..5].copy_from_slice(&((slot as i64 - name as i64 - 1) as i32).to_le_bytes());
        bytes[5] = b'y';
        bytes[6] = 1;
        bytes[7..11].copy_from_slice(&((storage as i64 - name as i64 - 7) as i32).to_le_bytes());
        bytes[11..].copy_from_slice(b"GSg");
        m.write_bytes(name, &bytes).unwrap();
        m.write_u64(slot, weak).unwrap();
        for (d, kind, label) in [
            (weak, 0xd1, "WeakContainer"),
            (storage, 0x10, "HeartbeatStorage"),
            (module, 0, "FirebaseCoreInternal"),
        ] {
            m.write_u32(d, kind).unwrap();
            if d != module {
                m.write_u32(d + 4, (module as i64 - d as i64 - 4) as u32)
                    .unwrap();
            }
            m.write_u32(d + 8, 0x38).unwrap();
            m.write_bytes(d + 0x40, format!("{label}\0").as_bytes())
                .unwrap();
        }
        assert_eq!(identify(&m, name, &bytes), Some((weak, storage)));
        bytes[13] = b'x';
        assert!(identify(&m, name, &bytes).is_none());
    }
    #[test]
    fn optional_some_witnesses_delegate_to_exact_payload_metadata() {
        let mut m = GuestMemory::new();
        m.map_region(0x10000, 0x1000);
        let payload = 0x10100;
        let payload_vwt = 0x10200;
        m.write_u64(payload - 8, payload_vwt).unwrap();
        m.write_u64(payload_vwt + 64, 8).unwrap();
        m.write_u64(payload_vwt + 72, 8).unwrap();
        m.write_u32(payload_vwt + 80, 0x130007).unwrap();
        let metadata = allocate_optional(&mut m, payload).unwrap();
        let w = m.read_u64(metadata - 8).unwrap();
        assert_eq!(m.read_u64(metadata + 16).unwrap(), payload);
        assert_eq!(m.read_u64(metadata + 8).unwrap(), 0); // descriptor unbound
        assert_eq!(m.read_u64(w + 64).unwrap(), 9);
        assert_eq!(m.read_u64(w + 72).unwrap(), 16);
        assert_eq!(m.read_u32(w + 80).unwrap(), 0x330007);
        let trap = m.read_u64(w).unwrap();
        for (off, payload_off) in [(0x10, 0x10u32), (0x20, 0x20)] {
            let code = m.read_u64(w + off).unwrap();
            assert_ne!(code, trap);
            assert_eq!(m.read_u32(code + 36).unwrap(), 0xf85f8049);
            assert_eq!(
                m.read_u32(code + 40).unwrap(),
                0xf9400129 | ((payload_off / 8) << 10)
            );
            assert_eq!(m.read_u32(code + 44).unwrap(), 0xd61f0120);
        }
        for (off, payload_off) in [(0x18, 0x18u32), (0x28, 0x28)] {
            let code = m.read_u64(w + off).unwrap();
            assert_ne!(code, trap);
            assert_eq!(
                m.read_u32(code + 48).unwrap(),
                0xf9400129 | ((payload_off / 8) << 10)
            );
            assert_eq!(m.read_u32(code + 80).unwrap(), 0xd63f0120); // destroy old Some
        }
        m.write_u32(payload_vwt + 80, 7).unwrap();
        assert!(allocate_optional(&mut m, payload).is_none());
    }
}
