//! Verified Objective-C class ↔ Swift type metadata bridge. Native class
//! metadata is returned unchanged. True foreign Objective-C classes receive
//! a uniqued runtime-private ObjCClassWrapper with the actual UnknownObject
//! value-witness table and exact class identity. No hash-address metadata.
mod dynamic_cast;
use super::{stub_handler, FrameworkState, GuestMemory, StubOutcome, StubRegistry};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use wineglass_runtime::stubs::StubArgs;

const CLASS_WRAPPER: u64 = 0x305;
const FOREIGN_CLASS: u64 = 0x203;
const MAX_WRAPPERS: usize = 1024;
const UNKNOWN_VWT: &str = "_$sBOWV";
const NATIVE_VWT: &str = "_$sBoWV";

#[derive(Clone, Debug, Default)]
pub(super) struct State {
    // Both maps are needed to unique class wrapping and validate metadata
    // unwrapping without accepting arbitrary guest-created wrapper lookalikes.
    by_class: HashMap<u64, u64>,
    by_metadata: HashMap<u64, u64>,
}

// Clang's immutable CF/NSString literal has the actual imported class
// reference as ISA, not an `_OBJC_CLASS_$_...` import. Preserve this genuine
// identity in the wrapper; never treat arbitrary mapped ObjC bytes as a class.
fn is_constant_string_class(a: &StubArgs, ptr: u64) -> bool {
    ptr != 0
        && a.addr_names
            .get(&ptr)
            .is_some_and(|s| s.trim_start_matches('_') == "CFConstantStringClassReference")
}
fn constant_string_class(a: &StubArgs, m: &GuestMemory, object: u64) -> Option<u64> {
    if object % 8 != 0 {
        return None;
    }
    let isa = super::mask48(m.read_u64(object).ok()?);
    if !is_constant_string_class(a, isa) {
        return None;
    }
    super::foundation_data::constant_cfstring(a, m, object)?;
    Some(isa)
}
fn class_import_name<'a>(a: &'a StubArgs<'_>, ptr: u64) -> Option<&'a str> {
    let n = a.addr_names.get(&ptr)?;
    n.strip_prefix("_OBJC_CLASS_$_").filter(|x| !x.is_empty())
}
fn named_import(a: &StubArgs, prefix: &str, name: &str) -> Option<u64> {
    let mut found = a
        .addr_names
        .iter()
        .filter(|(_, n)| n.strip_prefix(prefix) == Some(name))
        .map(|(&p, _)| p);
    let p = found.next()?;
    // Multiple non-identical identities are ambiguous, never pick a hash-map order.
    found.next().is_none().then_some(p)
}
fn real_ref_witness(a: &StubArgs, m: &GuestMemory, vwt: u64, symbol: &str) -> bool {
    // Loader records the remapped table identity as well as the original data
    // stub. The genuine installed table has exact layout/guest code pointers.
    if a.addr_names.get(&vwt).map(String::as_str) != Some(symbol) || !m.is_mapped(vwt, 0x58) {
        return false;
    }
    let Some(copy) = vwt.checked_add(0x100) else {
        return false;
    };
    let Some(destroy) = vwt.checked_add(0x180) else {
        return false;
    };
    m.read_u64(vwt).ok() == Some(copy)
        && m.read_u64(vwt + 8).ok() == Some(destroy)
        && m.read_u64(vwt + 0x10).ok() == Some(copy)
        && m.is_mapped(copy, 4)
        && m.is_mapped(destroy, 4)
        && m.read_u64(vwt + 0x40).ok() == Some(8)
        && m.read_u64(vwt + 0x48).ok() == Some(8)
        && m.read_u32(vwt + 0x50).ok() == Some(0x10007)
        && m.read_u32(vwt + 0x54).ok() == Some(1)
}
fn unknown_witness(a: &StubArgs, m: &GuestMemory) -> Option<u64> {
    let mut tables = a.addr_names.iter().filter_map(|(&p, n)| {
        (n == UNKNOWN_VWT && real_ref_witness(a, m, p, UNKNOWN_VWT)).then_some(p)
    });
    let table = tables.next()?;
    tables.next().is_none().then_some(table)
}
fn swift_marked(m: &GuestMemory, class: u64) -> bool {
    class
        .checked_add(32)
        .and_then(|p| m.read_u64(p).ok())
        .is_some_and(|bits| bits & 3 != 0)
}
fn native_class(a: &StubArgs, m: &GuestMemory, class: u64) -> bool {
    if class == 0 || class % 8 != 0 || !m.is_mapped(class, 80) || !swift_marked(m, class) {
        return false;
    }
    let Some(w) = class.checked_sub(8).and_then(|p| m.read_u64(p).ok()) else {
        return false;
    };
    if !real_ref_witness(a, m, w, UNKNOWN_VWT)
        && !(m.is_native_swift_vwt(w) && real_ref_witness(a, m, w, NATIVE_VWT))
    {
        return false;
    }
    let Some(destroy) = class.checked_sub(16).and_then(|p| m.read_u64(p).ok()) else {
        return false;
    };
    if !m.is_image_executable(destroy) {
        return false;
    }
    let Ok(desc) = m.read_u64(class + 64) else {
        return false;
    };
    if desc == 0
        || !m
            .read_u32(desc)
            .ok()
            .is_some_and(|flags| flags & 0x1f == 0x10)
    {
        return false;
    }
    // Completed class layout only; an incomplete singleton request still needs
    // actual metadata initialization, not an Objective-C wrapper.
    let Ok(size) = m.read_u32(class + 48) else {
        return false;
    };
    let Ok(align) = m.read_bytes(class + 52, 2) else {
        return false;
    };
    let align = u16::from_le_bytes([align[0], align[1]]) as u32;
    // An ObjC-managed Swift subclass of NSObject can have exactly an ISA
    // word, without a Swift heap refcount word. Accept the narrow no-fields
    // shape with its real UnknownObject witness; native ARC still requires
    // a 16-byte header. Observed for UnityFramework.SYBONWPathMonitor.
    let isa_only_objc = size == 8
        && align == 7
        && real_ref_witness(a, m, w, UNKNOWN_VWT)
        && m.read_u32(class + 40)
            .ok()
            .is_some_and(|flags| flags & 2 == 0)
        && m.read_u64(class + 8)
            .ok()
            .and_then(|p| class_import_name(a, p))
            == Some("NSObject")
        && m.read_u32(desc).ok().is_some_and(|flags| flags & 0x80 == 0)
        && m.read_u32(desc + 36).ok() == Some(0);
    if (size < 16 && !isa_only_objc) || !(align + 1).is_power_of_two() || align > 4095 {
        return false;
    }
    let Ok(class_size) = m.read_u32(class + 56) else {
        return false;
    };
    let Ok(point) = m.read_u32(class + 60) else {
        return false;
    };
    if class_size < 80 || point > class_size || point < 16 {
        return false;
    }
    let Ok(isa) = m.read_u64(class) else {
        return false;
    };
    isa != 0
        && (m.is_mapped(isa, 8)
            || a.addr_names
                .get(&isa)
                .is_some_and(|name| name.starts_with("_OBJC_METACLASS_$_")))
}
fn named_class(g: &FrameworkState, a: &StubArgs, m: &GuestMemory, name: &str) -> Option<u64> {
    if let Some(&v) = g.guest_classes.get(name) {
        if g.indexed_class_target(m, v) == Some((v, false)) {
            return Some(v);
        }
    }
    named_import(a, "_OBJC_CLASS_$_", name).or_else(|| g.objc.class_handle(name))
}
fn class_identity(g: &FrameworkState, a: &StubArgs, m: &GuestMemory, value: u64) -> Option<u64> {
    if value == 0 {
        return None;
    }
    if class_import_name(a, value).is_some() || is_constant_string_class(a, value) {
        return Some(value);
    }
    if let Some(name) = g.objc.class_name_for_handle(value) {
        return named_class(g, a, m, name);
    }
    if let Some((ptr, false)) = g.indexed_class_target(m, value) {
        // Do not turn arbitrary tagged/high-bit values into genuine classes.
        if ptr == value && !super::guest_objc_class_name(m, ptr).0.is_empty() {
            return Some(ptr);
        }
    }
    if native_class(a, m, value) {
        return Some(value);
    }
    None
}
fn metadata_for_class(
    g: &mut FrameworkState,
    a: &StubArgs,
    m: &mut GuestMemory,
    value: u64,
) -> Option<u64> {
    let class = class_identity(g, a, m, value)?;
    if native_class(a, m, class) {
        return Some(class);
    }
    if swift_marked(m, class) {
        return None;
    } // genuine Swift object with incomplete/unbound metadata
    if let Some(&meta) = g.swift_objc_metadata.by_class.get(&class) {
        return (class_from_metadata(g, a, m, meta) == Some(class)).then_some(meta);
    }
    if g.swift_objc_metadata.by_class.len() >= MAX_WRAPPERS {
        return None;
    }
    let table = unknown_witness(a, m)?;
    // Type metadata address point: VWT at -8, kind at 0, real class at +8.
    let base = m.allocate_scratch(24)?;
    let meta = base + 8;
    if m.write_u64(base, table).is_err()
        || m.write_u64(meta, CLASS_WRAPPER).is_err()
        || m.write_u64(meta + 8, class).is_err()
    {
        m.release_scratch(base);
        return None;
    }
    g.swift_objc_metadata.by_class.insert(class, meta);
    g.swift_objc_metadata.by_metadata.insert(meta, class);
    Some(meta)
}
/// Return the known class pointer represented by this exact metadata value.
/// Used by scoped native collection bridging to validate real element types.
pub(super) fn class_from_metadata(
    g: &FrameworkState,
    a: &StubArgs,
    m: &GuestMemory,
    meta: u64,
) -> Option<u64> {
    if native_class(a, m, meta) {
        return Some(meta);
    }
    let class = *g.swift_objc_metadata.by_metadata.get(&meta)?;
    if g.swift_objc_metadata.by_class.get(&class) != Some(&meta)
        || m.read_u64(meta).ok()? != CLASS_WRAPPER
        || m.read_u64(meta.checked_add(8)?).ok()? != class
        || !real_ref_witness(a, m, m.read_u64(meta.checked_sub(8)?).ok()?, UNKNOWN_VWT)
        || class_identity(g, a, m, class) != Some(class)
    {
        return None;
    }
    Some(class)
}
fn metaclass(g: &FrameworkState, a: &StubArgs, m: &GuestMemory, class: u64) -> Option<u64> {
    let name = class_import_name(a, class).or_else(|| g.objc.class_name_for_handle(class));
    if let Some(name) = name {
        if let Some(meta) = named_import(a, "_OBJC_METACLASS_$_", name) {
            return Some(meta);
        }
    }
    let isa = m.read_u64(class).ok()?;
    if isa == 0 {
        return None;
    }
    if g.indexed_class_target(m, isa)
        .is_some_and(|(_, is_meta)| is_meta)
        || a.addr_names
            .get(&isa)
            .is_some_and(|n| n.starts_with("_OBJC_METACLASS_$_"))
    {
        return Some(isa);
    }
    None
}
fn class_of_object(g: &FrameworkState, a: &StubArgs, m: &GuestMemory, obj: u64) -> Option<u64> {
    if obj == 0 {
        return None;
    }
    // Class instances representing classes return their actual metaclass.
    if let Some(class) = class_identity(g, a, m, obj) {
        return metaclass(g, a, m, class);
    }
    // The emulated ObjC runtime records the known class of each real object.
    // These are registered classes, not fabricated metadata or arbitrary ptrs.
    if let Some(name) = g.objc.object_class(obj) {
        return named_class(g, a, m, name);
    }
    if let Some(class) = constant_string_class(a, m, obj) {
        return Some(class);
    }
    // Pure guest-native object: only accept a verified actual isa class.
    let isa = m.read_u64(obj).ok()?;
    let class = class_identity(g, a, m, isa)?;
    if native_class(a, m, class) {
        let size = m.read_u32(class + 48).ok()? as u64;
        if !m.is_mapped(obj, size) {
            return None;
        }
    } else {
        return None; // cannot infer arbitrary ObjC -class override from raw memory
    }
    Some(class)
}
/// Dynamic type of an actual modeled Foundation object, for inline Any
/// existential construction. Requires the same registered class identity and
/// real UnknownObject value witnesses as the public ObjC metadata bridge.
pub(super) fn metadata_for_foundation_object(
    g: &mut FrameworkState,
    a: &StubArgs,
    m: &mut GuestMemory,
    obj: u64,
) -> Option<u64> {
    let class = class_of_object(g, a, m, obj)?;
    metadata_for_class(g, a, m, class)
}
fn known_object(g: &FrameworkState, a: &StubArgs, m: &GuestMemory, obj: u64) -> bool {
    obj == 0
        || g.objc.object_class(obj).is_some()
        || class_identity(g, a, m, obj).is_some()
        || class_of_object(g, a, m, obj).is_some()
}
fn class_type(g: &FrameworkState, a: &StubArgs, m: &GuestMemory, meta: u64) -> bool {
    if class_from_metadata(g, a, m, meta).is_some() {
        return true;
    }
    // Foreign class metadata is a distinct valid Swift metadata kind; require
    // a mapped reference witness header before accepting that representation.
    m.read_u64(meta).ok() == Some(FOREIGN_CLASS)
        && meta
            .checked_sub(8)
            .and_then(|p| m.read_u64(p).ok())
            .is_some_and(|table| {
                real_ref_witness(a, m, table, UNKNOWN_VWT)
                    || real_ref_witness(a, m, table, NATIVE_VWT)
            })
}
// Swift's generic verbatim object bridge borrows a concrete class value and
// returns an owned AnyObject identity. Invoke the actual reference-copy witness
// to establish ownership before the caller destroys its temporary value.
// Value types/boxing and existential projection are intentionally not modeled.
fn bridge_reference(g: &FrameworkState, a: &StubArgs, m: &mut GuestMemory) -> Option<StubOutcome> {
    use wineglass_runtime::stubs::{GuestCallback, GuestCallbackResult};
    let [src, meta, ..] = a.args;
    if src % 8 != 0 {
        return None;
    }
    let class = class_from_metadata(g, a, m, meta)?;
    let object = m.read_u64(src).ok()?;
    if object == 0 || class_of_object(g, a, m, object) != Some(class) {
        return None;
    }
    let w = m.read_u64(meta.checked_sub(8)?).ok()?;
    if !real_ref_witness(a, m, w, UNKNOWN_VWT) && !real_ref_witness(a, m, w, NATIVE_VWT) {
        return None;
    }
    let copy = m.read_u64(w + 16).ok()?;
    let dst = m.allocate_scratch(8)?;
    Some(StubOutcome::GuestCallback(
        GuestCallback::new(copy, [dst, src, meta, 0, 0, 0, 0, 0], move |r, m| {
            if r.x[0] != dst || m.read_u64(dst).ok() != Some(object) {
                return GuestCallbackResult::Fail("invalid Swift reference bridge copy");
            }
            // Scratch holds a single retained reference; transfer ownership to
            // the returned value instead of destroying the transferred copy.
            eprintln!(
                "[wineglass:swift] reference bridge preserved object 0x{:x}",
                object
            );
            GuestCallbackResult::Return(object)
        })
        .with_scratch(dst),
    ))
}

