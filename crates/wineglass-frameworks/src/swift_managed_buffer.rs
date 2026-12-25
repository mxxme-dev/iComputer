//! Scoped ManagedBuffer<(), os_unfair_lock_s> metadata and tail addressing.
//! The exact indirect symbolic type references and compiler-verified C
//! struct layout identify this specialization. SwiftCore's nominal metadata
//! and metaclass are external and unavailable; like the existing pinned
//! contiguous-storage lane, this models only the observed physical class
//! fields and uses the loader-certified native-reference VWT. The compiler
//! allocates 20 bytes (16-byte heap header + zero-sized tuple header + one
//! 4-byte lock). No synthesis of lock success, foreign addresses, or
//! unsupported generic metadata/ARC. Each recorded allocation is distinct,
//! bounded and pinned for the life of this guest execution.
use super::{stub_handler, GuestMemory, StubOutcome, StubRegistry};
use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
};
use wineglass_runtime::stubs::{StubArgs, StubHandler};

const TYPE_LOOKUP: &str = "swift_getTypeByMangledNameInContext";
const DESCRIPTOR: &str = "_$ss13ManagedBufferCMn";
const UINT32_DESCRIPTOR: &str = "_$ss6UInt32VMn";
const NATIVE_VWT: &str = "_$sBoWV";
const HEADER_ADDRESS: &str = "$ss13ManagedBufferC13headerAddressSpyxGvg";
const FIRST_ELEMENT_ADDRESS: &str = "$ss13ManagedBufferC19firstElementAddressSpyq_Gvg";
const HEADER_OFFSET: u64 = 16;
const HEADER_SIZE: u64 = 0;
const ELEMENT_SIZE: u64 = 4;
const ELEMENT_ALIGN: u64 = 4;
const ELEMENT_OFFSET: u64 =
    (HEADER_OFFSET + HEADER_SIZE + ELEMENT_ALIGN - 1) & !(ELEMENT_ALIGN - 1);
const ALLOCATION_SIZE: u64 = ELEMENT_OFFSET + ELEMENT_SIZE;
const OBJECT_ALIGN_MASK: u64 = 7;
const PINNED: u64 = 0x80000004ffffffff;
const MAX_ALLOCATIONS: usize = 1024;

