//! Narrow Swift 5 ABI completion for compiler-emitted singleton class metadata.
//! Supports certified non-generic native root classes (SwiftObject or a
//! verified native private root) with one or four fields, static vtable and
//! standard Objective-C class/ivar records. This does
//! not implement arbitrary Swift generic metadata or ObjC superclass layout.
use super::{
    stub_handler, GuestCallback, GuestCallbackResult, StubArgs, StubOutcome, StubRegistry,
};
use crate::memory::GuestMemory;
use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
};

// Swift ABI ClassDescriptor, ClassMetadata and ClassROData on Darwin ARM64.
// This descriptor flag shape is a unique, non-generic Class with singleton
// initialization and a static vtable, without a resilient superclass.
const DESCRIPTOR_FLAGS: u32 = 0x80010050;
const CLASS_LAYOUT_STATIC_VTABLE: u64 = 0x100;
const NATIVE_ROOT: &str = "OBJC_CLASS_$__TtCs12_SwiftObject";
const HEAP_HEADER: u64 = 16;
const HEAP_ALIGN_MASK: u64 = 7;
const MAX_FIELD_SIZE: u64 = 1024 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Shape {
    descriptor: u64,
    cache: u64,
    metadata: u64,
    completion: u64,
    rodata: u64,
    vector: u64,
    ivars: u64,
    fields: usize,
    ivar_offsets: [u64; 4],
    private_logger: bool,
}

fn relative(mem: &GuestMemory, field: u64) -> Option<u64> {
    let delta = mem.read_u32(field).ok()? as i32 as i64;
    if delta == 0 {
        return None;
    }
    field.checked_add_signed(delta)
}