// Swift's `_bridgeAnyObjectToAny` on its nonnull branch opens the class
// reference into an owned `Any`. The compiler supplies the address of the
// 32-byte opaque existential in x8. Preserve the actual dynamic class and
// invoke its verified reference-copy witness before publishing metadata.
// A null input is a distinct Any containing Optional<AnyObject>.none in the
// stdlib, not an empty Optional<Any>. The supported caller tests nonnull
// before invoking this bridge and handles nil itself; reject other nil calls
// until nested Optional<AnyObject> metadata is supported.
fn bridge_object_to_any(
    g: &mut FrameworkState,
    a: &StubArgs,
    m: &mut GuestMemory,
) -> Option<StubOutcome> {
    use wineglass_runtime::stubs::{GuestCallback, GuestCallbackResult};
    let object = a.args[0];
    let dst = a.all_regs[8];
    if object == 0 || dst == 0 || dst % 8 != 0 || !m.is_mapped(dst, 32) {
        return None;
    }
    let meta = metadata_for_foundation_object(g, a, m, object)?;
    let w = m.read_u64(meta.checked_sub(8)?).ok()?;
    if !real_ref_witness(a, m, w, UNKNOWN_VWT) && !real_ref_witness(a, m, w, NATIVE_VWT) {
        return None;
    }
    let copy = m.read_u64(w + 16).ok()?;
    // The source is borrowed from the argument. Its scratch slot does not
    // acquire ownership; initializeWithCopy takes care of the returned Any's
    // independent +1 reference according to the actual value witnesses.
    let src = m.allocate_scratch(8)?;
    if m.write_u64(src, object).is_err() {
        m.release_scratch(src);
        return None;
    }
    Some(StubOutcome::GuestCallback(
        GuestCallback::new(copy, [dst, src, meta, 0, 0, 0, 0, 0], move |r, m| {
            if r.x[0] != dst || m.read_u64(dst).ok() != Some(object) {
                return GuestCallbackResult::Fail("invalid object-to-Any reference copy");
            }
            // Three inline words plus dynamic type metadata. The other two
            // inline words are unused for this verified reference type.
            let mut value = [0u8; 32];
            value[..8].copy_from_slice(&object.to_le_bytes());
            value[24..].copy_from_slice(&meta.to_le_bytes());
            if m.write_bytes(dst, &value).is_err() {
                return GuestCallbackResult::Fail("object-to-Any destination unmapped");
            }
            GuestCallbackResult::Return(0)
        })
        .with_scratch(src),
    ))
}

