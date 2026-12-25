//! Scoped Swift _ContiguousArrayStorage<AnyObject> layout and NSArray
//! bridge. The Swift standard-library class descriptor/metaclass is not
//! present in the IPA, so only the compiler-observed metadata size/alignment
//! and native object VWT are modeled. Allocation is a bounded *pinned* tail
//! storage lane, not fabricated nominal reflection or generic metadata/ARC.
//! Source: swiftlang/swift ContiguousArrayBuffer.swift and SwiftNativeNSArray.swift;
//! _ArrayBody is count plus capacity/flags, after the 16-byte heap header.
use super::{
    stub_handler, swift_objc_metadata, FrameworkState, GuestMemory, StubOutcome, StubRegistry,
};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use wineglass_runtime::stubs::{StubArgs, StubHandler};
const TYPE_LOOKUP: &str = "swift_getTypeByMangledNameInContext";
const ARRAY_BRIDGE: &str = "$sSa10FoundationE19_bridgeToObjectiveCSo7NSArrayCyF";
const STORAGE_DESCRIPTOR: &str = "_$ss23_ContiguousArrayStorageCMn";
const NATIVE_VWT: &str = "_$sBoWV";
const INSTANCE_SIZE: u64 = 32;
const ALIGN_MASK: u64 = 7;
const IMMORTAL_RC: u64 = 0x80000004ffffffff;
const MAX_ELEMENTS: u64 = 1024;
const MAX_ALLOCATIONS: usize = 1024;