#[derive(Clone, Copy, PartialEq, Eq)]
struct Identity {
    managed: u64,
    lock: u64,
}
#[derive(Clone, Copy)]
struct Metadata {
    identity: Identity,
    address: u64,
    vwt: u64,
}
#[derive(Default)]
struct Storage {
    metadata: Option<Metadata>,
    allocations: HashMap<u64, u64>,
}
fn relative(mem: &GuestMemory, field: u64) -> Option<u64> {
    let delta = mem.read_u32(field).ok()? as i32 as i64;
    if delta == 0 {
        return None;
    }
    field.checked_add_signed(delta)
}
fn indirect(mem: &GuestMemory, field: u64) -> Option<u64> {
    let addr = relative(mem, field)?;
    if addr & 7 != 0 {
        return None;
    }
    let ptr = mem.read_u64(addr).ok()?;
    (ptr != 0).then_some(ptr)
}
fn named(a: &StubArgs, p: u64, expected: &str) -> bool {
    a.addr_names.get(&p).is_some_and(|s| s == expected)
}
fn nominal_name(mem: &GuestMemory, p: u64) -> Option<String> {
    mem.read_cstring(relative(mem, p.checked_add(8)?)?, 128)
        .ok()
}
fn lock_element_type(a: &StubArgs, m: &GuestMemory, d: u64) -> Option<()> {
    // The local Clang-imported struct descriptor: no generic params, one
    // field `_os_unfair_lock_opaque` of UInt32, with its actual type reference
    // resolved through the loader. Never infer a lock from its name alone.
    if d & 3 != 0
        || !m.is_mapped(d, 28)
        || m.read_u32(d).ok()? != 0x20011
        || m.read_u32(d + 20).ok()? != 1
        || m.read_u32(d + 24).ok()? != 2
        || nominal_name(m, d).as_deref() != Some("os_unfair_lock_s")
    {
        return None;
    }
    let module = relative(m, d + 4)?;
    if m.read_u32(module).ok()? != 0 || nominal_name(m, module).as_deref() != Some("__C") {
        return None;
    }
    let fields = relative(m, d + 16)?;
    if !m.is_mapped(fields, 28)
        || m.read_u32(fields + 8).ok()? != 0x000c0000
        || m.read_u32(fields + 12).ok()? != 1
        || m.read_u32(fields + 16).ok()? != 2
        || m.read_cstring(relative(m, fields + 24)?, 128)
            .ok()?
            .as_str()
            != "_os_unfair_lock_opaque"
    {
        return None;
    }
    let field_type = relative(m, fields + 20)?;
    if m.read_bytes(field_type, 1).ok()?.as_slice() != [2]
        || !named(
            a,
            indirect(m, field_type.checked_add(1)?)?,
            UINT32_DESCRIPTOR,
        )
    {
        return None;
    }
    Some(())
}
fn identify(a: &StubArgs, m: &GuestMemory) -> Option<Identity> {
    // Indirect ManagedBuffer nominal ref, `y` generic application, `yt`
    // (empty tuple/Swift.Void), indirect lock nominal ref, `G` terminator.
    if a.args[1] != 14 {
        return None;
    }
    let p = a.args[0];
    let bytes = m.read_bytes(p, 14).ok()?;
    if bytes[0] != 2 || &bytes[5..8] != b"yyt" || bytes[8] != 2 || bytes[13] != b'G' {
        return None;
    }
    let managed = indirect(m, p.checked_add(1)?)?;
    let lock = indirect(m, p.checked_add(9)?)?;
    if !named(a, managed, DESCRIPTOR) {
        return None;
    }
    lock_element_type(a, m, lock)?;
    Some(Identity { managed, lock })
}
fn native_vwt(a: &StubArgs, m: &GuestMemory) -> Option<u64> {
    let mut candidates = a.addr_names.iter().filter_map(|(&p, name)| {
        (name == NATIVE_VWT
            && m.is_native_swift_vwt(p)
            && m.read_u64(p + 64).ok() == Some(8)
            && m.read_u64(p + 72).ok() == Some(8)
            && m.read_u32(p + 80).ok() == Some(0x10007))
        .then_some(p)
    });
    let p = candidates.next()?;
    candidates.next().is_none().then_some(p)
}
impl Metadata {
    fn valid(self, m: &GuestMemory) -> bool {
        m.is_native_swift_vwt(self.vwt)
            && m.is_mapped(self.address.saturating_sub(8), 0x48)
            && m.read_u64(self.address - 8).ok() == Some(self.vwt)
            && m.read_u32(self.address + 0x30).ok() == Some(HEADER_OFFSET as u32)
            && m.read_bytes(self.address + 0x34, 2).ok().as_deref() == Some(&[7, 0])
    }
}
impl Storage {
    fn metadata(&mut self, a: &StubArgs, m: &mut GuestMemory, identity: Identity) -> Option<u64> {
        if let Some(meta) = self.metadata {
            return (meta.identity == identity && meta.valid(m)).then_some(meta.address);
        }
        let vwt = native_vwt(a, m)?;
        let base = m.allocate_scratch(4096)?;
        let p = base + 0x100;
        let result = (|| {
            m.write_u64(p - 8, vwt).ok()?;
            // No fake ISA, nominal descriptor, destroyer or inherited class
            // metadata: the class address point has a zero-sized header and
            // the actual compiler tail-allocation supplies the lock space.
            m.write_u32(p + 0x2c, 0).ok()?;
            m.write_u32(p + 0x30, HEADER_OFFSET as u32).ok()?;
            m.write_bytes(p + 0x34, &(OBJECT_ALIGN_MASK as u16).to_le_bytes())
                .ok()?;
            Some(Metadata {
                identity,
                address: p,
                vwt,
            })
        })();
        if result.is_none() {
            m.release_scratch(base);
        }
        self.metadata = result;
        if result.is_some() {
            eprintln!("[wineglass:swift] ManagedBuffer<Void,os_unfair_lock_s> metadata: header 16, tail 4, alignment 8 (pinned layout)");
        }
        result.map(|meta| meta.address)
    }
    fn allocate(
        &mut self,
        m: &mut GuestMemory,
        metadata: u64,
        size: u64,
        mask: u64,
    ) -> Option<u64> {
        let meta = self.metadata?;
        if metadata != meta.address
            || !meta.valid(m)
            || size != ALLOCATION_SIZE
            || mask != OBJECT_ALIGN_MASK
            || self.allocations.len() >= MAX_ALLOCATIONS
        {
            return None;
        }
        let object = m.allocate_scratch(size)?;
        if m.write_bytes(object, &[0; ALLOCATION_SIZE as usize])
            .is_err()
            || m.write_u64(object, metadata).is_err()
            || m.write_u64(object + 8, PINNED).is_err()
        {
            m.release_scratch(object);
            return None;
        }
        // Actual guest initializes the lock to zero. It is not replaced by a
        // host mutex or hardcoded success, and remains distinct per instance.
        self.allocations.insert(object, size);
        Some(object)
    }
    fn address(&self, m: &GuestMemory, object: u64, element: bool) -> Option<u64> {
        let meta = self.metadata?;
        let size = *self.allocations.get(&object)?;
        if !meta.valid(m)
            || size != ALLOCATION_SIZE
            || object & OBJECT_ALIGN_MASK != 0
            || !m.is_mapped(object, size)
            || m.read_u64(object).ok()? != meta.address
            || m.read_u64(object + 8).ok()? != PINNED
        {
            return None;
        }
        let (offset, bytes, align) = if element {
            (ELEMENT_OFFSET, ELEMENT_SIZE, ELEMENT_ALIGN)
        } else {
            (HEADER_OFFSET, HEADER_SIZE, 1)
        };
        let addr = object.checked_add(offset)?;
        if offset.checked_add(bytes)? > size
            || addr & (align - 1) != 0
            || !m.is_mapped(addr, bytes.max(1))
        {
            return None;
        }
        Some(addr)
    }
}
fn previous(
    handler: &Option<StubHandler>,
    a: &StubArgs,
    m: &mut GuestMemory,
    out: &mut Vec<u8>,
) -> StubOutcome {
    handler.as_ref().map_or_else(
        || StubOutcome::Return(0),
        |h| (h.lock().unwrap())(a, m, out),
    )
}
fn fail(what: &str) -> StubOutcome {
    eprintln!("[Swift ManagedBuffer] unsupported {what}");
    StubOutcome::Exit(134)
}
pub(super) fn install(reg: &mut StubRegistry) {
    let storage = Arc::new(Mutex::new(Storage::default()));
    {
        let storage = storage.clone();
        let prev = reg.registered_handler(TYPE_LOOKUP);
        reg.register(
            TYPE_LOOKUP,
            stub_handler(move |a, m, out| {
                let Some(identity) = identify(a, m) else {
                    return previous(&prev, a, m, out);
                };
                storage
                    .lock()
                    .unwrap()
                    .metadata(a, m, identity)
                    .map_or_else(|| fail("metadata layout/VWT"), StubOutcome::Return)
            }),
        );
    }
    {
        let storage = storage.clone();
        let prev = reg.registered_handler("swift_allocObject");
        reg.register(
            "swift_allocObject",
            stub_handler(move |a, m, out| {
                let mut s = storage.lock().unwrap();
                if s.metadata.map(|m| m.address) != Some(a.args[0]) {
                    drop(s);
                    return previous(&prev, a, m, out);
                }
                s.allocate(m, a.args[0], a.args[1], a.args[2]).map_or_else(
                    || fail("tail allocation size/alignment"),
                    StubOutcome::Return,
                )
            }),
        );
    }
    for (symbol, element) in [(HEADER_ADDRESS, false), (FIRST_ELEMENT_ADDRESS, true)] {
        let storage = storage.clone();
        let prev = reg.registered_handler(symbol);
        reg.register(
            symbol,
            stub_handler(move |a, m, out| {
                let s = storage.lock().unwrap();
                // Swift class instance self is x20, not the preceding return
                // value in x0 (the guest calls both getters consecutively).
                let object = a.all_regs[20];
                if !s.allocations.contains_key(&object) {
                    drop(s);
                    return prev.as_ref().map_or_else(
                        || fail("untracked receiver"),
                        |h| (h.lock().unwrap())(a, m, out),
                    );
                }
                s.address(m, object, element)
                    .map_or_else(|| fail("receiver/physical bounds"), StubOutcome::Return)
            }),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use wineglass_runtime::{CpuState, Machine, ResolvedImport};
    fn branch(mem: &mut GuestMemory, pc: u64, dest: u64) {
        mem.write_u32(
            pc,
            0x14000000 | (((dest as i64 - pc as i64) / 4) as u32 & 0x3ffffff),
        )
        .unwrap();
    }
    #[test]
    fn actual_managed_buffer_lookup_allocates_distinct_live_lock_words() {
        let mut mem = GuestMemory::new();
        mem.map_region(0x7000, 0x1000);
        mem.map_region(0x10000, 0x4000);
        mem.map_region(0x20000, 0x1000);
        let (
            p,
            desc_slot,
            lock_slot,
            descriptor,
            lock,
            module,
            fields,
            field_type,
            uint_slot,
            uint_descriptor,
            vwt,
        ) = (
            0x10000u64, 0x10100u64, 0x10108u64, 0x10200u64, 0x10300u64, 0x10400u64, 0x10500u64,
            0x10600u64, 0x10610u64, 0x10700u64, 0x11000u64,
        );
        let mut mangling = [0u8; 14];
        mangling[0] = 2;
        mangling[1..5].copy_from_slice(&((desc_slot as i64 - p as i64 - 1) as i32).to_le_bytes());
        mangling[5..8].copy_from_slice(b"yyt");
        mangling[8] = 2;
        mangling[9..13].copy_from_slice(&((lock_slot as i64 - p as i64 - 9) as i32).to_le_bytes());
        mangling[13] = b'G';
        mem.write_bytes(p, &mangling).unwrap();
        mem.write_u64(desc_slot, descriptor).unwrap();
        mem.write_u64(lock_slot, lock).unwrap();
        for (off, value) in [(0, 0x20011), (20, 1), (24, 2)] {
            mem.write_u32(lock + off, value).unwrap();
        }
        for (ptr, to) in [
            (lock + 4, module),
            (lock + 8, 0x10800),
            (lock + 16, fields),
            (module + 8, 0x10840),
            (fields + 20, field_type),
            (fields + 24, 0x10880),
            (field_type + 1, uint_slot),
        ] {
            mem.write_u32(ptr, (to as i64 - ptr as i64) as u32).unwrap();
        }
        mem.write_bytes(0x10800, b"os_unfair_lock_s\0").unwrap();
        mem.write_bytes(0x10840, b"__C\0").unwrap();
        mem.write_bytes(0x10880, b"_os_unfair_lock_opaque\0")
            .unwrap();
        mem.write_u32(fields + 8, 0x000c0000).unwrap();
        mem.write_u32(fields + 12, 1).unwrap();
        mem.write_u32(fields + 16, 2).unwrap();
        mem.write_bytes(field_type, &[2]).unwrap();
        mem.write_u64(uint_slot, uint_descriptor).unwrap();
        mem.mark_native_swift_vwt(vwt);
        mem.write_u64(vwt + 64, 8).unwrap();
        mem.write_u64(vwt + 72, 8).unwrap();
        mem.write_u32(vwt + 80, 0x10007).unwrap();
        let names = [
            (DESCRIPTOR, descriptor),
            (UINT32_DESCRIPTOR, uint_descriptor),
            (NATIVE_VWT, vwt),
            (TYPE_LOOKUP, 0x7000),
            ("swift_allocObject", 0x7010),
            (HEADER_ADDRESS, 0x7020),
            (FIRST_ELEMENT_ADDRESS, 0x7030),
            ("os_unfair_lock_lock", 0x7040),
            ("os_unfair_lock_unlock", 0x7050),
        ];
        let imports = names
            .into_iter()
            .map(|(name, stub_addr)| ResolvedImport {
                name: name.into(),
                library: None,
                stub_addr,
                known: true,
            })
            .collect::<Vec<_>>();
        let mut registry = StubRegistry::with_builtins();
        registry.set_resolved_imports(&imports);
        install(&mut registry);
        // Verify exact unsupported field shape falls through to the existing
        // type lookup (which returns nil in this isolated test registry).
        mem.write_bytes(0x10880, b"wrong_lock_field\0").unwrap();
        assert_eq!(
            registry.dispatch(TYPE_LOOKUP, [p, 14, 0, 0, 0, 0, 0, 0], 0, 0, 0, &mut mem),
            Some(StubOutcome::Return(0))
        );
        mem.write_bytes(0x10880, b"_os_unfair_lock_opaque\0")
            .unwrap();
        // Minimal guest thunks use actual Swift x20 self convention.
        for (pc, dest) in [(0x12000, 0x7020), (0x12010, 0x7030)] {
            mem.write_u32(pc, 0xaa0003f4).unwrap(); // mov x20,x0
            branch(&mut mem, pc + 4, dest);
        }
        let mut m = Machine::new(CpuState::new(0, 0x20ff0), mem, registry, imports);
        let meta = m
            .call_guest(0x7000, &[p, 14, 0, 0], &[], 128)
            .unwrap()
            .exit_code as u64;
        assert_ne!(meta, 0);
        assert_eq!(
            m.call_guest(0x7000, &[p, 14, 0, 0], &[], 128)
                .unwrap()
                .exit_code as u64,
            meta
        );
        assert_eq!(m.memory.read_u64(meta - 8).unwrap(), vwt);
        assert_eq!(m.memory.read_u32(meta + 0x30).unwrap(), 16);
        let first = m
            .call_guest(0x7010, &[meta, 20, 7], &[], 128)
            .unwrap()
            .exit_code as u64;
        let second = m
            .call_guest(0x7010, &[meta, 20, 7], &[], 128)
            .unwrap()
            .exit_code as u64;
        assert_ne!(first, second);
        for object in [first, second] {
            assert_eq!(m.memory.read_u64(object).unwrap(), meta);
            assert_eq!(m.memory.read_u64(object + 8).unwrap(), PINNED);
            assert_eq!(
                m.call_guest(0x12000, &[object], &[], 128)
                    .unwrap()
                    .exit_code as u64,
                object + 16
            );
            assert_eq!(
                m.call_guest(0x12010, &[object], &[], 128)
                    .unwrap()
                    .exit_code as u64,
                object + 16
            );
        }
        m.memory.write_u32(first + 16, 0).unwrap();
        m.call_guest(0x7040, &[first + 16], &[], 128).unwrap();
        assert_ne!(m.memory.read_u32(first + 16).unwrap(), 0);
        assert_eq!(m.memory.read_u32(second + 16).unwrap(), 0);
        m.call_guest(0x7050, &[first + 16], &[], 128).unwrap();
        assert_eq!(m.memory.read_u32(first + 16).unwrap(), 0);
        assert_eq!(
            m.stubs.dispatch(
                "swift_allocObject",
                [meta, 24, 7, 0, 0, 0, 0, 0],
                0,
                0,
                0,
                &mut m.memory
            ),
            Some(StubOutcome::Exit(134))
        );
        for invalid in [0, first + 16, 0x12080] {
            let mut regs = [0u64; 31];
            regs[20] = invalid;
            assert_eq!(
                m.stubs.dispatch_fp(
                    FIRST_ELEMENT_ADDRESS,
                    [0; 8],
                    [0; 8],
                    0,
                    0,
                    0,
                    regs,
                    &mut m.memory
                ),
                Some(StubOutcome::Exit(134))
            );
        }
        m.memory.write_u64(first, 0).unwrap();
        let mut regs = [0u64; 31];
        regs[20] = first;
        assert_eq!(
            m.stubs.dispatch_fp(
                FIRST_ELEMENT_ADDRESS,
                [0; 8],
                [0; 8],
                0,
                0,
                0,
                regs,
                &mut m.memory
            ),
            Some(StubOutcome::Exit(134))
        );
    }
}