fn shape(mem: &GuestMemory, descriptor: u64, imports: &HashMap<u64, String>) -> Option<Shape> {
    if descriptor % 4 != 0 || !mem.is_mapped(descriptor, 72) {
        return None;
    }
    let u32_at = |off| mem.read_u32(descriptor + off).ok();
    if u32_at(0)? != DESCRIPTOR_FLAGS || u32_at(20)? != 0 || u32_at(24)? != 3 || u32_at(40)? != 10 {
        return None;
    }
    // Exact compiler static-vtable shapes. The private root logger has two
    // vtable entries and no imported superclass, unlike SwiftObject roots.
    let (fields, positive, immediate, vtable, methods, private_logger) = match (
        u32_at(28)?,
        u32_at(32)?,
        u32_at(36)?,
        u32_at(56)?,
        u32_at(60)?,
    ) {
        (12, 2, 1, 11, 1) => (1usize, 12u32, 2, 11, 1, false),
        (13, 3, 1, 11, 2) => (1usize, 13u32, 3, 11, 2, true),
        (24, 14, 4, 14, 10) => (4usize, 24u32, 14, 14, 10, false),
        _ => return None,
    };
    if u32_at(32)? != immediate
        || u32_at(56)? != vtable
        || !mem.is_mapped(descriptor, 64 + 8 * methods)
    {
        return None;
    }
    let class_size = (positive + 3) * 8;
    let cache = relative(mem, descriptor + 44)?;
    let metadata = relative(mem, descriptor + 48)?;
    let completion = relative(mem, descriptor + 52)?;
    if cache % 8 != 0
        || metadata % 8 != 0
        || completion % 4 != 0
        || !mem.is_mapped(cache, 24)
        || !mem.is_mapped(metadata.checked_sub(24)?, u64::from(class_size))
        || !mem.is_mapped(completion, 4)
    {
        return None;
    }
    // Validate the compiler-emitted metadata address point, and the formal
    // native root class identity from the loader's mapped import symbols.
    if mem.read_u64(metadata + 64).ok()? != descriptor
        || mem.read_u32(metadata + 56).ok()? != class_size
        || mem.read_u32(metadata + 60).ok()? != 24
        || mem.read_u32(metadata + 40).ok()? != 2
        || mem.read_u32(metadata + 44).ok()? != 0
    {
        return None;
    }
    let super_ptr = mem.read_u64(metadata + 8).ok()?;
    let data = mem.read_u64(metadata + 32).ok()?;
    // The low tag bits are runtime flags, not part of the class_ro_t pointer.
    let rodata = data & !7;
    if !mem.is_mapped(rodata, 64) || mem.read_u32(rodata + 4).ok()? != HEAP_HEADER as u32 {
        return None;
    }
    if private_logger {
        // Unlike the imported SwiftObject root, this compiler-emitted native
        // private root has null superclass, legacy Swift tag, and a private
        // context nested in its module descriptor. Validate the actual type
        // and RO identity; the vtable tuple alone is insufficient.
        let parent = relative(mem, descriptor + 4)?;
        let module = relative(mem, parent + 4)?;
        if super_ptr != 0
            || data & 7 != 1
            || mem.read_u32(parent).ok()? != 0x42
            || mem.read_u32(module).ok()? != 0
            || mem
                .read_cstring(relative(mem, module + 8)?, 128)
                .ok()?
                .as_str()
                != "IronSource"
            || mem
                .read_cstring(relative(mem, descriptor + 8)?, 128)
                .ok()?
                .as_str()
                != "SDKPrivateSwiftLogger"
            || mem.read_u32(rodata).ok()? != 0x80
            || !matches!(mem.read_u32(rodata + 8).ok()?, 16 | 24)
        {
            return None;
        }
        let ro_name = mem
            .read_cstring(mem.read_u64(rodata + 24).ok()?, 128)
            .ok()?;
        let private_hash = ro_name
            .strip_prefix("_TtC10IronSourceP33_")?
            .strip_suffix("21SDKPrivateSwiftLogger")?;
        if private_hash.len() != 32 || !private_hash.bytes().all(|b| b.is_ascii_hexdigit()) {
            return None;
        }
    } else if imports.get(&super_ptr)?.trim_start_matches('_') != NATIVE_ROOT || data & 7 != 2 {
        return None;
    }
    let ivars = mem.read_u64(rodata + 48).ok()?;
    if ivars % 8 != 0
        || !mem.is_mapped(ivars, 8 + 32 * fields as u64)
        || mem.read_u32(ivars).ok()? != 32
        || mem.read_u32(ivars + 4).ok()? != fields as u32
    {
        return None;
    }
    let mut ivar_offsets = [0; 4];
    for (i, p) in ivar_offsets[..fields].iter_mut().enumerate() {
        *p = mem.read_u64(ivars + 8 + 32 * i as u64).ok()?;
        if *p % 8 != 0 || !mem.is_mapped(*p, 8) {
            return None;
        }
    }
    if private_logger {
        let entry = ivars + 8;
        let name = mem.read_u64(entry + 8).ok()?;
        if mem.read_cstring(name, 128).ok()?.as_str() != "logger"
            || !matches!(
                (
                    mem.read_u32(entry + 24).ok()?,
                    mem.read_u32(entry + 28).ok()?
                ),
                (0, 0) | (3, 8)
            )
        {
            return None;
        }
    }
    // Verify the four-field metadata's fixed field identities, rather than
    // accepting arbitrary static classes with an accidentally similar count.
    if fields == 4 {
        for (i, name) in [
            "currentTime",
            "settings",
            "backgroundTime",
            "initiateSessionStart",
        ]
        .iter()
        .enumerate()
        {
            let p = mem.read_u64(ivars + 16 + 32 * i as u64).ok()?;
            if mem.read_cstring(p, 128).ok()?.as_str() != *name {
                return None;
            }
        }
        if mem.read_u64(ivar_offsets[0]).ok() != Some(16)
            || mem.read_u64(ivar_offsets[1]).ok() != Some(32)
        {
            return None;
        }
    }
    Some(Shape {
        descriptor,
        cache,
        metadata,
        completion,
        rodata,
        vector: metadata + 80,
        ivars,
        fields,
        ivar_offsets,
        private_logger,
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Layout {
    offset: u64,
    size: u32,
    field_size: u32,
    align_mask: u16,
    field_align_mask: u64,
}

fn field_layout(mem: &GuestMemory, field_types: u64) -> Option<Layout> {
    field_layout_at(mem, field_types, HEAP_HEADER)
}
fn field_layout_at(mem: &GuestMemory, field_types: u64, cursor: u64) -> Option<Layout> {
    let layout = mem.read_u64(field_types).ok()?;
    if !mem.is_mapped(layout, 24) {
        return None;
    }
    let size = mem.read_u64(layout).ok()?;
    let stride = mem.read_u64(layout + 8).ok()?;
    let flags = mem.read_u32(layout + 16).ok()?;
    let align = u64::from(flags & 0xff);
    // Swift ABI maximum alignment 16; incomplete layout cannot be published.
    if size == 0
        || size > MAX_FIELD_SIZE
        || stride < size
        || stride > MAX_FIELD_SIZE + 16
        || !((align + 1).is_power_of_two())
        || align > 15
        || stride & align != 0
        || flags & 0x400000 != 0
    {
        return None;
    }
    let offset = cursor.checked_add(align)? & !align;
    let total = offset.checked_add(size)?;
    Some(Layout {
        offset,
        size: u32::try_from(total).ok()?,
        field_size: u32::try_from(size).ok()?,
        align_mask: HEAP_ALIGN_MASK.max(align) as u16,
        field_align_mask: align,
    })
}

// On Swift's non-generic Objective-C-interoperable path the compiler's ivar
// offset global is also updated. If the resilient layout differs, clone the
// original ivar descriptor array before replacing its layout information.
fn apply_layouts(mem: &mut GuestMemory, s: Shape, fields: &[Layout]) -> Option<()> {
    if fields.len() != s.fields {
        return None;
    }
    let mut copy_needed = false;
    for (i, l) in fields.iter().enumerate() {
        let entry = s.ivars + 8 + 32 * i as u64;
        if mem.read_u32(entry + 28).ok()? != l.field_size
            || mem.read_u32(entry + 24).ok()? != (l.field_align_mask + 1).trailing_zeros()
        {
            copy_needed = true;
        }
        // A nonzero compiler-emitted offset can be in read-only __TEXT.
        // Never overwrite a fixed layout constant or a conflicting value.
        let old = mem.read_u64(s.ivar_offsets[i]).ok()?;
        if old != 0 && old != l.offset {
            return None;
        }
    }
    if copy_needed {
        let bytes = 8 + 32 * s.fields as u64;
        let copy = mem.read_bytes(s.ivars, bytes as usize).ok()?;
        let new_ivars = mem.allocate_scratch(bytes)?;
        mem.write_bytes(new_ivars, &copy).ok()?;
        for (i, l) in fields.iter().enumerate() {
            let entry = new_ivars + 8 + 32 * i as u64;
            let log_align = (l.field_align_mask + 1).trailing_zeros();
            if mem.read_u32(entry + 28).ok()? != l.field_size
                || mem.read_u32(entry + 24).ok()? != log_align
            {
                mem.write_u64(entry + 16, 0).ok()?;
                mem.write_u32(entry + 24, log_align).ok()?;
                mem.write_u32(entry + 28, l.field_size).ok()?;
            }
        }
        mem.write_u64(s.rodata + 48, new_ivars).ok()?;
    }
    for (i, l) in fields.iter().enumerate() {
        mem.write_u64(s.vector + 8 * i as u64, l.offset).ok()?;
        if mem.read_u64(s.ivar_offsets[i]).ok()? == 0 {
            mem.write_u64(s.ivar_offsets[i], l.offset).ok()?;
        }
    }
    let size = fields.last()?.size;
    let alignment = fields.iter().map(|l| l.align_mask).max()?;
    mem.write_u32(s.metadata + 48, size).ok()?;
    mem.write_bytes(s.metadata + 52, &alignment.to_le_bytes())
        .ok()?;
    mem.write_u32(s.rodata + 8, size).ok()?;
    Some(())
}
fn class_fields(mem: &GuestMemory, s: Shape, field_types: u64) -> Option<Vec<Layout>> {
    let mut fields = Vec::with_capacity(s.fields);
    let mut cursor = HEAP_HEADER;
    for i in 0..s.fields {
        let l = if i == 0 {
            field_layout(mem, field_types)?
        } else {
            field_layout_at(mem, field_types.checked_add(8 * i as u64)?, cursor)?
        };
        cursor = u64::from(l.size);
        fields.push(l);
    }
    if s.private_logger {
        // The guest supplies the actual resilient Logger value-witness layout
        // (one retained OSLog reference), not an invented class field size.
        let l = fields.first()?;
        let witness_layout = mem.read_u64(field_types).ok()?;
        if (l.offset, l.field_size, l.field_align_mask) != (16, 8, 7)
            || mem.read_u64(witness_layout + 8).ok()? != 8
            || mem.read_u32(witness_layout + 16).ok()? != 0x10007
        {
            return None;
        }
    }
    // Only the verified SessionInitiator four-field layout is supported.
    if s.fields == 4 {
        for (l, expected) in fields.iter().zip([(16, 16), (32, 40), (72, 8), (80, 16)]) {
            if (l.offset, l.field_size) != expected || l.field_align_mask != 7 {
                return None;
            }
        }
    }
    Some(fields)
}
fn finished(mem: &GuestMemory, s: Shape) -> bool {
    let Some(size) = mem.read_u32(s.metadata + 48).ok() else {
        return false;
    };
    if mem.read_u32(s.rodata + 8).ok() != Some(size) {
        return false;
    }
    let mut previous = 0;
    for i in 0..s.fields {
        let Some(offset) = mem.read_u64(s.vector + 8 * i as u64).ok() else {
            return false;
        };
        if offset < HEAP_HEADER
            || offset >= u64::from(size)
            || offset <= previous
            || mem.read_u64(s.ivar_offsets[i]).ok() != Some(offset)
        {
            return false;
        }
        previous = offset;
    }
    true
}

// Only print known compiler metadata about the narrowly supported class, not
// values from the guest object or arbitrary guest strings. This makes a new
// layout rejection diagnosable without another full startup trace.
fn diagnose_private_logger_shape(mem: &GuestMemory, desc: u64) {
    let Some(name) = relative(mem, desc.saturating_add(8)) else {
        return;
    };
    if mem.read_cstring(name, 128).ok().as_deref() != Some("SDKPrivateSwiftLogger") {
        return;
    }
    let fields = [0u64, 20, 24, 28, 32, 36, 40, 56, 60]
        .map(|off| desc.checked_add(off).and_then(|p| mem.read_u32(p).ok()));
    let parent = relative(mem, desc + 4);
    let module = parent.and_then(|p| relative(mem, p + 4));
    let module_matches = module
        .and_then(|p| relative(mem, p + 8))
        .and_then(|p| mem.read_cstring(p, 128).ok())
        .as_deref()
        == Some("IronSource");
    let metadata = relative(mem, desc + 48);
    let super_ptr = metadata.and_then(|p| mem.read_u64(p + 8).ok());
    let data = metadata.and_then(|p| mem.read_u64(p + 32).ok());
    let meta_fields =
        [40u64, 44, 48, 56, 60].map(|off| metadata.and_then(|p| mem.read_u32(p + off).ok()));
    let ro = data.map(|p| p & !7);
    let ro_fields = [0u64, 4, 8].map(|off| ro.and_then(|p| mem.read_u32(p + off).ok()));
    let ivars = ro.and_then(|p| mem.read_u64(p + 48).ok());
    let ivar_fields = [0u64, 4, 32, 36].map(|off| ivars.and_then(|p| mem.read_u32(p + off).ok()));
    let ivar_name_matches = ivars
        .and_then(|p| mem.read_u64(p + 16).ok())
        .and_then(|p| mem.read_cstring(p, 128).ok())
        .as_deref()
        == Some("logger");
    eprintln!("[Swift] private Logger class shape rejected: descriptor_fields={fields:?} parent_flag={:?} module_matches={module_matches} super={super_ptr:?} data_tag={:?} metadata_fields={meta_fields:?} ro_fields={ro_fields:?} ivar_fields={ivar_fields:?} ivar_name_matches={ivar_name_matches}", parent.and_then(|p| mem.read_u32(p).ok()), data.map(|p|p&7));
}

fn unsupported(reason: &str) -> StubOutcome {
    eprintln!("[Swift] unsupported singleton class metadata: {reason}");
    StubOutcome::Exit(134)
}

pub(super) fn install(reg: &mut StubRegistry) {
    let generic = super::swift_generic_metadata::install(reg);
    let active = Arc::new(Mutex::new(HashMap::<u64, Shape>::new()));
    let pending = active.clone();
    reg.register(
        "swift_getSingletonMetadata",
        stub_handler(move |a: &StubArgs, mem, _| {
            // Blocking complete request. Do not claim completion for a dependency
            // which would require Swift's full asynchronous metadata cache graph.
            if a.args[0] != 0 {
                return unsupported("metadata request is not blocking complete");
            }
            let Some(s) = shape(mem, a.args[1], &a.addr_names) else {
                diagnose_private_logger_shape(mem, a.args[1]);
                return unsupported("descriptor shape or root class");
            };
            if mem.read_u64(s.cache).ok() == Some(s.metadata) {
                return if finished(mem, s) {
                    StubOutcome::Return2(s.metadata, 0)
                } else {
                    unsupported("incomplete cache")
                };
            }
            if mem.read_u64(s.cache).ok() != Some(0)
                || mem.read_u64(s.cache + 8).ok() != Some(0)
                || mem.read_u64(s.cache + 16).ok() != Some(0)
                || mem.read_u32(s.metadata + 48).ok() != Some(0)
            {
                return unsupported("unexpected metadata cache state");
            }
            {
                let mut active = active.lock().unwrap();
                if active.contains_key(&s.metadata) {
                    return unsupported("recursive/concurrent completion");
                }
                active.insert(s.metadata, s);
            }
            let Some(ctx) = mem.allocate_scratch(32) else {
                active.lock().unwrap().remove(&s.metadata);
                return unsupported("completion context allocation");
            };
            if mem.write_bytes(ctx, &[0; 32]).is_err() {
                active.lock().unwrap().remove(&s.metadata);
                mem.release_scratch(ctx);
                return unsupported("completion context mapping");
            }
            let active = active.clone();
            StubOutcome::GuestCallback(
                GuestCallback::new(
                    s.completion,
                    [s.metadata, ctx, 0, 0, 0, 0, 0, 0],
                    move |ret, mem| {
                        active.lock().unwrap().remove(&s.metadata);
                        if ret.x[0] != 0 {
                            return GuestCallbackResult::Fail(
                                "singleton metadata completion dependency unsupported",
                            );
                        }
                        if !finished(mem, s) {
                            return GuestCallbackResult::Fail(
                                "singleton metadata layout not initialized",
                            );
                        }
                        if mem.write_u64(s.cache, s.metadata).is_err() {
                            return GuestCallbackResult::Fail("singleton metadata cache unmapped");
                        }
                        GuestCallbackResult::Return2(s.metadata, 0)
                    },
                )
                .with_scratch(ctx),
            )
        }),
    );
    // Both Swift 5 ABI entry points accept identical field-layout arguments
    // and return a MetadataDependency. The *update* path recomputes a
    // statically-emitted class's field vector and ObjC ivar globals; on our
    // supported native-root/static-vtable shape there is no inherited vtable
    // or superclass offset to initialize, so both calls use the same layout.
    let layout_handler = stub_handler(move |a, mem, _| {
        let Some(s) = pending.lock().unwrap().get(&a.args[0]).copied() else {
            return generic
                .init_class(a, mem)
                .unwrap_or_else(|| unsupported("class not being completed"));
        };
        if a.args[1] != CLASS_LAYOUT_STATIC_VTABLE
            || a.args[2] != s.fields as u64
            || a.args[4] != s.vector
        {
            return unsupported("class layout flags or field vector");
        }
        let Some(fields) = class_fields(mem, s, a.args[3]) else {
            return unsupported("invalid or incomplete field layout");
        };
        if apply_layouts(mem, s, &fields).is_none() {
            return unsupported("could not initialize class layout");
        }
        StubOutcome::Return2(0, 0) // null MetadataDependency
    });
    reg.register("swift_initClassMetadata2", layout_handler.clone());
    reg.register("swift_updateClassMetadata2", layout_handler);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn four_field_singleton_preserves_fixed_offsets_and_completes_actual_layout() {
        let mut m = GuestMemory::new();
        m.map_region(0x10000, 0x4000);
        let (desc, cache, meta, completion, rodata, ivars, globals, root, types, layouts) = (
            0x10100u64, 0x10200u64, 0x10300u64, 0x10400u64, 0x10500u64, 0x10600u64, 0x10700u64,
            0x10800u64, 0x10900u64, 0x10a00u64,
        );
        for (off, val) in [
            (0, DESCRIPTOR_FLAGS),
            (24, 3),
            (28, 24),
            (32, 14),
            (36, 4),
            (40, 10),
            (56, 14),
            (60, 10),
        ] {
            m.write_u32(desc + off, val).unwrap();
        }
        for (off, target) in [(44, cache), (48, meta), (52, completion)] {
            m.write_u32(desc + off, (target - desc - off) as u32)
                .unwrap();
        }
        m.write_u64(meta + 8, root).unwrap();
        m.write_u64(meta + 32, rodata | 2).unwrap();
        m.write_u32(meta + 40, 2).unwrap();
        m.write_u32(meta + 56, 216).unwrap();
        m.write_u32(meta + 60, 24).unwrap();
        m.write_u64(meta + 64, desc).unwrap();
        m.write_u32(rodata + 4, 16).unwrap();
        m.write_u32(rodata + 8, 88).unwrap();
        m.write_u64(rodata + 48, ivars).unwrap();
        m.write_u32(ivars, 32).unwrap();
        m.write_u32(ivars + 4, 4).unwrap();
        for (i, (name, size, align)) in [
            ("currentTime", 16u32, 3u32),
            ("settings", 40, 3),
            ("backgroundTime", 0, 0),
            ("initiateSessionStart", 16, 3),
        ]
        .into_iter()
        .enumerate()
        {
            let entry = ivars + 8 + 32 * i as u64;
            let name_addr = 0x10c00 + 64 * i as u64;
            m.write_u64(entry, globals + 8 * i as u64).unwrap();
            m.write_u64(entry + 8, name_addr).unwrap();
            m.write_bytes(name_addr, format!("{name}\0").as_bytes())
                .unwrap();
            m.write_u32(entry + 24, align).unwrap();
            m.write_u32(entry + 28, size).unwrap();
        }
        m.write_u64(globals, 16).unwrap();
        m.write_u64(globals + 8, 32).unwrap();
        let imports = HashMap::from([(root, NATIVE_ROOT.to_owned())]);
        let s = shape(&m, desc, &imports).expect("four-field root shape");
        assert!(!finished(&m, s));
        for (i, size) in [16u64, 40, 8, 16].into_iter().enumerate() {
            let p = layouts + 32 * i as u64;
            m.write_u64(types + 8 * i as u64, p).unwrap();
            m.write_u64(p, size).unwrap();
            m.write_u64(p + 8, size).unwrap();
            m.write_u32(p + 16, 7).unwrap();
        }
        let fields = class_fields(&m, s, types).unwrap();
        assert_eq!(
            fields.iter().map(|l| l.offset).collect::<Vec<_>>(),
            [16, 32, 72, 80]
        );
        assert!(apply_layouts(&mut m, s, &fields).is_some());
        assert!(finished(&m, s));
        assert_eq!(m.read_u32(meta + 48).unwrap(), 96);
        assert_eq!(m.read_u32(rodata + 8).unwrap(), 96);
        assert_eq!(m.read_u64(globals).unwrap(), 16);
        assert_eq!(m.read_u64(globals + 8).unwrap(), 32);
        assert_eq!(m.read_u64(globals + 16).unwrap(), 72);
        assert_eq!(m.read_u64(globals + 24).unwrap(), 80);
        let updated = m.read_u64(rodata + 48).unwrap();
        assert_ne!(updated, ivars);
        assert_eq!(m.read_u32(updated + 8 + 64 + 28).unwrap(), 8);
        assert_eq!(m.read_u32(ivars + 8 + 64 + 28).unwrap(), 0);
        assert!(shape(&m, desc, &imports).is_some());
        m.write_u64(layouts + 64, 16).unwrap();
        m.write_u64(layouts + 72, 16).unwrap();
        assert!(class_fields(&m, s, types).is_none());
        m.write_u32(desc + 36, 3).unwrap();
        assert!(shape(&m, desc, &imports).is_none());
    }
    #[test]
    fn private_logger_singleton_sets_actual_resilient_ivar_offset() {
        let mut m = GuestMemory::new();
        m.map_region(0x10000, 0x4000);
        let (desc, cache, meta, completion, ro, ivars, global, types, layout) = (
            0x10100u64, 0x10200u64, 0x10300u64, 0x10400u64, 0x10500u64, 0x10600u64, 0x10700u64,
            0x10800u64, 0x10900u64,
        );
        let (parent, module, module_name, desc_name, ro_name, field_name) = (
            0x10a00u64, 0x10a20u64, 0x10b00u64, 0x10b40u64, 0x10b80u64, 0x10c00u64,
        );
        for (off, val) in [
            (0, DESCRIPTOR_FLAGS),
            (24, 3),
            (28, 13),
            (32, 3),
            (36, 1),
            (40, 10),
            (56, 11),
            (60, 2),
        ] {
            m.write_u32(desc + off, val).unwrap();
        }
        for (field, target) in [
            (desc + 4, parent),
            (desc + 8, desc_name),
            (desc + 44, cache),
            (desc + 48, meta),
            (desc + 52, completion),
            (parent + 4, module),
            (module + 8, module_name),
        ] {
            m.write_u32(field, (target as i64 - field as i64) as u32)
                .unwrap();
        }
        m.write_u32(parent, 0x42).unwrap();
        m.write_bytes(module_name, b"IronSource\0").unwrap();
        m.write_bytes(desc_name, b"SDKPrivateSwiftLogger\0")
            .unwrap();
        m.write_bytes(
            ro_name,
            b"_TtC10IronSourceP33_0123456789ABCDEF0123456789ABCDEF21SDKPrivateSwiftLogger\0",
        )
        .unwrap();
        m.write_bytes(field_name, b"logger\0").unwrap();
        m.write_u64(meta + 32, ro | 1).unwrap();
        m.write_u32(meta + 40, 2).unwrap();
        m.write_u32(meta + 56, 128).unwrap();
        m.write_u32(meta + 60, 24).unwrap();
        m.write_u64(meta + 64, desc).unwrap();
        m.write_u32(ro, 0x80).unwrap();
        m.write_u32(ro + 4, 16).unwrap();
        m.write_u32(ro + 8, 16).unwrap();
        m.write_u64(ro + 24, ro_name).unwrap();
        m.write_u64(ro + 48, ivars).unwrap();
        m.write_u32(ivars, 32).unwrap();
        m.write_u32(ivars + 4, 1).unwrap();
        m.write_u64(ivars + 8, global).unwrap();
        m.write_u64(ivars + 16, field_name).unwrap();
        // The compiler-emitted ivar starts with unresolved size AND alignment
        // equal to zero; runtime fills in both from the value witness layout.
        assert_eq!(m.read_u32(ivars + 32).unwrap(), 0);
        assert_eq!(m.read_u32(ivars + 36).unwrap(), 0);
        m.write_u64(types, layout).unwrap();
        m.write_u64(layout, 8).unwrap();
        m.write_u64(layout + 8, 8).unwrap();
        m.write_u32(layout + 16, 0x10007).unwrap();
        let imports = HashMap::new();
        let s = shape(&m, desc, &imports).expect("certified native private root");
        m.write_u32(ivars + 32, 1).unwrap();
        assert!(shape(&m, desc, &imports).is_none());
        m.write_u32(ivars + 32, 0).unwrap();
        assert!(!finished(&m, s));
        assert_eq!(m.read_u64(global).unwrap(), 0);
        let mut registry = StubRegistry::with_builtins();
        let Some(StubOutcome::GuestCallback(callback)) = registry.dispatch(
            "_swift_getSingletonMetadata",
            [0, desc, 0, 0, 0, 0, 0, 0],
            0,
            0,
            0,
            &mut m,
        ) else {
            panic!("expected native completion callback")
        };
        assert_eq!(callback.addr, completion);
        assert_eq!(callback.args[0], meta);
        assert_eq!(
            registry.dispatch(
                "_swift_initClassMetadata2",
                [
                    meta,
                    CLASS_LAYOUT_STATIC_VTABLE,
                    1,
                    types,
                    meta + 80,
                    0,
                    0,
                    0
                ],
                0,
                0,
                0,
                &mut m
            ),
            Some(StubOutcome::Return2(0, 0))
        );
        assert_eq!(
            (callback.resume)(
                super::super::GuestCallbackReturn {
                    x: [0; 8],
                    fp: [0; 8]
                },
                &mut m
            ),
            GuestCallbackResult::Return2(meta, 0)
        );
        for scratch in callback.scratch {
            m.release_scratch(scratch);
        }
        assert_eq!(m.read_u64(global).unwrap(), 16);
        assert_eq!(m.read_u64(meta + 80).unwrap(), 16);
        assert_eq!(m.read_u32(meta + 48).unwrap(), 24);
        assert_eq!(m.read_bytes(meta + 52, 2).unwrap(), [7, 0]);
        assert_eq!(m.read_u32(ro + 8).unwrap(), 24);
        let actual_ivars = m.read_u64(ro + 48).unwrap();
        assert_ne!(actual_ivars, ivars);
        assert_eq!(m.read_u32(actual_ivars + 32).unwrap(), 3);
        assert_eq!(m.read_u32(actual_ivars + 36).unwrap(), 8);
        assert!(finished(&m, shape(&m, desc, &imports).unwrap()));
        assert_eq!(
            registry.dispatch(
                "_swift_getSingletonMetadata",
                [0, desc, 0, 0, 0, 0, 0, 0],
                0,
                0,
                0,
                &mut m
            ),
            Some(StubOutcome::Return2(meta, 0))
        );
        m.write_u32(layout + 16, 7).unwrap();
        assert!(class_fields(&m, s, types).is_none());
        m.write_bytes(field_name, b"other!\0").unwrap();
        assert!(shape(&m, desc, &imports).is_none());
    }

    #[test]
    fn root_class_field_uses_actual_resilient_layout_and_updates_ivar() {
        let mut m = GuestMemory::new();
        m.map_region(0x10000, 0x2000);
        let (desc, cache, meta, completion, rodata, ivars, global, root) = (
            0x10100u64, 0x10200u64, 0x10300u64, 0x10400u64, 0x10500u64, 0x10600u64, 0x10700u64,
            0x10800u64,
        );
        for (off, val) in [
            (0, DESCRIPTOR_FLAGS),
            (24, 3),
            (28, 12),
            (32, 2),
            (36, 1),
            (40, 10),
            (56, 11),
            (60, 1),
        ] {
            m.write_u32(desc + off, val).unwrap();
        }
        for (off, target) in [(44, cache), (48, meta), (52, completion)] {
            m.write_u32(desc + off, (target - desc - off) as u32)
                .unwrap();
        }
        m.write_u64(meta + 8, root).unwrap();
        m.write_u64(meta + 32, rodata | 2).unwrap();
        m.write_u32(meta + 40, 2).unwrap();
        m.write_u32(meta + 56, 120).unwrap();
        m.write_u32(meta + 60, 24).unwrap();
        m.write_u64(meta + 64, desc).unwrap();
        m.write_u32(rodata + 4, 16).unwrap();
        m.write_u32(rodata + 8, 16).unwrap();
        m.write_u64(rodata + 48, ivars).unwrap();
        m.write_u32(ivars, 32).unwrap();
        m.write_u32(ivars + 4, 1).unwrap();
        m.write_u64(ivars + 8, global).unwrap();
        let imports = HashMap::from([(root, NATIVE_ROOT.to_owned())]);
        let s = shape(&m, desc, &imports).expect("valid class shape");
        assert!(!finished(&m, s));
        let types = 0x10900;
        let layout = 0x10a00;
        m.write_u64(types, layout).unwrap();
        m.write_u64(layout, 16).unwrap();
        m.write_u64(layout + 8, 16).unwrap();
        m.write_u32(layout + 16, 7).unwrap();
        let l = field_layout(&m, types).unwrap();
        assert_eq!(l.offset, 16);
        assert_eq!(l.size, 32);
        // Exercise the real imported `update` symbol during the singleton
        // completion, not just the shared field-layout helper.
        let mut registry = StubRegistry::with_builtins();
        registry.set_resolved_imports(&[crate::ResolvedImport {
            name: format!("_{NATIVE_ROOT}"),
            stub_addr: root,
            known: false,
            library: None,
        }]);
        let Some(StubOutcome::GuestCallback(callback)) = registry.dispatch(
            "_swift_getSingletonMetadata",
            [0, desc, 0, 0, 0, 0, 0, 0],
            0,
            0,
            0,
            &mut m,
        ) else {
            panic!("singleton must request native completion")
        };
        assert_eq!(callback.addr, completion);
        assert_eq!(callback.args[0], meta);
        assert_eq!(m.read_u64(cache).unwrap(), 0);
        assert_eq!(
            registry.dispatch(
                "_swift_updateClassMetadata2",
                [
                    meta,
                    CLASS_LAYOUT_STATIC_VTABLE,
                    1,
                    types,
                    meta + 80,
                    0,
                    0,
                    0
                ],
                0,
                0,
                0,
                &mut m
            ),
            Some(StubOutcome::Return2(0, 0))
        );
        assert_eq!(
            (callback.resume)(
                super::super::GuestCallbackReturn {
                    x: [0; 8],
                    fp: [0; 8]
                },
                &mut m
            ),
            GuestCallbackResult::Return2(meta, 0)
        );
        assert_eq!(m.read_u64(cache).unwrap(), meta);
        assert_eq!(
            registry.dispatch(
                "_swift_getSingletonMetadata",
                [0, desc, 0, 0, 0, 0, 0, 0],
                0,
                0,
                0,
                &mut m
            ),
            Some(StubOutcome::Return2(meta, 0))
        );
        for scratch in callback.scratch {
            m.release_scratch(scratch);
        }
        assert!(finished(&m, s));
        assert_eq!(m.read_u64(global).unwrap(), 16);
        assert_eq!(m.read_u32(meta + 48).unwrap(), 32);
        let copied = m.read_u64(rodata + 48).unwrap();
        assert_ne!(copied, ivars);
        assert_eq!(m.read_u32(copied + 36).unwrap(), 16);
        assert_eq!(m.read_u32(copied + 32).unwrap(), 3);
        assert_eq!(m.read_u32(ivars + 36).unwrap(), 0);
        assert!(shape(&m, desc, &imports).is_some());
        m.write_u32(layout + 16, 0x400007).unwrap();
        assert!(field_layout(&m, types).is_none());
        m.write_u32(desc + 20, 1).unwrap();
        assert!(shape(&m, desc, &imports).is_none());
    }
}