fn enabled() -> bool {
    [
        "WINEGLASS_SWIFT_OBJC_METADATA",
        "WINEGLASS_NATIVE_SWIFT_ARC",
    ]
    .iter()
    .any(|name| std::env::var(name).ok().as_deref() == Some("1"))
}

pub(super) fn install(reg: &mut StubRegistry, state: Arc<Mutex<FrameworkState>>) {
    if !enabled() {
        return;
    }
    install_enabled(reg, state);
}
fn install_enabled(reg: &mut StubRegistry, state: Arc<Mutex<FrameworkState>>) {
    dynamic_cast::install(reg, state.clone());
    {
        let st = state.clone();
        reg.register("$ss018_bridgeAnyObjectToB0yypyXlSgF", stub_handler(move |a, m, _| {
            bridge_object_to_any(&mut st.lock().unwrap(), a, m).unwrap_or_else(|| {
                eprintln!("[wineglass:swift] unsupported object-to-Any bridge object={:#x} dest={:#x} site={:#x}", a.args[0], a.all_regs[8], a.call_site);
                StubOutcome::Exit(134)
            })
        }));
    }
    {
        let st = state.clone();
        reg.register(
            "$ss27_bridgeAnythingToObjectiveCyyXlxlF",
            stub_handler(move |a, m, _| {
                bridge_reference(&st.lock().unwrap(), a, m).unwrap_or_else(|| {
                    eprintln!(
                        "[wineglass:swift] unsupported bridgeAnythingToObjectiveC metadata=0x{:x}",
                        a.args[1]
                    );
                    StubOutcome::Exit(134)
                })
            }),
        );
    }
    {
        let st = state.clone();
        reg.register(
            "swift_getObjCClassMetadata",
            stub_handler(move |a, m, _| {
                if a.args[0] == 0 {
                    return StubOutcome::Return(0);
                }
                let mut g = st.lock().unwrap();
                let result = metadata_for_class(&mut g, a, m, a.args[0]);
                eprintln!(
                    "[wineglass:swift] verified ObjC class metadata 0x{:x} -> 0x{:x}",
                    a.args[0],
                    result.unwrap_or(0)
                );
                StubOutcome::Return(result.unwrap_or(0))
            }),
        );
    }
    for name in [
        "swift_getObjCClassFromMetadata",
        "swift_getObjCClassFromMetadataConditional",
    ] {
        let st = state.clone();
        let prev = reg.registered_handler(name);
        reg.register(
            name,
            stub_handler(move |a, m, out| {
                let native = native_class(a, m, a.args[0]);
                let found = class_from_metadata(&st.lock().unwrap(), a, m, a.args[0]);
                // Retain the old guest class/IMP registration side effects for a
                // real native class, while returning the correct actual class ptr.
                if native {
                    if let Some(prev) = &prev {
                        if !matches!((prev.lock().unwrap())(a, m, out), StubOutcome::Return(_)) {
                            eprintln!(
                                "[wineglass:swift] unexpected legacy metadata registration outcome"
                            );
                            return StubOutcome::Exit(134);
                        }
                    }
                }
                StubOutcome::Return(found.unwrap_or(0))
            }),
        );
    }
    {
        let st = state.clone();
        reg.register(
            "swift_getObjCClassFromObject",
            stub_handler(move |a, m, _| {
                let result = class_of_object(&st.lock().unwrap(), a, m, a.args[0]);
                StubOutcome::Return(result.unwrap_or(0))
            }),
        );
    }
    {
        let st = state.clone();
        reg.register(
            "swift_isClassType",
            stub_handler(move |a, m, _| {
                StubOutcome::Return(u64::from(class_type(&st.lock().unwrap(), a, m, a.args[0])))
            }),
        );
    }
    // Known ObjC objects use the emulator's existing pinned lifetime policy.
    // Install the real ABI entry points before optional certified ARC wraps
    // them, so the unknown-object VWT never maps a successful retain to null.
    for (name, retain) in [
        ("swift_unknownObjectRetain", true),
        ("swift_unknownObjectRelease", false),
    ] {
        if reg.has_handler(name) {
            continue;
        }
        let st = state.clone();
        reg.register(
            name,
            stub_handler(move |a, m, _| {
                if !known_object(&st.lock().unwrap(), a, m, a.args[0]) {
                    let p=a.args[0];
                    let isa=m.read_u64(p).ok().map(super::mask48);
                    let caller_lr=a.all_regs[29].checked_add(8).and_then(|fp|m.read_u64(fp).ok()).map(super::mask48).filter(|&pc|m.is_image_executable(pc));
                    eprintln!("[wineglass:swift] rejected unknown object ARC receiver={p:#x} mapped={} isa={isa:#x?} constant_class={} site={:#x} caller_lr={caller_lr:#x?}",m.is_mapped(p,8),isa.is_some_and(|v|is_constant_string_class(a,v)),a.call_site);
                    return StubOutcome::Exit(134);
                }
                StubOutcome::Return(if retain { a.args[0] } else { 0 })
            }),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    pub(super) fn args(x: u64) -> StubArgs<'static> {
        StubArgs {
            name: "swift_getObjCClassMetadata",
            args: [x, 0, 0, 0, 0, 0, 0, 0],
            fp: [0; 8],
            call_site: 0,
            guest_pc: 0,
            on_main_thread: true,
            sp: 0,
            all_regs: [0; 31],
            addr_names: Arc::new(HashMap::from([
                (0x30000, UNKNOWN_VWT.into()),
                (0x50000, "_OBJC_CLASS_$_NSObject".into()),
            ])),
        }
    }
    pub(super) fn table(m: &mut GuestMemory) {
        m.map_region(0x30000, 0x1000);
        m.write_u64(0x30000, 0x30100).unwrap();
        m.write_u64(0x30008, 0x30180).unwrap();
        m.write_u64(0x30010, 0x30100).unwrap();
        m.write_u64(0x30040, 8).unwrap();
        m.write_u64(0x30048, 8).unwrap();
        m.write_u32(0x30050, 0x10007).unwrap();
        m.write_u32(0x30054, 1).unwrap();
    }
    #[test]
    fn genuine_objc_import_is_uniqued_not_hashed_and_has_real_witness() {
        let mut m = GuestMemory::new();
        table(&mut m);
        let mut g = FrameworkState::new();
        let a = args(0x50000);
        let meta = metadata_for_class(&mut g, &a, &mut m, 0x50000).unwrap();
        assert_eq!(m.read_u64(meta - 8).unwrap(), 0x30000);
        assert_eq!(m.read_u64(meta).unwrap(), CLASS_WRAPPER);
        assert_eq!(m.read_u64(meta + 8).unwrap(), 0x50000);
        assert_eq!(metadata_for_class(&mut g, &a, &mut m, 0x50000), Some(meta));
        assert_eq!(class_from_metadata(&g, &a, &m, meta), Some(0x50000));
        assert!(class_type(&g, &a, &m, meta));
        assert!(metadata_for_class(&mut g, &a, &mut m, 0xdead).is_none());
        assert!(metadata_for_class(&mut g, &a, &mut m, 0).is_none());
        m.write_u64(meta + 8, 0xdead).unwrap();
        assert!(class_from_metadata(&g, &a, &m, meta).is_none());
    }
    #[test]
    fn swift_native_class_returns_original_metadata_if_complete() {
        let mut m = GuestMemory::new();
        table(&mut m);
        let mut g = FrameworkState::new();
        m.map_region(0x10000, 0x1000);
        m.map_region(0x20000, 0x1000);
        m.map_region(0x40000, 0x1000);
        let meta = 0x10100;
        m.write_u64(meta, 0x10200).unwrap();
        m.write_u64(meta - 8, 0x30000).unwrap();
        m.write_u64(meta - 16, 0x20000).unwrap();
        m.mark_image_executable(0x20000, 0x1000);
        m.write_u64(meta + 32, 0x10302).unwrap();
        m.write_u32(meta + 48, 24).unwrap();
        m.write_bytes(meta + 52, &[7, 0]).unwrap();
        m.write_u32(meta + 56, 128).unwrap();
        m.write_u32(meta + 60, 24).unwrap();
        m.write_u64(meta + 64, 0x40000).unwrap();
        m.write_u32(0x40000, 0x10).unwrap();
        let a = args(meta);
        assert_eq!(metadata_for_class(&mut g, &a, &mut m, meta), Some(meta));
        assert_eq!(class_from_metadata(&g, &a, &m, meta), Some(meta));
        assert!(class_type(&g, &a, &m, meta));
        // A no-field NSObject subclass is ISA-only with Objective-C ARC.
        m.write_u32(meta + 48, 8).unwrap();
        assert!(metadata_for_class(&mut g, &a, &mut m, meta).is_none());
        m.write_u64(meta + 8, 0x50000).unwrap();
        assert_eq!(metadata_for_class(&mut g, &a, &mut m, meta), Some(meta));
        m.write_u32(0x40000 + 36, 1).unwrap();
        assert!(metadata_for_class(&mut g, &a, &mut m, meta).is_none());
        m.write_u32(0x40000 + 36, 0).unwrap();
        m.write_u32(meta + 40, 2).unwrap();
        assert!(metadata_for_class(&mut g, &a, &mut m, meta).is_none());
        m.write_u32(meta + 40, 0).unwrap();
        m.write_u32(meta + 48, 0).unwrap();
        assert!(metadata_for_class(&mut g, &a, &mut m, meta).is_none());
    }
    #[test]
    fn reference_bridge_uses_witness_and_rejects_mismatched_metadata() {
        let mut g = FrameworkState::new();
        let mut m = GuestMemory::new();
        table(&mut m);
        m.map_region(0x10000, 0x1000);
        let mut a = args(0);
        let object = g.ns_string("actual object".into());
        let other = g.objc.alloc_object("NSNumber");
        let meta = metadata_for_foundation_object(&mut g, &a, &mut m, object).unwrap();
        let wrong = metadata_for_foundation_object(&mut g, &a, &mut m, other).unwrap();
        m.write_u64(0x10000, object).unwrap();
        a.args = [0x10000, meta, 0, 0, 0, 0, 0, 0];
        assert!(matches!(
            bridge_reference(&g, &a, &mut m),
            Some(StubOutcome::GuestCallback(_))
        ));
        assert_eq!(m.read_u64(0x10000).unwrap(), object);
        a.args[1] = wrong;
        assert!(bridge_reference(&g, &a, &mut m).is_none());
        a.args[1] = meta;
        m.write_u64(0x10000, 0).unwrap();
        assert!(bridge_reference(&g, &a, &mut m).is_none());
    }
    #[test]
    fn object_to_any_uses_indirect_result_and_reference_copy_witness() {
        use wineglass_runtime::{CpuState, Machine, ResolvedImport};
        let state = Arc::new(Mutex::new(FrameworkState::new()));
        let first = state.lock().unwrap().objc.alloc_object("NSObject");
        let other = state.lock().unwrap().ns_string("test object".into());
        let mut m = GuestMemory::new();
        table(&mut m);
        for p in [0x10000, 0x20000, 0x40000] {
            m.map_region(p, 0x1000);
        }
        // Synthetic reference-copy witness writes the borrowed identity to its
        // destination and increments a guest counter to prove it executed.
        for (i, code) in [
            0xf9400028, 0xf9000008, 0xd2a00069, 0x910c0129, 0xf940012a, 0x9100054a, 0xf900012a,
            0xd65f03c0,
        ]
        .into_iter()
        .enumerate()
        {
            m.write_u32(0x30100 + i as u64 * 4, code).unwrap();
        }
        // Guest caller lowering (x8 is indirect result, x0 is ObjC reference).
        m.write_u32(0x40000, 0xaa0103e8).unwrap(); // mov x8, x1
        m.write_u32(0x40004, 0x140003ff).unwrap(); // b 0x41000
                                                   // Exact Clang CFConstantString ABI record: imported class reference,
                                                   // immutable ASCII/UTF8 flags, valid text pointer and byte length.
        let literal = 0x10100;
        m.write_u64(literal, 0x50010).unwrap();
        m.write_u64(literal + 8, 0x7c8).unwrap();
        m.write_u64(literal + 16, 0x10200).unwrap();
        m.write_u64(literal + 24, 7).unwrap();
        m.write_bytes(0x10200, b"literal").unwrap();
        let symbol = "_$ss018_bridgeAnyObjectToB0yypyXlSgF";
        let imports = [
            (symbol, 0x41000),
            (UNKNOWN_VWT, 0x30000),
            ("_OBJC_CLASS_$_NSObject", 0x50000),
            ("_OBJC_CLASS_$_NSString", 0x50008),
            ("___CFConstantStringClassReference", 0x50010),
        ]
        .into_iter()
        .map(|(name, stub_addr)| ResolvedImport {
            name: name.into(),
            library: None,
            stub_addr,
            known: true,
        })
        .collect::<Vec<_>>();
        let mut reg = StubRegistry::new();
        install_enabled(&mut reg, state.clone());
        reg.set_resolved_imports(&imports);
        let mut vm = Machine::new(CpuState::new(0, 0x20ff0), m, reg, vec![imports[0].clone()]);
        for (object, dst, class) in [
            (first, 0x10000, 0x50000),
            (other, 0x10020, 0x50008),
            (literal, 0x10060, 0x50010),
        ] {
            vm.call_guest(0x40000, &[object, dst], &[], 256).unwrap();
            let meta = vm.memory.read_u64(dst + 24).unwrap();
            assert_eq!(vm.memory.read_u64(dst).unwrap(), object);
            assert_eq!(vm.memory.read_u64(dst + 8).unwrap(), 0);
            assert_eq!(vm.memory.read_u64(dst + 16).unwrap(), 0);
            assert_eq!(vm.memory.read_u64(meta).unwrap(), CLASS_WRAPPER);
            assert_eq!(vm.memory.read_u64(meta + 8).unwrap(), class);
        }
        assert_eq!(vm.memory.read_u64(0x30300).unwrap(), 3);
        // Constant is genuinely immortal; retain/release are the exact
        // reference identity/no-op lifecycle, not synthetic object allocation.
        for (name, result) in [
            ("swift_unknownObjectRetain", literal),
            ("swift_unknownObjectRelease", 0),
        ] {
            assert_eq!(
                vm.stubs.dispatch(
                    name,
                    [literal, 0, 0, 0, 0, 0, 0, 0],
                    0,
                    0,
                    0,
                    &mut vm.memory
                ),
                Some(StubOutcome::Return(result))
            );
        }
        // Matching ISA alone is insufficient: malformed flags or pointer fail.
        vm.memory.write_u64(literal + 8, 0).unwrap();
        assert_eq!(
            vm.stubs.dispatch(
                "swift_unknownObjectRetain",
                [literal, 0, 0, 0, 0, 0, 0, 0],
                0,
                0,
                0,
                &mut vm.memory
            ),
            Some(StubOutcome::Exit(134))
        );
        vm.memory.write_u64(literal + 8, 0x7c8).unwrap();
        let mut a = args(0);
        a.all_regs[8] = 0x10040;
        vm.memory.write_u64(0x10040, 0x1234).unwrap();
        // A nil call is not a request for empty Optional<Any>; the observed
        // caller zeroes its own optional without calling the bridge. Invalid
        // objects and destinations must never publish an invented existential.
        for object in [0, 0xdead] {
            a.args[0] = object;
            assert!(bridge_object_to_any(&mut state.lock().unwrap(), &a, &mut vm.memory).is_none());
        }
        a.args[0] = first;
        a.all_regs[8] = 0x100ff;
        assert!(bridge_object_to_any(&mut state.lock().unwrap(), &a, &mut vm.memory).is_none());
        assert_eq!(vm.memory.read_u64(0x10040).unwrap(), 0x1234);
        assert_eq!(vm.memory.read_u64(0x30300).unwrap(), 3);
    }
    #[test]
    fn pinned_known_objc_refs_retain_identity_and_dynamic_class() {
        let state = Arc::new(Mutex::new(FrameworkState::new()));
        let obj = state.lock().unwrap().objc.alloc_object("NSObject");
        let mut m = GuestMemory::new();
        let mut reg = StubRegistry::new();
        install_enabled(&mut reg, state.clone());
        assert_eq!(
            reg.dispatch(
                "swift_unknownObjectRetain",
                [obj, 0, 0, 0, 0, 0, 0, 0],
                0,
                0,
                0,
                &mut m
            ),
            Some(StubOutcome::Return(obj))
        );
        assert_eq!(
            reg.dispatch(
                "swift_unknownObjectRelease",
                [obj, 0, 0, 0, 0, 0, 0, 0],
                0,
                0,
                0,
                &mut m
            ),
            Some(StubOutcome::Return(0))
        );
        assert_eq!(
            reg.dispatch(
                "swift_unknownObjectRetain",
                [0xdead, 0, 0, 0, 0, 0, 0, 0],
                0,
                0,
                0,
                &mut m
            ),
            Some(StubOutcome::Exit(134))
        );
        let class = state.lock().unwrap().objc.class_handle("NSObject").unwrap();
        assert_eq!(
            reg.dispatch(
                "swift_getObjCClassFromObject",
                [obj, 0, 0, 0, 0, 0, 0, 0],
                0,
                0,
                0,
                &mut m
            ),
            Some(StubOutcome::Return(class))
        );
    }
}
