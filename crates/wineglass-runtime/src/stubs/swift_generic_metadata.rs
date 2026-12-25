//! Compiler-pattern Swift generic metadata for two verified Darwin ARM64 ABI
//! shapes: one weak reference struct and one two-field native root class.
//! No fabricated generic arguments, protocol witnesses or reflection records.
//! Uses actual guest instantiator/completer and their original mapped patterns.
use super::{
    stub_handler, GuestCallback, GuestCallbackResult, StubArgs, StubOutcome, StubRegistry,
};
use crate::memory::GuestMemory;
use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
};

const COMPLETE: u64 = 0;
const LAYOUT: u64 = 0x3f;
const ROOT: &str = "_OBJC_CLASS_$__TtCs12_SwiftObject";
const META_ROOT: &str = "_OBJC_METACLASS_$__TtCs12_SwiftObject";
const MAX_LAYOUT: u64 = 1024 * 1024;
#[derive(Clone, Copy, Debug)]
struct Layout {
    size: u64,
    stride: u64,
    flags: u32,
}
impl Layout {
    fn align(self) -> u64 {
        (self.flags & 0xff) as u64
    }
}
fn layout(mem: &GuestMemory, p: u64) -> Option<Layout> {
    if !mem.is_mapped(p, 24) {
        return None;
    }
    let l = Layout {
        size: mem.read_u64(p).ok()?,
        stride: mem.read_u64(p + 8).ok()?,
        flags: mem.read_u32(p + 16).ok()?,
    };
    let a = l.align();
    if l.size > MAX_LAYOUT
        || l.stride < l.size
        || l.stride > MAX_LAYOUT + 16
        || a > 15
        || !(a + 1).is_power_of_two()
        || l.stride & a != 0
        || l.flags & 0x400000 != 0
    {
        return None;
    }
    Some(l)
}
fn type_layout(mem: &GuestMemory, meta: u64) -> Option<(u64, Layout)> {
    if meta % 8 != 0 || !mem.is_mapped(meta.checked_sub(16)?, 32) {
        return None;
    }
    let kind = mem.read_u64(meta).ok()?;
    if kind == 0x303 {
        if !crate::swift_existential::is_certified_inline_opaque(mem, meta) {
            return None;
        }
    } else if kind == 0x301 {
        if !mem.is_empty_tuple_metadata(meta) {
            return None;
        }
    } else if kind < 0x800 && !matches!(kind, 0x200 | 0x201 | 0x202) {
        return None;
    }
    let vwt = mem.read_u64(meta - 8).ok()?;
    if !mem.is_mapped(vwt, 88) || mem.read_u64(vwt).ok()? == 0 {
        return None;
    }
    Some((vwt, layout(mem, vwt + 64)?))
}
fn empty_tuple_layout(mem: &GuestMemory, meta: u64) -> bool {
    mem.read_u64(meta).ok() == Some(0x301)
        && mem.read_u64(meta + 8).ok() == Some(0)
        && mem.read_u64(meta + 16).ok() == Some(0)
        && meta
            .checked_sub(8)
            .and_then(|v| mem.read_u64(v).ok())
            .is_some_and(|w| {
                mem.is_mapped(w, 88)
                    && mem.read_u64(w + 64).ok() == Some(0)
                    && mem.read_u64(w + 72).ok() == Some(1)
                    && mem.read_u32(w + 80).ok() == Some(0)
            })
}
fn named_empty_tuple(mem: &GuestMemory, a: &StubArgs, meta: u64) -> bool {
    mem.is_empty_tuple_metadata(meta)
        && a.addr_names.iter().any(|(&ptr, n)| {
            n.as_str() == "_$sytN" && (ptr == meta || ptr.checked_add(8) == Some(meta))
        })
        && meta
            .checked_sub(8)
            .and_then(|p| mem.read_u64(p).ok())
            .is_some_and(|w| a.addr_names.get(&w).is_some_and(|n| n == "_$sytWV"))
}
fn rel(mem: &GuestMemory, field: u64) -> Option<u64> {
    let d = mem.read_u32(field).ok()? as i32 as i64;
    if d == 0 {
        return None;
    }
    field.checked_add_signed(d)
}
fn pointer_named(a: &StubArgs, name: &str) -> Option<u64> {
    a.addr_names
        .iter()
        .find(|(_, s)| s.as_str() == name)
        .map(|(&p, _)| p)
}
fn static_native_class_complete(mem: &GuestMemory, meta: u64) -> bool {
    let Some((vwt, _)) = type_layout(mem, meta) else {
        return false;
    };
    if !mem.is_native_swift_vwt(vwt)
        || !mem.is_mapped(meta, 80)
        || mem.read_u32(meta + 40).ok() != Some(2)
        || mem.read_u32(meta + 48).ok().is_none_or(|s| s < 16)
    {
        return false;
    }
    let Some(d) = mem.read_u64(meta + 64).ok() else {
        return false;
    };
    if !mem.is_mapped(d, 44)
        || mem.read_u32(d).ok().is_none_or(|f| f & 0x9f != 0x10)
        || mem.read_u32(d + 20).ok() != Some(0)
    {
        return false;
    }
    mem.read_u64(meta - 16)
        .ok()
        .is_some_and(|p| mem.is_image_executable(p))
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    Value {
        vwt: u64,
        extra: u64,
    },
    Class {
        destroy: u64,
        extra: u64,
        method: u64,
        native_vwt: u64,
        root: u64,
        meta_root: u64,
    },
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Plan {
    desc: u64,
    pattern: u64,
    inst: u64,
    complete: u64,
    arg: u64,
    state: u64,
    kind: Kind,
}
// The SDK's private AtomicBox is an anonymous-context root class, with
// a verified null method slot and generic value followed by an ObjC lock.
fn atomic_box_descriptor(mem: &GuestMemory, d: u64) -> bool {
    let name = |p: u64| rel(mem, p.checked_add(8)?).and_then(|v| mem.read_cstring(v, 128).ok());
    if name(d).as_deref() != Some("AtomicBox") {
        return false;
    }
    let Some(parent) = rel(mem, d + 4) else {
        return false;
    };
    if mem.read_u32(parent).ok() != Some(0xc2) {
        return false;
    }
    let Some(module) = rel(mem, parent + 4) else {
        return false;
    };
    mem.read_u32(module).ok().is_some_and(|f| f & 0x1f == 0)
        && name(module).as_deref() == Some("FirebaseSessions")
}
// Promises.Promise<T> is a verified one-ObjC-reference native Swift root class.
fn promise_descriptor(mem: &GuestMemory, d: u64) -> bool {
    let name = |p: u64| rel(mem, p.checked_add(8)?).and_then(|v| mem.read_cstring(v, 128).ok());
    name(d).as_deref() == Some("Promise")
        && rel(mem, d + 4).is_some_and(|module| {
            mem.read_u32(module).ok().is_some_and(|f| f & 0x1f == 0)
                && name(module).as_deref() == Some("Promises")
        })
        && mem.read_u32(d + 28).ok() == Some(13)
        && mem.read_u32(d + 32).ok() == Some(3)
        && mem.read_u32(d + 36).ok() == Some(1)
}
fn code(mem: &GuestMemory, p: u64) -> Option<u64> {
    let x = rel(mem, p)?;
    mem.is_image_executable(x).then_some(x)
}
fn plan(mem: &GuestMemory, a: &StubArgs, desc: u64, arg: u64, state: u64) -> Option<Plan> {
    if desc % 4 != 0 || !mem.is_mapped(desc, 76) || type_layout(mem, arg).is_none() {
        return None;
    }
    let f = mem.read_u32(desc).ok()?;
    let w = |off| mem.read_u32(desc + off).ok();
    let (pattern, kind) = match f {
        // StructDescriptor + generic header, one class-constrained key arg.
        0xd1 => {
            if !static_native_class_complete(mem, arg)
                || w(20)? != 1
                || w(24)? != 3
                || w(36)? != 0x10001
                || w(40)? != 1
                || w(44)? != 0x80
                || w(48)? != 0x1f
                || w(56)? != 0
            {
                return None;
            }
            let p = rel(mem, desc + 32)?;
            if !mem.is_mapped(p, 24)
                || mem.read_u32(p + 4).ok()? != 0
                || mem.read_u32(p + 8).ok()? != 0x40000001
                || mem.read_u32(p + 20).ok()? != 0x10001
            {
                return None;
            }
            // Direct relative pointer to compiler-provided weak-reference VWT.
            let vwt = rel(mem, p + 12)?;
            if vwt % 8 != 0 || !mem.is_mapped(vwt, 88) {
                return None;
            }
            let l = layout(mem, vwt + 64)?;
            if (l.size, l.stride, l.flags) != (8, 8, 0x130007) || mem.read_u32(vwt + 84).ok()? != 0
            {
                return None;
            }
            for i in 0..8 {
                if !mem.is_image_executable(mem.read_u64(vwt + i * 8).ok()?) {
                    return None;
                }
            }
            let extra = rel(mem, p + 16)?;
            if mem.read_u64(extra).ok()? != 0 {
                return None;
            }
            (p, Kind::Value { vwt, extra })
        }
        // Native root generic class, no generic requirements, two fields;
        // fixed metadata bounds and one immediate method in descriptor.
        0x800000d0 => {
            let promise = promise_descriptor(mem, desc);
            if promise && !named_empty_tuple(mem, a, arg) {
                return None;
            }
            if w(20)? != 0
                || w(24)? != 3
                || w(28)? != if promise { 13 } else { 14 }
                || w(32)? != if promise { 3 } else { 4 }
                || w(36)? != if promise { 1 } else { 2 }
                || w(40)? != 11
                || w(52)? != 1
                || w(56)? != 1
                || w(60)? != 0x80
                || w(64)? != if promise { 12 } else { 13 }
                || w(68)? != 1
                || w(72)? != 1
            {
                return None;
            }
            if !mem.is_mapped(desc, 80) {
                return None;
            }
            let p = rel(mem, desc + 48)?;
            if !mem.is_mapped(p, 40)
                || mem.read_u32(p + 8).ok()? != 1
                || mem.read_u32(p + 16).ok()? != 0
                || mem.read_u32(p + 20).ok()? != 2
                || mem.read_u32(p + 24).ok()? != 5
                || mem.read_u32(p + 28).ok()? != 14
                || mem.read_u32(p + 36).ok()? != 0x170000
            {
                return None;
            }
            let destroy = code(mem, p + 12)?;
            let method = if w(76)? == 0 && atomic_box_descriptor(mem, desc) {
                // Real compiler emits a null method slot here; do not make
                // up an implementation or allow a null slot for other classes.
                0
            } else {
                code(mem, desc + 76)?
            };
            let extra = rel(mem, p + 32)?;
            if !mem.is_mapped(extra, 184)
                || mem.read_u32(extra + 40 + 4).ok()? != 16
                || mem.read_u32(extra + 40 + 8).ok()? != 24
            {
                return None;
            }
            let native_vwt = a
                .addr_names
                .iter()
                .find(|(&ptr, n)| n.as_str() == "_$sBoWV" && mem.is_native_swift_vwt(ptr))
                .map(|(&ptr, _)| ptr)?;
            let root = pointer_named(a, ROOT)?;
            let meta_root = pointer_named(a, META_ROOT)?;
            if mem.read_u64(extra).ok()? != meta_root {
                return None;
            }
            (
                p,
                Kind::Class {
                    destroy,
                    extra,
                    method,
                    native_vwt,
                    root,
                    meta_root,
                },
            )
        }
        _ => return None,
    };
    let inst = code(mem, pattern)?;
    let complete = if matches!(kind, Kind::Class { .. }) {
        code(mem, pattern + 4)?
    } else {
        0
    };
    Some(Plan {
        desc,
        pattern,
        inst,
        complete,
        arg,
        state,
        kind,
    })
}
fn allocate(mem: &mut GuestMemory, p: Plan, extra_size: u64) -> Option<u64> {
    match p.kind {
        Kind::Value { vwt, extra } => {
            if extra_size != 16 {
                return None;
            }
            let base = mem.allocate_scratch(48)?;
            let meta = base + 16;
            mem.write_u64(meta - 16, 0).ok()?;
            mem.write_u64(meta - 8, vwt).ok()?;
            mem.write_u64(meta, 0x200).ok()?;
            mem.write_u64(meta + 8, p.desc).ok()?;
            mem.write_u64(meta + 16, p.arg).ok()?;
            mem.write_u64(meta + 24, mem.read_u64(extra).ok()?).ok()?;
            Some(meta)
        }
        Kind::Class {
            destroy,
            extra,
            native_vwt,
            ..
        } => {
            if extra_size != 0 {
                return None;
            }
            // Formal 17 words + 23 copied extra words. Modern class header:
            // layout string -24, heap destructor -16, witness table -8.
            let base = mem.allocate_scratch(320)?;
            let meta = base + 24;
            let promise = promise_descriptor(mem, p.desc);
            let extra_data = meta + if promise { 104 } else { 112 };
            mem.write_bytes(extra_data, &mem.read_bytes(extra, 184).ok()?)
                .ok()?;
            mem.write_u64(meta - 24, 0).ok()?;
            mem.write_u64(meta - 16, destroy).ok()?;
            mem.write_u64(meta - 8, native_vwt).ok()?;
            // Compiler extra-data template has real metaclass, cache and RO
            // pointers, except the fields that the ABI explicitly patches.
            mem.write_u64(extra_data + 32, extra_data + 14 * 8).ok()?;
            mem.write_u64(meta, extra_data).ok()?;
            mem.write_u64(meta + 8, 0).ok()?;
            mem.write_u64(meta + 16, mem.read_u64(extra_data + 16).ok()?)
                .ok()?;
            mem.write_u64(meta + 24, 0).ok()?;
            mem.write_u64(meta + 32, (extra_data + 5 * 8) | 2).ok()?;
            mem.write_u32(meta + 40, 2).ok()?;
            mem.write_u32(meta + 44, 0).ok()?;
            mem.write_u32(meta + 48, 0).ok()?;
            mem.write_u32(meta + 52, 0).ok()?;
            mem.write_u32(meta + 56, if promise { 128 } else { 136 })
                .ok()?;
            mem.write_u32(meta + 60, 24).ok()?;
            mem.write_u64(meta + 64, p.desc).ok()?;
            mem.write_u64(meta + 72, 0).ok()?;
            mem.write_u64(meta + 80, p.arg).ok()?;
            Some(meta)
        }
    }
}
fn class_layout(mem: &mut GuestMemory, p: Plan, meta: u64, fields: u64) -> Option<()> {
    let Kind::Class {
        method,
        root,
        meta_root,
        ..
    } = p.kind
    else {
        return None;
    };
    let first = mem.read_u64(fields).ok()?;
    if promise_descriptor(mem, p.desc) {
        let l = layout(mem, first)?;
        if !empty_tuple_layout(mem, p.arg) || (l.size, l.stride, l.flags) != (8, 8, 0x10007) {
            return None;
        }
        let ro = mem.read_u64(meta + 32).ok()? & !7;
        let ivars = mem.read_u64(ro + 48).ok()?;
        if !mem.is_mapped(ivars, 40)
            || mem.read_u32(ivars).ok() != Some(32)
            || mem.read_u32(ivars + 4).ok() != Some(1)
        {
            return None;
        }
        let global = mem.read_u64(ivars + 8).ok()?;
        if global != 0 && mem.read_u64(global).ok() != Some(16) {
            return None;
        }
        let copy = mem.read_bytes(ivars, 40).ok()?;
        let new_ivars = mem.allocate_scratch(40)?;
        mem.write_bytes(new_ivars, &copy).ok()?;
        mem.write_u64(meta + 88, 16).ok()?;
        mem.write_u64(new_ivars + 8, meta + 88).ok()?;
        mem.write_u32(new_ivars + 32, 3).ok()?;
        mem.write_u32(new_ivars + 36, 8).ok()?;
        mem.write_u64(ro + 48, new_ivars).ok()?;
        mem.write_u32(ro + 8, 24).ok()?;
        mem.write_u32(meta + 48, 24).ok()?;
        mem.write_bytes(meta + 52, &7u16.to_le_bytes()).ok()?;
        mem.write_u64(meta + 8, root).ok()?;
        let isa = mem.read_u64(meta).ok()?;
        mem.write_u64(isa + 8, meta_root).ok()?;
        mem.write_u64(meta + 96, method).ok()?;
        return Some(());
    }
    let second = mem.read_u64(fields + 8).ok()?;
    let (arg_vwt, arg_layout) = type_layout(mem, p.arg)?;
    let (l0, l1) = if method == 0 && atomic_box_descriptor(mem, p.desc) {
        let lock_layout = layout(mem, second)?;
        if first != arg_vwt + 64
            || (arg_layout.size, arg_layout.stride, arg_layout.flags) != (8, 8, 0x10007)
            || (lock_layout.size, lock_layout.stride, lock_layout.flags) != (8, 8, 0x10007)
        {
            return None;
        }
        (arg_layout, lock_layout)
    } else {
        let raw_layout = layout(mem, first)?;
        if second != arg_vwt + 64
            || (raw_layout.size, raw_layout.stride, raw_layout.flags) != (8, 8, 7)
            || arg_layout.size == 0
        {
            return None;
        }
        (raw_layout, arg_layout)
    };
    let off1 = 24u64.checked_add(l1.align())? & !l1.align();
    let size = off1.checked_add(l1.size)?;
    let ro = (mem.read_u64(meta + 32).ok()? & !7);
    let ivars = mem.read_u64(ro + 48).ok()?;
    if !mem.is_mapped(ivars, 72)
        || mem.read_u32(ivars).ok()? != 32
        || mem.read_u32(ivars + 4).ok()? != 2
    {
        return None;
    }
    let v = meta + 88;
    let copy = mem.read_bytes(ivars, 72).ok()?;
    for (i, (off, l)) in [(16, l0), (off1, l1)].into_iter().enumerate() {
        let entry = ivars + 8 + i as u64 * 32;
        let old_global = mem.read_u64(entry).ok()?;
        // Existing global first offset is a compiler constant, not a
        // writable specialization-dependent location. Refuse mismatches.
        if old_global != 0 && mem.read_u64(old_global).ok()? != off {
            return None;
        }
        if l.size > u32::MAX as u64 {
            return None;
        }
    }
    let new_ivars = mem.allocate_scratch(72)?;
    mem.write_bytes(new_ivars, &copy).ok()?;
    for (i, (off, l)) in [(16, l0), (off1, l1)].into_iter().enumerate() {
        let entry = new_ivars + 8 + i as u64 * 32;
        mem.write_u64(v + i as u64 * 8, off).ok()?;
        mem.write_u64(entry, v + i as u64 * 8).ok()?;
        if mem.read_u32(entry + 28).ok()? != l.size as u32 {
            mem.write_u64(entry + 16, 0).ok()?;
            mem.write_u32(entry + 28, l.size as u32).ok()?;
            mem.write_u32(entry + 24, (l.align() + 1).trailing_zeros())
                .ok()?;
        }
    }
    mem.write_u64(ro + 48, new_ivars).ok()?;
    mem.write_u32(ro + 8, u32::try_from(size).ok()?).ok()?;
    mem.write_u32(meta + 48, u32::try_from(size).ok()?).ok()?;
    mem.write_bytes(meta + 52, &(l1.align().max(7) as u16).to_le_bytes())
        .ok()?;
    mem.write_u64(meta + 8, root).ok()?;
    let isa = mem.read_u64(meta).ok()?;
    mem.write_u64(isa + 8, meta_root).ok()?;
    mem.write_u64(meta + 104, method).ok()?;
    // Generic ObjC name/registration and reflection are not fabricated; this
    // is a native Swift class with original descriptor and method table.
    Some(())
}
#[derive(Default)]
struct Cache {
    ready: HashMap<(u64, u64), (u64, u64)>,
    pending: HashMap<(u64, u64), (Plan, u64)>,
}
#[derive(Clone)]
pub(super) struct Runtime(Arc<Mutex<Cache>>);
impl Runtime {
    fn state(&self, mem: &GuestMemory, a: &StubArgs, arg: u64) -> Option<u64> {
        if static_native_class_complete(mem, arg) || named_empty_tuple(mem, a, arg) {
            return Some(COMPLETE);
        }
        if let Some((_, state)) = self
            .0
            .lock()
            .unwrap()
            .ready
            .values()
            .find(|(m, _)| *m == arg)
            .copied()
        {
            return Some(state);
        }
        type_layout(mem, arg).map(|_| LAYOUT)
    }
    pub(super) fn init_class(&self, a: &StubArgs, mem: &mut GuestMemory) -> Option<StubOutcome> {
        let p = self
            .0
            .lock()
            .unwrap()
            .pending
            .values()
            .find(|(_, m)| *m == a.args[0])
            .map(|(p, _)| *p)?;
        let promise = promise_descriptor(mem, p.desc);
        if !matches!(p.kind, Kind::Class { .. })
            || a.args[1] != 0
            || a.args[2] != if promise { 1 } else { 2 }
            || a.args[4] != a.args[0] + 88
        {
            return Some(unsupported("generic class field arguments"));
        }
        let atomic =
            matches!(p.kind, Kind::Class { method: 0, .. }) && atomic_box_descriptor(mem, p.desc);
        let witness_field = mem.read_u64(a.args[3] + if atomic { 8 } else { 0 }).ok();
        let symbol = if atomic || promise {
            "_$sBOWV"
        } else {
            "_$sBpWV"
        };
        if !a.addr_names.iter().any(|(&ptr, n)| {
            n.as_str() == symbol
                && witness_field == ptr.checked_add(64)
                && mem.is_mapped(ptr, 88)
                && mem.read_u64(ptr).ok().is_some_and(|v| v != 0)
        }) {
            return Some(unsupported("raw pointer witness binding"));
        }
        Some(if class_layout(mem, p, a.args[0], a.args[3]).is_some() {
            StubOutcome::Return2(0, 0)
        } else {
            unsupported("generic class layout")
        })
    }
}
fn unsupported(s: &str) -> StubOutcome {
    eprintln!("[Swift] unsupported compiler generic metadata: {s}");
    StubOutcome::Exit(134)
}
fn request_state(r: u64) -> Option<u64> {
    if r & !0x1ff != 0 {
        return None;
    }
    match r & 0xff {
        0 | 0x3f => Some(r & 0xff),
        _ => None,
    }
}
fn publish(c: &Runtime, key: (u64, u64), meta: u64, state: u64) -> GuestCallbackResult {
    let mut c = c.0.lock().unwrap();
    c.pending.remove(&key);
    c.ready.insert(key, (meta, state));
    GuestCallbackResult::Return2(meta, state)
}
pub(super) fn install(reg: &mut StubRegistry) -> Runtime {
    let r = Runtime(Arc::new(Mutex::new(Cache::default())));
    let cache = r.clone();
    reg.register(
        "swift_getGenericMetadata",
        stub_handler(move |a, mem, _| {
            let Some(request) = request_state(a.args[0]) else {
                return unsupported("metadata request");
            };
            let Some(arg) = mem.read_u64(a.args[1]).ok() else {
                return unsupported("generic argument pointer");
            };
            let Some(state) = cache.state(mem, a, arg) else {
                return unsupported("generic argument metadata");
            };
            let Some(p) = plan(mem, a, a.args[2], arg, state) else {
                return unsupported("compiler pattern");
            };
            // A layout-only generic parameter cannot satisfy a complete blocking
            // request; never present it as a transitive completion.
            if p.state > request && a.args[0] & 0x100 == 0 {
                return unsupported("generic argument is only layout-complete");
            }
            let key = (p.desc, p.arg);
            {
                let mut c = cache.0.lock().unwrap();
                if let Some(&(meta, state)) = c.ready.get(&key) {
                    return StubOutcome::Return2(meta, state);
                }
                if c.pending.contains_key(&key) {
                    return unsupported("recursive/concurrent generic instantiation");
                }
                c.pending.insert(key, (p, 0));
            }
            let Some(scratch) = mem.allocate_scratch(40) else {
                cache.0.lock().unwrap().pending.remove(&key);
                return unsupported("generic completion scratch");
            };
            if mem.write_u64(scratch, p.arg).is_err() {
                mem.release_scratch(scratch);
                cache.0.lock().unwrap().pending.remove(&key);
                return unsupported("generic argument scratch");
            }
            let cache = cache.clone();
            StubOutcome::GuestCallback(
                GuestCallback::new(
                    p.inst,
                    [p.desc, scratch, p.pattern, 0, 0, 0, 0, 0],
                    move |ret, mem| {
                        let meta = ret.x[0];
                        if meta == 0
                            || cache.0.lock().unwrap().pending.get(&key).map(|(_, m)| *m)
                                != Some(meta)
                        {
                            return GuestCallbackResult::Fail(
                                "generic instantiator did not return allocated metadata",
                            );
                        }
                        if p.complete == 0 {
                            return publish(&cache, key, meta, p.state);
                        }
                        let cache = cache.clone();
                        let ctx = scratch + 8;
                        if mem.write_bytes(ctx, &[0; 32]).is_err() {
                            return GuestCallbackResult::Fail("generic completion context");
                        }
                        GuestCallbackResult::Call(GuestCallback::new(
                            p.complete,
                            [meta, ctx, p.pattern, 0, 0, 0, 0, 0],
                            move |ret, mem| {
                                let promise = promise_descriptor(mem, p.desc);
                                if ret.x[0] != 0
                                    || mem.read_u64(meta + 88).ok() != Some(16)
                                    || (if promise {
                                        mem.read_u32(meta + 48).ok() != Some(24)
                                            || mem
                                                .read_u64(meta + 96)
                                                .ok()
                                                .is_none_or(|f| !mem.is_image_executable(f))
                                    } else {
                                        mem.read_u32(meta + 48).ok().is_none_or(|s| s < 32)
                                            || mem.read_u64(meta + 96).ok().is_none_or(|s| s < 24)
                                    })
                                {
                                    return GuestCallbackResult::Fail(
                                        "generic class completion dependency or invalid layout",
                                    );
                                }
                                publish(&cache, key, meta, p.state)
                            },
                        ))
                    },
                )
                .with_scratch(scratch),
            )
        }),
    );
    for (name, is_class) in [
        ("swift_allocateGenericValueMetadata", false),
        ("swift_allocateGenericClassMetadata", true),
    ] {
        let cache = r.clone();
        reg.register(
            name,
            stub_handler(move |a, mem, _| {
                let Some(arg) = mem.read_u64(a.args[1]).ok() else {
                    return unsupported("allocator generic arguments");
                };
                let key = (a.args[0], arg);
                let Some((p, 0)) = cache.0.lock().unwrap().pending.get(&key).copied() else {
                    return unsupported("allocator without pending instantiation");
                };
                if p.pattern != a.args[2] || matches!(p.kind, Kind::Class { .. }) != is_class {
                    return unsupported("allocator pattern identity");
                }
                let Some(meta) = allocate(mem, p, if is_class { 0 } else { a.args[3] }) else {
                    return unsupported("compiler pattern allocation");
                };
                cache.0.lock().unwrap().pending.insert(key, (p, meta));
                StubOutcome::Return(meta)
            }),
        );
    }
    let cache = r.clone();
    reg.register(
        "swift_checkMetadataState",
        stub_handler(move |a, mem, _| {
            let Some(req) = request_state(a.args[0]) else {
                return unsupported("state request");
            };
            let Some(state) = cache.state(mem, a, a.args[1]) else {
                return unsupported("state metadata layout");
            };
            if state > req && a.args[0] & 0x100 == 0 {
                return unsupported("incomplete blocking metadata");
            }
            StubOutcome::Return2(a.args[1], state)
        }),
    );
    r
}

#[cfg(test)]
mod tests {
    #[test]
    fn generic_layout_only_accepts_certified_complete_inline_existentials() {
        use super::*;
        let mut m = GuestMemory::new();
        m.map_region(0x10000, 0x1000);
        let proto = 0x10100;
        m.write_u32(proto, 0x10043).unwrap();
        let any = crate::swift_existential::bind_inline_opaque(&mut m, None).unwrap();
        let settings = crate::swift_existential::bind_inline_opaque(&mut m, Some(proto)).unwrap();
        for (meta, size) in [(any, 32), (settings, 40)] {
            let (w, l) = type_layout(&m, meta).unwrap();
            assert_eq!((l.size, l.stride, l.flags), (size, size, 0x30007));
            let old = m.read_u64(w + 16).unwrap();
            m.write_u64(w + 16, w).unwrap();
            assert!(type_layout(&m, meta).is_none());
            m.write_u64(w + 16, old).unwrap();
            assert!(type_layout(&m, meta).is_some());
        }
        m.write_u64(settings + 16, 0).unwrap();
        assert!(type_layout(&m, settings).is_none());
        let fake = 0x10200;
        m.write_u64(fake, 0x303).unwrap();
        m.write_u64(fake - 8, m.read_u64(any - 8).unwrap()).unwrap();
        assert!(type_layout(&m, fake).is_none());
        m.release_scratch(any - 0x100);
        assert!(type_layout(&m, any).is_none());
    }
    use super::*;
    #[test]
    fn modern_generic_value_header_and_real_field_pattern() {
        let mut m = GuestMemory::new();
        m.map_region(0x10000, 0x4000);
        let p = Plan {
            desc: 0x10100,
            pattern: 0x10200,
            inst: 0x10300,
            complete: 0,
            arg: 0x10400,
            state: COMPLETE,
            kind: Kind::Value {
                vwt: 0x10500,
                extra: 0x10600,
            },
        };
        m.write_u64(0x10600, 0).unwrap();
        assert!(allocate(&mut m, p, 8).is_none());
        let meta = allocate(&mut m, p, 16).unwrap();
        assert_eq!(m.read_u64(meta - 16).unwrap(), 0);
        assert_eq!(m.read_u64(meta - 8).unwrap(), 0x10500);
        assert_eq!(m.read_u64(meta).unwrap(), 0x200);
        assert_eq!(m.read_u64(meta + 8).unwrap(), p.desc);
        assert_eq!(m.read_u64(meta + 16).unwrap(), p.arg);
        assert_eq!(m.read_u64(meta + 24).unwrap(), 0);
    }
    #[test]
    fn promise_class_has_one_objc_reference_and_real_method_slot() {
        let mut m = GuestMemory::new();
        m.map_region(0x10000, 0x9000);
        let (desc, module, extra, arg, vwt, ivars, field, global) = (
            0x10100, 0x10200, 0x10400, 0x10600, 0x10700, 0x10900, 0x10b00, 0x10c00,
        );
        m.write_u32(desc + 4, (module as i64 - (desc + 4) as i64) as i32 as u32)
            .unwrap();
        m.write_u32(desc + 8, (0x10300i64 - (desc + 8) as i64) as i32 as u32)
            .unwrap();
        m.write_bytes(0x10300, b"Promise\0").unwrap();
        m.write_u32(module + 8, (0x10340i64 - (module + 8) as i64) as i32 as u32)
            .unwrap();
        m.write_bytes(0x10340, b"Promises\0").unwrap();
        m.write_u32(desc + 28, 13).unwrap();
        m.write_u32(desc + 32, 3).unwrap();
        m.write_u32(desc + 36, 1).unwrap();
        m.write_u64(arg - 8, vwt).unwrap();
        m.write_u64(arg, 0x301).unwrap();
        m.write_u64(vwt + 72, 1).unwrap();
        m.write_u64(extra, 0x12000).unwrap();
        m.write_u64(extra + 40 + 48, ivars).unwrap();
        m.write_u32(ivars, 32).unwrap();
        m.write_u32(ivars + 4, 1).unwrap();
        m.write_u64(ivars + 8, global).unwrap();
        m.write_u64(global, 16).unwrap();
        m.write_u64(field, field + 32).unwrap();
        m.write_u64(field + 32, 8).unwrap();
        m.write_u64(field + 40, 8).unwrap();
        m.write_u32(field + 48, 0x10007).unwrap();
        let p = Plan {
            desc,
            pattern: 0,
            inst: 0,
            complete: 1,
            arg,
            state: COMPLETE,
            kind: Kind::Class {
                destroy: 0x13000,
                extra,
                method: 0x14000,
                native_vwt: 0x15000,
                root: 0x16000,
                meta_root: 0x12000,
            },
        };
        let meta = allocate(&mut m, p, 0).unwrap();
        assert_eq!(m.read_u32(meta + 56).unwrap(), 128);
        assert_eq!(m.read_u64(meta).unwrap(), meta + 104);
        class_layout(&mut m, p, meta, field).unwrap();
        assert_eq!(m.read_u32(meta + 48).unwrap(), 24);
        assert_eq!(m.read_u64(meta + 88).unwrap(), 16);
        assert_eq!(m.read_u64(meta + 96).unwrap(), 0x14000);
        assert_eq!(m.read_u64(meta + 104).unwrap(), 0x12000);
        m.write_u64(arg + 8, 1).unwrap();
        assert!(class_layout(&mut m, p, meta, field).is_none());
    }

    #[test]
    fn compiler_class_pattern_header_and_layout_use_actual_argument_witness() {
        let mut m = GuestMemory::new();
        m.map_region(0x10000, 0x8000);
        let (extra, desc, arg, vwt, ivars, global) =
            (0x10100, 0x10300, 0x10500, 0x10700, 0x10900, 0x10a00);
        let p = Plan {
            desc,
            pattern: 0x10b00,
            inst: 0x10c00,
            complete: 0x10d00,
            arg,
            state: LAYOUT,
            kind: Kind::Class {
                destroy: 0x10e00,
                extra,
                method: 0x10f00,
                native_vwt: 0x11000,
                root: 0x11100,
                meta_root: 0x11200,
            },
        };
        m.write_u64(extra, 0x11200).unwrap();
        m.write_u64(extra + 16, 0x11300).unwrap();
        m.write_u32(extra + 44, 16).unwrap();
        m.write_u32(extra + 48, 24).unwrap();
        m.write_u64(extra + 40 + 48, ivars).unwrap();
        m.write_u32(ivars, 32).unwrap();
        m.write_u32(ivars + 4, 2).unwrap();
        m.write_u64(ivars + 8, global).unwrap();
        m.write_u32(ivars + 36, 8).unwrap();
        m.write_u32(ivars + 32, 3).unwrap();
        m.write_u64(global, 16).unwrap();
        m.write_u64(arg - 8, vwt).unwrap();
        m.write_u64(arg, 0x200).unwrap();
        m.write_u64(vwt, 0x10300).unwrap();
        m.write_u64(vwt + 64, 16).unwrap();
        m.write_u64(vwt + 72, 16).unwrap();
        m.write_u32(vwt + 80, 0x10007).unwrap();
        let raw = 0x11400;
        let fields = 0x11500;
        m.write_u64(raw, 8).unwrap();
        m.write_u64(raw + 8, 8).unwrap();
        m.write_u32(raw + 16, 7).unwrap();
        m.write_u64(fields, raw).unwrap();
        m.write_u64(fields + 8, vwt + 64).unwrap();
        let meta = allocate(&mut m, p, 0).unwrap();
        assert_eq!(m.read_u64(meta - 24).unwrap(), 0);
        assert_eq!(m.read_u64(meta - 16).unwrap(), 0x10e00);
        assert_eq!(m.read_u64(meta - 8).unwrap(), 0x11000);
        assert_eq!(m.read_u32(meta + 56).unwrap(), 136);
        assert_eq!(m.read_u64(meta + 80).unwrap(), arg);
        class_layout(&mut m, p, meta, fields).unwrap();
        assert_eq!(m.read_u32(meta + 48).unwrap(), 40);
        assert_eq!(m.read_u64(meta + 88).unwrap(), 16);
        assert_eq!(m.read_u64(meta + 96).unwrap(), 24);
        assert_eq!(m.read_u64(meta + 104).unwrap(), 0x10f00);
        assert_eq!(m.read_u64(meta + 8).unwrap(), 0x11100);
        let ro = m.read_u64(meta + 32).unwrap() & !7;
        let cloned = m.read_u64(ro + 48).unwrap();
        assert_ne!(cloned, ivars);
        assert_eq!(m.read_u64(cloned + 8).unwrap(), meta + 88);
        assert_eq!(m.read_u64(cloned + 40).unwrap(), meta + 96);
        assert_eq!(m.read_u32(cloned + 68).unwrap(), 16);
    }
}