#[derive(Default)]
struct StorageState {
    metadata: Option<u64>,
    allocations: HashMap<u64, u64>,
}
fn symbolic_storage_type(a: &StubArgs, mem: &GuestMemory) -> bool {
    if a.args[1] != 10 {
        return false;
    }
    let p = a.args[0];
    let Ok(bytes) = mem.read_bytes(p, 10) else {
        return false;
    };
    // Indirect nominal-context symbolic ref followed by generic argument
    // "yXl" (AnyObject): _ContiguousArrayStorage<AnyObject>.
    if bytes[0] != 2 || &bytes[5..] != b"yyXlG" {
        return false;
    }
    let rel = i32::from_le_bytes(bytes[1..5].try_into().unwrap()) as i64;
    let Some(slot) = p.checked_add(1).and_then(|v| v.checked_add_signed(rel)) else {
        return false;
    };
    if slot & 7 != 0 {
        return false;
    }
    let Ok(descriptor) = mem.read_u64(slot) else {
        return false;
    };
    a.addr_names
        .get(&descriptor)
        .is_some_and(|s| s == STORAGE_DESCRIPTOR)
}
fn actual_native_vwt(a: &StubArgs, mem: &GuestMemory) -> Option<u64> {
    // The loader records the materialized data address as well as the old
    // symbol stub. Select only the loader-certified actual VWT.
    a.addr_names
        .iter()
        .find_map(|(&p, name)| (name == NATIVE_VWT && mem.is_native_swift_vwt(p)).then_some(p))
}
impl StorageState {
    fn metadata(&mut self, mem: &mut GuestMemory, a: &StubArgs) -> Option<u64> {
        if let Some(p) = self.metadata {
            return Some(p);
        }
        let vwt = actual_native_vwt(a, mem)?;
        let base = mem.allocate_scratch(4096)?;
        let p = base + 0x100;
        let result = (|| {
            mem.write_bytes(base, &[0; 0x180]).ok()?;
            mem.write_u64(p - 8, vwt).ok()?;
            // No fake ISA, superclass, destroyer, nominal class descriptor,
            // or generic argument metadata. These fields remain absent.
            // Class address point is zero; only verified physical fields
            // needed by the observed tail allocator are exposed.
            mem.write_u32(p + 0x2c, 0).ok()?;
            mem.write_u32(p + 0x30, INSTANCE_SIZE as u32).ok()?;
            mem.write_bytes(p + 0x34, &(ALIGN_MASK as u16).to_le_bytes())
                .ok()?;
            Some(p)
        })();
        if result.is_none() {
            mem.release_scratch(base);
        }
        self.metadata = result;
        if result.is_some() {
            eprintln!("[wineglass:swift] contiguous object array metadata: size 32, alignment 8 (pinned layout)");
        }
        result
    }
    fn allocate(
        &mut self,
        mem: &mut GuestMemory,
        metadata: u64,
        size: u64,
        mask: u64,
    ) -> Option<u64> {
        if self.metadata != Some(metadata)
            || mask != ALIGN_MASK
            || size < INSTANCE_SIZE
            || size > INSTANCE_SIZE + 8 * MAX_ELEMENTS
            || size & 7 != 0
            || self.allocations.len() >= MAX_ALLOCATIONS
        {
            return None;
        }
        let ptr = mem.allocate_scratch(size)?;
        if mem.write_bytes(ptr, &vec![0u8; size as usize]).is_err()
            || mem.write_u64(ptr, metadata).is_err()
            || mem.write_u64(ptr + 8, IMMORTAL_RC).is_err()
        {
            mem.release_scratch(ptr);
            return None;
        }
        // Guest initializes count and capacity/flags and each element. Do
        // not create a component or assume any consent/service response.
        self.allocations.insert(ptr, size);
        if self.allocations.len() == 1 {
            eprintln!(
                "[wineglass:swift] allocated contiguous object array tail: {} element slots",
                (size - INSTANCE_SIZE) / 8
            );
        }
        Some(ptr)
    }
    fn snapshot(&self, mem: &GuestMemory, ptr: u64) -> Option<Vec<u64>> {
        let size = *self.allocations.get(&ptr)?;
        if self.metadata != Some(mem.read_u64(ptr).ok()?)
            || mem.read_u64(ptr + 8).ok()? != IMMORTAL_RC
        {
            return None;
        }
        let count = mem.read_u64(ptr + 16).ok()?;
        let bits = mem.read_u64(ptr + 24).ok()?;
        let capacity = bits >> 1;
        // The modeled AnyObject storage must be verbatim ObjC-bridged.
        if bits & 1 == 0
            || count > capacity
            || capacity > (size - INSTANCE_SIZE) / 8
            || count > MAX_ELEMENTS
        {
            return None;
        }
        let mut elements = Vec::with_capacity(count as usize);
        for i in 0..count {
            let item = mem.read_u64(ptr + INSTANCE_SIZE + 8 * i).ok()?;
            if item == 0 {
                return None;
            }
            elements.push(item);
        }
        Some(elements)
    }
}
fn previous(
    handler: &Option<StubHandler>,
    a: &StubArgs,
    mem: &mut GuestMemory,
    out: &mut Vec<u8>,
) -> StubOutcome {
    handler.as_ref().map_or_else(
        || StubOutcome::Return(0),
        |h| (h.lock().unwrap())(a, mem, out),
    )
}
fn fail(op: &str) -> StubOutcome {
    eprintln!("[wineglass:swift] unsupported contiguous object storage: {op}");
    StubOutcome::Exit(134)
}
fn bridge_objects(
    g: &mut FrameworkState,
    a: &StubArgs,
    mem: &GuestMemory,
    elements: Vec<u64>,
) -> Option<u64> {
    let class = swift_objc_metadata::class_from_metadata(g, a, mem, a.args[1])?;
    let expected = super::resolve_class_name_from_value(&g.objc, mem, &a.addr_names, class)?;
    // The actual SDK passes FIRComponent metadata and had the guest
    // construct the one component. Accept only real registered instances
    // of the requested class (or registered subclasses); don't invent
    // component objects and don't skip non-object/nil elements.
    if elements.iter().any(|&id| {
        !g.objc
            .object_class(id)
            .is_some_and(|n| n == expected.as_str() || g.objc.is_subclass_of(n, &expected))
    }) {
        return None;
    }
    let arr = g.objc.alloc_object("NSArray");
    g.arrays.insert(arr, elements);
    Some(arr)
}
pub(super) fn install(reg: &mut StubRegistry, framework: &Arc<Mutex<FrameworkState>>) {
    if [
        "WINEGLASS_SWIFT_OBJC_METADATA",
        "WINEGLASS_NATIVE_SWIFT_ARC",
    ]
    .iter()
    .any(|name| std::env::var(name).ok().as_deref() == Some("1"))
    {
        install_enabled(reg, framework);
    }
}
fn install_enabled(reg: &mut StubRegistry, framework: &Arc<Mutex<FrameworkState>>) {
    let storage = Arc::new(Mutex::new(StorageState::default()));
    {
        let st = storage.clone();
        let prev = reg.registered_handler(TYPE_LOOKUP);
        reg.register(
            TYPE_LOOKUP,
            stub_handler(move |a, mem, out| {
                if !symbolic_storage_type(a, mem) {
                    return previous(&prev, a, mem, out);
                }
                st.lock()
                    .unwrap()
                    .metadata(mem, a)
                    .map_or_else(|| fail("metadata layout/VWT"), StubOutcome::Return)
            }),
        );
    }
    {
        let st = storage.clone();
        let prev = reg.registered_handler("swift_allocObject");
        reg.register(
            "swift_allocObject",
            stub_handler(move |a, mem, out| {
                let mut s = st.lock().unwrap();
                if s.metadata != Some(a.args[0]) {
                    drop(s);
                    return previous(&prev, a, mem, out);
                }
                s.allocate(mem, a.args[0], a.args[1], a.args[2])
                    .map_or_else(|| fail("tail allocation"), StubOutcome::Return)
            }),
        );
    }
    {
        let st = storage.clone();
        let g = framework.clone();
        let prev = reg.registered_handler(ARRAY_BRIDGE);
        reg.register(
            ARRAY_BRIDGE,
            stub_handler(move |a, mem, out| {
                let s = st.lock().unwrap();
                if !s.allocations.contains_key(&a.args[0]) {
                    drop(s);
                    return previous(&prev, a, mem, out);
                }
                let Some(elements) = s.snapshot(mem, a.args[0]) else {
                    return fail("malformed count/capacity/elements");
                };
                drop(s);
                bridge_objects(&mut g.lock().unwrap(), a, mem, elements).map_or_else(
                    || fail("NSArray element metadata/instances"),
                    StubOutcome::Return,
                )
            }),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use wineglass_runtime::ResolvedImport;
    #[test]
    fn exact_symbolic_storage_layout_and_bounded_tail_allocation() {
        let mut mem = GuestMemory::new();
        mem.map_region(0x10000, 0x2000);
        let mangling = 0x10000u64;
        let slot = 0x10100u64;
        let descriptor = 0x10200u64;
        let vwt = 0x11000u64;
        let mut bytes = [0u8; 10];
        bytes[0] = 2;
        bytes[1..5].copy_from_slice(&((slot - mangling - 1) as i32).to_le_bytes());
        bytes[5..].copy_from_slice(b"yyXlG");
        mem.write_bytes(mangling, &bytes).unwrap();
        mem.write_u64(slot, descriptor).unwrap();
        // The separate, loader-certified reference VWT is also the witness
        // for the validated native class metadata fixture below.
        for (off, value) in [
            (0, vwt + 0x100),
            (8, vwt + 0x180),
            (0x10, vwt + 0x100),
            (0x40, 8),
            (0x48, 8),
        ] {
            mem.write_u64(vwt + off, value).unwrap();
        }
        mem.write_u32(vwt + 0x50, 0x10007).unwrap();
        mem.write_u32(vwt + 0x54, 1).unwrap();
        mem.mark_native_swift_vwt(vwt);
        let mut reg = StubRegistry::new();
        reg.set_resolved_imports(&[
            ResolvedImport {
                name: STORAGE_DESCRIPTOR.into(),
                library: None,
                stub_addr: descriptor,
                known: false,
            },
            ResolvedImport {
                name: NATIVE_VWT.into(),
                library: None,
                stub_addr: vwt,
                known: true,
            },
        ]);
        let framework = Arc::new(Mutex::new(FrameworkState::new()));
        install_enabled(&mut reg, &framework);
        let lookup = |reg: &mut StubRegistry, mem: &mut GuestMemory| {
            reg.dispatch(TYPE_LOOKUP, [mangling, 10, 0, 0, 0, 0, 0, 0], 0, 0, 0, mem)
        };
        let Some(StubOutcome::Return(meta)) = lookup(&mut reg, &mut mem) else {
            panic!("storage metadata");
        };
        assert_ne!(meta, 0);
        assert_eq!(lookup(&mut reg, &mut mem), Some(StubOutcome::Return(meta)));
        assert_eq!(mem.read_u64(meta - 8).unwrap(), vwt);
        assert_eq!(mem.read_u64(meta + 8).unwrap(), 0);
        assert_eq!(mem.read_u64(meta + 0x40).unwrap(), 0); // unsupported reflection
        assert_eq!(mem.read_u32(meta + 0x30).unwrap(), 32);
        assert_eq!(mem.read_bytes(meta + 0x34, 2).unwrap(), vec![7, 0]);
        let Some(StubOutcome::Return(ptr)) = reg.dispatch(
            "swift_allocObject",
            [meta, 40, 7, 0, 0, 0, 0, 0],
            0,
            0,
            0,
            &mut mem,
        ) else {
            panic!("tail allocation");
        };
        assert_eq!(mem.read_u64(ptr).unwrap(), meta);
        assert_eq!(mem.read_u64(ptr + 8).unwrap(), IMMORTAL_RC);
        let mut st = StorageState::default();
        st.metadata = Some(meta);
        st.allocations.insert(ptr, 40);
        let class = 0x10500u64;
        let (ro, name, desc, destroy, isa) =
            (0x10600u64, 0x10700u64, 0x10800u64, 0x10900u64, 0x10a00u64);
        mem.write_u64(class - 16, destroy).unwrap();
        mem.write_u64(class - 8, vwt).unwrap();
        mem.write_u64(class, isa).unwrap();
        mem.write_u64(class + 32, ro | 2).unwrap();
        mem.write_u32(class + 48, 24).unwrap();
        mem.write_u32(class + 52, 7).unwrap();
        mem.write_u32(class + 56, 96).unwrap();
        mem.write_u32(class + 60, 16).unwrap();
        mem.write_u64(class + 64, desc).unwrap();
        mem.write_u32(desc, 0x10).unwrap();
        mem.write_u64(ro + 24, name).unwrap();
        mem.write_bytes(name, b"FIRComponent\0").unwrap();
        mem.write_u32(destroy, 0xd65f03c0).unwrap();
        mem.mark_image_executable(destroy, 4);
        let id = {
            let mut g = framework.lock().unwrap();
            g.guest_classes.insert("FIRComponent".into(), class);
            g.objc.alloc_object("FIRComponent")
        };
        mem.write_u64(ptr + 16, 1).unwrap();
        mem.write_u64(ptr + 24, 3).unwrap();
        mem.write_u64(ptr + 32, id).unwrap();
        assert_eq!(st.snapshot(&mem, ptr), Some(vec![id]));
        let Some(StubOutcome::Return(arr)) = reg.dispatch(
            ARRAY_BRIDGE,
            [ptr, class, 0, 0, 0, 0, 0, 0],
            0,
            0,
            0,
            &mut mem,
        ) else {
            panic!("real NSArray bridge");
        };
        assert_eq!(framework.lock().unwrap().arrays[&arr], vec![id]);
        mem.write_u64(ptr + 24, 5).unwrap();
        assert_eq!(st.snapshot(&mem, ptr), None);
        mem.write_u64(ptr + 24, 3).unwrap();
        mem.write_u64(ptr + 32, 0).unwrap();
        assert_eq!(st.snapshot(&mem, ptr), None);
        assert!(st.allocate(&mut mem, meta, 40, 3).is_none());
        assert!(st
            .allocate(&mut mem, meta, INSTANCE_SIZE + 8 * (MAX_ELEMENTS + 1), 7)
            .is_none());
        mem.write_bytes(mangling + 5, b"yyXlX").unwrap();
        assert_eq!(lookup(&mut reg, &mut mem), Some(StubOutcome::Return(0)));
    }
}
