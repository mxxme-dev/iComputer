//! Objective-C property accessors for the cooperative Darwin guest runtime.

use super::{guest_objc_class_name, mask48, parse_guest_method_list, FrameworkState, GuestMemory};
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};
use wineglass_runtime::stubs::{
    stub_handler, GuestCallback, GuestCallbackResult, StubOutcome, StubRegistry,
};

const MAX_SNAPSHOT_BYTES: usize = 16 * 1024 * 1024;

#[derive(Clone, Copy)]
struct Method {
    imp: u64,
    selector: u64,
}

fn guest_method(
    g: &mut FrameworkState,
    mem: &GuestMemory,
    object: u64,
    name: &str,
) -> Option<Method> {
    let mut imp = g
        .objc
        .object_class(object)
        .and_then(|c| g.objc.lookup_guest_imp(c, name));
    if imp.is_none() {
        // Not every instance was allocated by Foundation's wrapper. Respect
        // real guest method tables when its isa is a known guest class.
        let mut class = mask48(mem.read_u64(object).ok()?);
        for _ in 0..16 {
            if class == 0 || !g.guest_classes.values().any(|&v| v == class) {
                break;
            }
            let (_, ro) = guest_objc_class_name(mem, class);
            imp = parse_guest_method_list(mem, ro)
                .into_iter()
                .find_map(|(selector, imp)| (selector == name).then_some(imp));
            if imp.is_some() {
                break;
            }
            class = mask48(mem.read_u64(class.checked_add(8)?).ok()?);
        }
    }
    Some(Method {
        imp: imp?,
        selector: g.objc.intern_selector(name),
    })
}

fn slot(mem: &GuestMemory, object: u64, offset: u64) -> Option<u64> {
    // An ivar lives at a positive ptrdiff_t from a nonnull object. Zero is
    // objc4's special object_setClass form, not a copyable property slot.
    if object == 0 || offset as i64 <= 0 {
        return None;
    }
    let slot = object.checked_add(offset)?;
    (slot & 7 == 0 && mem.is_mapped(slot, 8)).then_some(slot)
}

fn native_copy(
    g: &mut FrameworkState,
    mem: &GuestMemory,
    addr_names: &std::collections::HashMap<u64, String>,
    object: u64,
) -> Option<u64> {
    if object == 0 {
        return Some(0);
    }
    match g.objc.object_class(object) {
        Some("NSString")
        | Some("NSArray")
        | Some("NSDictionary")
        | Some("NSData")
        | Some("NSNumber")
        | Some("NSDecimalNumber")
        | Some("NSDate")
        | Some("NSURL") => {
            // The immutable Foundation arena uses process-lifetime object ids.
            // These NSCopying objects may legally return retained self.
            Some(object)
        }
        Some("NSMutableString") => {
            let text = g.strings.get(&object)?;
            if text.len() > MAX_SNAPSHOT_BYTES {
                return None;
            }
            Some(g.ns_string(text.clone()))
        }
        Some("NSMutableData") => {
            let bytes = g.data_blobs.get(&object)?;
            if bytes.len() > MAX_SNAPSHOT_BYTES {
                return None;
            }
            let bytes = bytes.clone();
            let id = g.objc.alloc_object("NSData");
            g.data_blobs.insert(id, bytes);
            Some(id)
        }
        Some("NSMutableArray") => {
            let data = g.arrays.get(&object)?;
            if data.len() > MAX_SNAPSHOT_BYTES / std::mem::size_of::<u64>() {
                return None;
            }
            let data = data.clone();
            let id = g.objc.alloc_object("NSArray");
            g.arrays.insert(id, data);
            Some(id)
        }
        Some("NSMutableDictionary") => {
            let data = g.dictionaries.get(&object)?;
            if data.len() > MAX_SNAPSHOT_BYTES / std::mem::size_of::<(u64, u64)>() {
                return None;
            }
            let data = data.clone();
            let id = g.objc.alloc_object("NSDictionary");
            g.dictionaries.insert(id, data);
            Some(id)
        }
        _ => {
            // String literals have the imported CF constant-string isa, and
            // are immortal. Don't interpret untyped guest addresses as text.
            let isa = mask48(mem.read_u64(object).ok()?);
            addr_names
                .get(&isa)
                .filter(|name| name.trim_start_matches('_') == "CFConstantStringClassReference")
                .map(|_| object)
        }
    }
}

fn swap_and_release(
    state: &Arc<Mutex<FrameworkState>>,
    mem: &mut GuestMemory,
    slot: u64,
    owned: u64,
) -> Result<Option<GuestCallback>, &'static str> {
    // An atomic read/exchange is one native operation on the exclusive
    // guest memory. No guest code or cooperative scheduler runs inside it.
    let old = mem.read_u64(slot).map_err(|_| "unmapped property slot")?;
    mem.write_u64(slot, owned)
        .map_err(|_| "unmapped property slot")?;
    if old == 0 {
        return Ok(None);
    }
    // Real guest MRC/custom ownership methods run after the exchange, with
    // no framework lock held. Ordinary ARC/Foundation values use the
    // existing session-lifetime object policy, not premature slot-based GC.
    let release = guest_method(&mut state.lock().unwrap(), mem, old, "release");
    Ok(release.map(|m| {
        GuestCallback::new(m.imp, [old, m.selector, 0, 0, 0, 0, 0, 0], |_, _| {
            GuestCallbackResult::Return(0)
        })
    }))
}

// Apple's 64-bit Block ABI: stack literal (32-byte header + captures),
// descriptor size and optional guest copy/dispose helpers. Owned copies live
// for the guest session, like the existing Objective-C ARC object arena.
const BLOCK_HAS_COPY_DISPOSE: u32 = 1 << 25;
const BLOCK_IS_GLOBAL: u32 = 1 << 28;
const BLOCK_NEEDS_FREE: u32 = 1 << 24;
const MAX_BLOCK_BYTES: u64 = 64 * 1024;
const MAX_BLOCK_COPIES: usize = 1024;

pub(super) type BlockCopies = Arc<Mutex<HashSet<u64>>>;
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct BlockCopy {
    pub(super) object: u64,
    pub(super) helper: Option<u64>,
}

fn block_kind(
    mem: &GuestMemory,
    names: &HashMap<u64, String>,
    object: u64,
) -> Option<&'static str> {
    let isa = mask48(mem.read_u64(object).ok()?);
    match names.get(&isa)?.trim_start_matches('_') {
        "NSConcreteStackBlock" => Some("stack"),
        "NSConcreteGlobalBlock" => Some("global"),
        "NSConcreteMallocBlock" => Some("malloc"),
        _ => None,
    }
}
pub(super) fn copy_block(
    mem: &mut GuestMemory,
    names: &HashMap<u64, String>,
    copies: &BlockCopies,
    object: u64,
) -> Result<Option<BlockCopy>, &'static str> {
    if object == 0 {
        return Ok(None);
    }
    let mut owned = copies.lock().unwrap();
    if owned.contains(&object) {
        return Ok(Some(BlockCopy {
            object,
            helper: None,
        }));
    }
    let Some(kind) = block_kind(mem, names, object) else {
        return Ok(None);
    };
    if !mem.is_mapped(object, 32) {
        return Err("unmapped Block header");
    }
    let flags = mem
        .read_u32(object + 8)
        .map_err(|_| "invalid Block flags")?;
    let invoke = mem
        .read_u64(object + 16)
        .map_err(|_| "invalid Block invoke")?;
    let descriptor = mem
        .read_u64(object + 24)
        .map_err(|_| "invalid Block descriptor")?;
    if invoke == 0 || descriptor == 0 || !mem.is_mapped(descriptor, 16) {
        return Err("invalid Block descriptor/invoke");
    }
    let size = mem
        .read_u64(descriptor + 8)
        .map_err(|_| "invalid Block size")?;
    if !(32..=MAX_BLOCK_BYTES).contains(&size) || !mem.is_mapped(object, size) {
        return Err("invalid Block literal size");
    }
    if kind == "global" || flags & BLOCK_IS_GLOBAL != 0 || kind == "malloc" {
        return Ok(Some(BlockCopy {
            object,
            helper: None,
        }));
    }
    if owned.len() >= MAX_BLOCK_COPIES {
        return Err("Block copy budget exceeded");
    }
    let helper = if flags & BLOCK_HAS_COPY_DISPOSE != 0 {
        if !mem.is_mapped(descriptor, 32) {
            return Err("unmapped Block copy descriptor");
        }
        let copy = mem
            .read_u64(descriptor + 16)
            .map_err(|_| "invalid Block copy helper")?;
        let dispose = mem
            .read_u64(descriptor + 24)
            .map_err(|_| "invalid Block dispose helper")?;
        if copy == 0 || dispose == 0 {
            return Err("missing Block helper");
        }
        Some(copy)
    } else {
        None
    };
    let data = mem
        .read_bytes(object, size as usize)
        .map_err(|_| "invalid Block bytes")?;
    let copy = mem
        .allocate_scratch(size)
        .ok_or("Block allocation failed")?;
    let new_isa = names
        .iter()
        .find(|(_, name)| name.trim_start_matches('_') == "NSConcreteMallocBlock")
        .map(|(addr, _)| *addr)
        .unwrap_or_else(|| mem.read_u64(object).unwrap_or(0));
    if mem.write_bytes(copy, &data).is_err()
        || mem.write_u64(copy, new_isa).is_err()
        || mem
            .write_u32(copy + 8, (flags & !0xffff) | BLOCK_NEEDS_FREE | 2)
            .is_err()
    {
        mem.release_scratch(copy);
        return Err("Block copy write failed");
    }
    owned.insert(copy);
    Ok(Some(BlockCopy {
        object: copy,
        helper,
    }))
}

/// The native blocks are Objective-C objects, but their loader-resolved ISA
/// can be a data-symbol address rather than a registered Foundation class.
/// Handle real Block copy selectors before generic class/message fallback.
pub(super) fn copy_message(
    g: &FrameworkState,
    a: &wineglass_runtime::stubs::StubArgs,
    mem: &mut GuestMemory,
    sel: &str,
) -> Option<StubOutcome> {
    if !matches!(sel, "copy" | "copyWithZone:") {
        return None;
    }
    let source = a.args[0];
    let owned = g.block_copies.lock().unwrap().contains(&source);
    let kind = block_kind(mem, &a.addr_names, source);
    if !owned && kind.is_none() {
        return None;
    }
    let unsupported = |why: &str| Some(fail(why, a.call_site));
    if sel == "copyWithZone:" && a.args[2] != 0 {
        return unsupported("non-default Block copy zone");
    }
    if !mem.is_mapped(source, 32) {
        return unsupported("invalid Block literal header");
    }
    let flags = mem.read_u32(source + 8).ok()?;
    let invoke = mem.read_u64(source + 16).ok()?;
    let desc = mem.read_u64(source + 24).ok()?;
    if !mem.is_image_executable(invoke) || !mem.is_mapped(desc, 16) {
        return unsupported("invalid Block invoke or descriptor");
    }
    let size = mem.read_u64(desc + 8).ok()?;
    if !(32..=MAX_BLOCK_BYTES).contains(&size) || !mem.is_mapped(source, size) {
        return unsupported("invalid Block copy size");
    }
    if owned {
        if flags & BLOCK_NEEDS_FREE == 0 || flags & BLOCK_IS_GLOBAL != 0 {
            return unsupported("invalid owned Block flags");
        }
    } else {
        match kind {
            Some("global") if flags & BLOCK_IS_GLOBAL != 0 && flags & BLOCK_NEEDS_FREE == 0 => {}
            Some("stack") if flags & (BLOCK_IS_GLOBAL | BLOCK_NEEDS_FREE) == 0 => {}
            Some("malloc") => return unsupported("foreign malloc Block ownership is unavailable"),
            _ => return unsupported("Block ISA/flags disagree"),
        }
    }
    if flags & BLOCK_HAS_COPY_DISPOSE != 0 {
        if !mem.is_mapped(desc, 32)
            || !mem
                .read_u64(desc + 16)
                .ok()
                .is_some_and(|p| mem.is_image_executable(p))
            || !mem
                .read_u64(desc + 24)
                .ok()
                .is_some_and(|p| mem.is_image_executable(p))
        {
            return unsupported("invalid Block copy/dispose helper");
        }
    }
    match copy_block(mem, &a.addr_names, &g.block_copies, source) {
        Ok(Some(c)) => Some(if let Some(helper) = c.helper {
            StubOutcome::GuestCallback(GuestCallback::new(
                helper,
                [c.object, source, 0, 0, 0, 0, 0, 0],
                move |_, _| GuestCallbackResult::Return(c.object),
            ))
        } else {
            StubOutcome::Return(c.object)
        }),
        Ok(None) => unsupported("unrecognized verified Block copy"),
        Err(reason) => unsupported(reason),
    }
}

// Blocks ABI __block record: isa, forwarding pointer, flags, size, optional
// keep/destroy helpers, captured payload. Promote the actual record and keep
// both stack and heap forwarding pointers consistent for every capture.
fn copy_byref(
    mem: &mut GuestMemory,
    copies: &BlockCopies,
    src: u64,
) -> Result<BlockCopy, &'static str> {
    if src == 0 || !mem.is_mapped(src, 24) {
        return Err("invalid byref header");
    }
    let forwarding = mem
        .read_u64(src + 8)
        .map_err(|_| "invalid byref forwarding")?;
    let mut owned = copies.lock().unwrap();
    if owned.contains(&forwarding) {
        return Ok(BlockCopy {
            object: forwarding,
            helper: None,
        });
    }
    if forwarding != src || owned.len() >= MAX_BLOCK_COPIES {
        return Err("invalid or excessive byref capture");
    }
    let flags = mem.read_u32(src + 16).map_err(|_| "invalid byref flags")?;
    let size = u64::from(mem.read_u32(src + 20).map_err(|_| "invalid byref size")?);
    if !(24..=MAX_BLOCK_BYTES).contains(&size) || !mem.is_mapped(src, size) {
        return Err("invalid byref record size");
    }
    let helper = if flags & BLOCK_HAS_COPY_DISPOSE != 0 {
        if size < 40 {
            return Err("truncated byref helpers");
        }
        let keep = mem.read_u64(src + 24).map_err(|_| "missing byref keep")?;
        let destroy = mem
            .read_u64(src + 32)
            .map_err(|_| "missing byref destroy")?;
        if keep == 0 || destroy == 0 {
            return Err("missing byref helper");
        }
        Some(keep)
    } else {
        None
    };
    let bytes = mem
        .read_bytes(src, size as usize)
        .map_err(|_| "invalid byref bytes")?;
    let dst = mem
        .allocate_scratch(size)
        .ok_or("byref allocation failed")?;
    if mem.write_bytes(dst, &bytes).is_err()
        || mem.write_u64(dst + 8, dst).is_err()
        || mem
            .write_u32(dst + 16, (flags & !0xffff) | BLOCK_NEEDS_FREE | 2)
            .is_err()
        || mem.write_u64(src + 8, dst).is_err()
    {
        mem.release_scratch(dst);
        return Err("byref copy write failed");
    }
    owned.insert(dst);
    Ok(BlockCopy {
        object: dst,
        helper,
    })
}

fn fail(message: &str, site: u64) -> StubOutcome {
    eprintln!("[compatibility] Objective-C property: {message} at call_site={site:#x}");
    StubOutcome::Exit(134)
}

pub(super) fn install(reg: &mut StubRegistry, state: Arc<Mutex<FrameworkState>>) {
    let blocks = state.lock().unwrap().block_copies.clone();
    let byrefs: BlockCopies = Default::default();
    let byref_assign = byrefs.clone();
    let nested_blocks = blocks.clone();
    reg.register(
        "_Block_object_assign",
        stub_handler(move |a, mem, _| {
            let [slot, src, flags, ..] = a.args;
            if slot == 0 || !mem.is_mapped(slot, 8) {
                return fail("invalid Block capture destination", a.call_site);
            }
            if matches!(flags, 3 | 131) || src == 0 {
                return if mem.write_u64(slot, src).is_ok() {
                    StubOutcome::Return(0)
                } else {
                    fail("invalid object capture", a.call_site)
                };
            }
            let copy = match flags {
                8 => copy_byref(mem, &byref_assign, src),
                7 | 135 => copy_block(mem, &a.addr_names, &nested_blocks, src)
                    .and_then(|c| c.ok_or("unrecognized nested Block")),
                _ => Err("unsupported Block object assignment"),
            };
            match copy {
                Ok(c) => {
                    if let Some(helper) = c.helper {
                        StubOutcome::GuestCallback(GuestCallback::new(
                            helper,
                            [c.object, src, 0, 0, 0, 0, 0, 0],
                            move |_, mem| {
                                if mem.write_u64(slot, c.object).is_ok() {
                                    GuestCallbackResult::Return(0)
                                } else {
                                    GuestCallbackResult::Fail(
                                        "Block capture destination became invalid",
                                    )
                                }
                            },
                        ))
                    } else if mem.write_u64(slot, c.object).is_ok() {
                        StubOutcome::Return(0)
                    } else {
                        fail("Block capture write failed", a.call_site)
                    }
                }
                Err(reason) => {
                    eprintln!("[compatibility] Block assignment flags={flags:#x}");
                    fail(reason, a.call_site)
                }
            }
        }),
    );
    let byref_dispose = byrefs.clone();
    reg.register(
        "_Block_object_dispose",
        stub_handler(move |a, mem, _| {
            let [src, flags, ..] = a.args;
            // The guest object and promoted record arenas are session-owned.
            // Do not free a shared forwarding record while another block can refer to it.
            if src == 0
                || matches!(flags, 3 | 7 | 131 | 135)
                || (flags == 8
                    && src
                        .checked_add(8)
                        .and_then(|p| mem.read_u64(p).ok())
                        .is_some_and(|p| p == src || byref_dispose.lock().unwrap().contains(&p)))
            {
                StubOutcome::Return(0)
            } else {
                fail("unsupported Block object disposal", a.call_site)
            }
        }),
    );
    for symbol in ["_Block_copy", "objc_retainBlock"] {
        let copies = blocks.clone();
        reg.register(
            symbol,
            stub_handler(move |a, mem, _| {
                if a.args[0] == 0 {
                    return StubOutcome::Return(0);
                }
                match copy_block(mem, &a.addr_names, &copies, a.args[0]) {
                    Ok(Some(c)) => {
                        if let Some(helper) = c.helper {
                            StubOutcome::GuestCallback(GuestCallback::new(
                                helper,
                                [c.object, a.args[0], 0, 0, 0, 0, 0, 0],
                                move |_, _| GuestCallbackResult::Return(c.object),
                            ))
                        } else {
                            StubOutcome::Return(c.object)
                        }
                    }
                    // objc_retainBlock previously acted as a session-lifetime retain
                    // for native bridge objects; preserve that compatibility path.
                    Ok(None) if symbol == "objc_retainBlock" => StubOutcome::Return(a.args[0]),
                    Ok(None) => fail("unrecognized Block copy", a.call_site),
                    Err(reason) => fail(reason, a.call_site),
                }
            }),
        );
    }
    let st = state.clone();
    let copy_set = stub_handler(move |a, mem, _| {
        let [object, _, value, offset, ..] = a.args;
        let Some(slot) = slot(mem, object, offset) else {
            return fail("invalid copy-property ivar", a.call_site);
        };
        match copy_block(mem, &a.addr_names, &blocks, value) {
            Ok(Some(c)) => {
                if let Some(helper) = c.helper {
                    let state = st.clone();
                    return StubOutcome::GuestCallback(GuestCallback::new(
                        helper,
                        [c.object, value, 0, 0, 0, 0, 0, 0],
                        move |_, mem| match swap_and_release(&state, mem, slot, c.object) {
                            Ok(Some(release)) => GuestCallbackResult::Call(release),
                            Ok(None) => GuestCallbackResult::Return(0),
                            Err(error) => GuestCallbackResult::Fail(error),
                        },
                    ));
                }
                return match swap_and_release(&st, mem, slot, c.object) {
                    Ok(Some(release)) => StubOutcome::GuestCallback(release),
                    Ok(None) => StubOutcome::Return(0),
                    Err(error) => fail(error, a.call_site),
                };
            }
            Ok(None) => {}
            Err(error) => return fail(error, a.call_site),
        }
        let mut g = st.lock().unwrap();
        if value != 0 {
            if let Some(copy) = guest_method(&mut g, mem, value, "copyWithZone:") {
                // -copyWithZone: returns an owned value; don't retain it again.
                drop(g);
                let state = st.clone();
                return StubOutcome::GuestCallback(GuestCallback::new(
                    copy.imp,
                    [value, copy.selector, 0, 0, 0, 0, 0, 0],
                    move |response, mem| match swap_and_release(&state, mem, slot, response.x[0]) {
                        Ok(Some(release)) => GuestCallbackResult::Call(release),
                        Ok(None) => GuestCallbackResult::Return(0),
                        Err(error) => GuestCallbackResult::Fail(error),
                    },
                ));
            }
        }
        let owned = native_copy(&mut g, mem, &a.addr_names, value);
        drop(g);
        let Some(owned) = owned else {
            return fail(
                "value has no supported copyWithZone: implementation",
                a.call_site,
            );
        };
        match swap_and_release(&st, mem, slot, owned) {
            Ok(Some(release)) => StubOutcome::GuestCallback(release),
            Ok(None) => StubOutcome::Return(0),
            Err(error) => fail(error, a.call_site),
        }
    });
    reg.register("objc_setProperty_atomic_copy", copy_set.clone());
    reg.register("objc_setProperty_nonatomic_copy", copy_set);

    reg.register(
        "objc_getProperty",
        stub_handler(move |a, mem, _| {
            let [object, _, offset, atomic, ..] = a.args;
            let mut g = state.lock().unwrap();
            if offset == 0 {
                let isa = mem
                    .read_u64(object)
                    .ok()
                    .map(mask48)
                    .filter(|&p| p != 0)
                    .or_else(|| {
                        g.objc
                            .object_class(object)
                            .and_then(|cls| g.objc.class_handle(cls))
                    });
                return StubOutcome::Return(isa.unwrap_or(0));
            }
            let Some(value) = slot(mem, object, offset).and_then(|slot| mem.read_u64(slot).ok())
            else {
                return fail("invalid get-property ivar", a.call_site);
            };
            if atomic as u8 == 0 || value == 0 {
                return StubOutcome::Return(value);
            }

            // Preserve the usual autoreleased result convention for a guest
            // with custom ownership hooks. Most bridge values are session-owned.
            let retain = guest_method(&mut g, mem, value, "retain");
            let autorelease = guest_method(&mut g, mem, value, "autorelease");
            drop(g);
            match (retain, autorelease) {
                (None, None) => StubOutcome::Return(value),
                (Some(retain), Some(autorelease)) => {
                    StubOutcome::GuestCallback(GuestCallback::new(
                        retain.imp,
                        [value, retain.selector, 0, 0, 0, 0, 0, 0],
                        move |result, _| {
                            if result.x[0] == 0 {
                                GuestCallbackResult::Return(0)
                            } else {
                                GuestCallbackResult::Call(GuestCallback::new(
                                    autorelease.imp,
                                    [result.x[0], autorelease.selector, 0, 0, 0, 0, 0, 0],
                                    |result, _| GuestCallbackResult::Return(result.x[0]),
                                ))
                            }
                        },
                    ))
                }
                _ => fail("incomplete guest retain/autorelease hooks", a.call_site),
            }
        }),
    );
}

#[cfg(test)]
mod tests {
    use crate::{install_framework_stubs, FrameworkState, GuestMemory, StubOutcome, StubRegistry};
    use std::sync::{Arc, Mutex};
    use wineglass_runtime::{CpuState, Machine, ResolvedImport};

    const SET: &str = "_objc_setProperty_atomic_copy";
    const GET: &str = "_objc_getProperty";
    const OWNER: u64 = 0x1100;
    const OFFSET: u64 = 8;
    const SLOT: u64 = OWNER + OFFSET;

    fn fixture() -> (Arc<Mutex<FrameworkState>>, StubRegistry, GuestMemory) {
        let s = Arc::new(Mutex::new(FrameworkState::new()));
        let mut r = StubRegistry::with_builtins();
        install_framework_stubs(&mut r, s.clone());
        let mut m = GuestMemory::new();
        m.map_region(0x1000, 0x1000);
        (s, r, m)
    }

    fn call(
        r: &mut StubRegistry,
        m: &mut GuestMemory,
        symbol: &str,
        a: [u64; 4],
    ) -> Option<StubOutcome> {
        r.dispatch(symbol, [a[0], a[1], a[2], a[3], 0, 0, 0, 0], 0, 0, 0, m)
    }

    #[test]
    fn objc_copy_dispatch_returns_global_block_identity_and_copies_actual_stack_capture() {
        let (s, mut r, mut m) = fixture();
        let (global, stack, gisa, sisa, invoke, desc, stackdesc, helper, dispose, send) = (
            0x1100, 0x1140, 0x1200, 0x1210, 0x1300, 0x1400, 0x1440, 0x1500, 0x1510, 0x1800,
        );
        let (copy, zone) = {
            let mut g = s.lock().unwrap();
            (
                g.objc.intern_selector("copy"),
                g.objc.intern_selector("copyWithZone:"),
            )
        };
        m.write_u64(global, gisa).unwrap();
        m.write_u32(global + 8, 0x50000000).unwrap();
        m.write_u64(global + 16, invoke).unwrap();
        m.write_u64(global + 24, desc).unwrap();
        m.write_u64(desc + 8, 32).unwrap();
        m.write_u64(stack, sisa).unwrap();
        m.write_u32(stack + 8, 0x42000000).unwrap();
        m.write_u64(stack + 16, invoke).unwrap();
        m.write_u64(stack + 24, stackdesc).unwrap();
        m.write_u64(stack + 32, 0xcafe).unwrap();
        m.write_u64(stackdesc + 8, 40).unwrap();
        m.write_u64(stackdesc + 16, helper).unwrap();
        m.write_u64(stackdesc + 24, dispose).unwrap();
        // Real copy helper writes a distinctive retained capture payload at +32.
        for (i, w) in [0xf9401022, 0x91000442, 0xf9001002, 0xd65f03c0]
            .into_iter()
            .enumerate()
        {
            m.write_u32(helper + i as u64 * 4, w).unwrap();
        }
        m.write_u32(invoke, 0xd65f03c0).unwrap();
        m.write_u32(dispose, 0xd65f03c0).unwrap();
        m.mark_image_executable(0x1300, 0x300);
        let resolved = vec![
            ResolvedImport {
                name: "_objc_msgSend".into(),
                library: None,
                stub_addr: send,
                known: true,
            },
            ResolvedImport {
                name: "__NSConcreteGlobalBlock".into(),
                library: None,
                stub_addr: gisa,
                known: true,
            },
            ResolvedImport {
                name: "__NSConcreteStackBlock".into(),
                library: None,
                stub_addr: sisa,
                known: true,
            },
        ];
        // The real loader installs the address-to-import-name bindings in
        // the registry separately from the Machine's executable stub map.
        r.set_resolved_imports(&resolved);
        let mut machine = Machine::new(CpuState::new(send, 0x1f00), m, r, resolved);
        assert_eq!(
            machine.call_guest_callback(send, &[global, copy], &[], 256),
            Ok(i64::try_from(global).unwrap())
        );
        assert_eq!(
            machine.call_guest_callback(send, &[global, zone, 0], &[], 256),
            Ok(i64::try_from(global).unwrap())
        );
        let copied = u64::try_from(
            machine
                .call_guest_callback(send, &[stack, copy], &[], 256)
                .unwrap(),
        )
        .unwrap();
        assert_ne!(copied, stack);
        assert_eq!(machine.memory.read_u64(copied + 32).unwrap(), 0xcaff);
        machine.memory.write_u64(stack + 32, 0).unwrap();
        assert_eq!(machine.memory.read_u64(copied + 32).unwrap(), 0xcaff);
        assert_eq!(
            machine.call_guest_callback(send, &[copied, zone, 0], &[], 256),
            Ok(i64::try_from(copied).unwrap())
        );
        assert!(s
            .lock()
            .unwrap()
            .block_copies
            .lock()
            .unwrap()
            .contains(&copied));
    }

    #[test]
    fn atomic_copy_property_snapshots_mutable_foundation_input_and_gets_original_copy() {
        let (s, mut r, mut m) = fixture();
        let src = {
            let mut s = s.lock().unwrap();
            let id = s.objc.alloc_object("NSMutableString");
            s.strings.insert(id, "before".into());
            id
        };
        assert_eq!(
            call(&mut r, &mut m, SET, [OWNER, 0xcafe, src, OFFSET]),
            Some(StubOutcome::Return(0))
        );
        let copy = m.read_u64(SLOT).unwrap();
        assert_ne!(copy, 0);
        assert_ne!(copy, src);
        {
            let mut s = s.lock().unwrap();
            s.strings.insert(src, "after".into());
            assert_eq!(s.objc.object_class(copy), Some("NSString"));
            assert_eq!(s.strings[&copy], "before");
        }
        assert_eq!(
            call(&mut r, &mut m, GET, [OWNER, 0xcafe, OFFSET, 1]),
            Some(StubOutcome::Return(copy))
        );
    }

    #[test]
    fn atomic_copy_property_calls_real_arm_copy_and_releases_old_after_the_swap() {
        let (s, r, mut m) = fixture();
        let source = 0x1200;
        let old = 0x1300;
        let new = 0x1400;
        let copy_imp = 0x1500;
        let release_imp = 0x1540;
        let setter = 0x1800;
        {
            let mut s = s.lock().unwrap();
            let class = s
                .objc
                .register_class("GuestManualCopying", Some("NSObject"), vec![]);
            let copy_sel = s.objc.intern_selector("copyWithZone:");
            let release_sel = s.objc.intern_selector("release");
            assert!(s.objc.add_method(class, copy_sel, copy_imp));
            assert!(s.objc.add_method(class, release_sel, release_imp));
            for id in [source, old, new] {
                s.objc.alloc_object_at(id, "GuestManualCopying");
            }
        }
        m.write_u64(SLOT, old).unwrap();
        m.write_u64(source + 8, new).unwrap();
        m.write_u64(source + 16, u64::MAX).unwrap();
        m.write_u64(old + 8, OWNER).unwrap();
        // Copy records the NSZone argument then returns its owned object.
        for (i, w) in [0xf900_0802, 0xf940_0400, 0xd65f_03c0]
            .into_iter()
            .enumerate()
        {
            m.write_u32(copy_imp + 4 * i as u64, w).unwrap();
        }
        // Release records the current property's value so it must run after
        // x0's replacement was already published, not before.
        for (i, w) in [0xf940_0401, 0xf940_0422, 0xf900_0802, 0xd65f_03c0]
            .into_iter()
            .enumerate()
        {
            m.write_u32(release_imp + 4 * i as u64, w).unwrap();
        }
        let mut g = Machine::new(
            CpuState::new(setter, 0x1f00),
            m,
            r,
            vec![ResolvedImport {
                name: SET.into(),
                library: None,
                stub_addr: setter,
                known: true,
            }],
        );
        assert_eq!(
            g.call_guest_callback(setter, &[OWNER, 0xcafe, source, OFFSET], &[], 256),
            Ok(0)
        );
        assert_eq!(g.memory.read_u64(SLOT).unwrap(), new);
        assert_eq!(
            g.memory.read_u64(source + 16).unwrap(),
            0,
            "copy received a null zone"
        );
        assert_eq!(
            g.memory.read_u64(old + 16).unwrap(),
            new,
            "old released after publish"
        );
    }

    #[test]
    fn atomic_copy_property_does_not_store_uncopyable_values_or_write_invalid_ivars() {
        let (s, mut r, mut m) = fixture();
        let uncopyable = s.lock().unwrap().objc.alloc_object("NSObject");
        m.write_u64(SLOT, 0xdead_beef).unwrap();
        assert_eq!(
            call(&mut r, &mut m, SET, [OWNER, 0, uncopyable, OFFSET]),
            Some(StubOutcome::Exit(134))
        );
        for offset in [0, 1, i64::MAX as u64, u64::MAX] {
            assert_eq!(
                call(&mut r, &mut m, SET, [OWNER, 0, 0, offset]),
                Some(StubOutcome::Exit(134))
            );
        }
        assert_eq!(m.read_u64(SLOT).unwrap(), 0xdead_beef);
        assert_eq!(
            call(&mut r, &mut m, SET, [OWNER, 0, 0, OFFSET]),
            Some(StubOutcome::Return(0))
        );
        assert_eq!(m.read_u64(SLOT).unwrap(), 0);
    }
}

#[test]
fn stack_block_copy_preserves_capture_and_validates_descriptor() {
    let mut m = GuestMemory::new();
    m.map_region(0x1000, 0x1000);
    let block = 0x1100;
    let desc = 0x1200;
    let isa = 0x1300;
    let helper = 0x1400;
    let names = HashMap::from([(isa, "__NSConcreteStackBlock".into())]);
    let copies = BlockCopies::default();
    m.write_u64(block, isa).unwrap();
    m.write_u32(block + 8, BLOCK_HAS_COPY_DISPOSE).unwrap();
    m.write_u64(block + 16, 0x1500).unwrap();
    m.write_u64(block + 24, desc).unwrap();
    m.write_u64(block + 32, 0xcafe).unwrap();
    m.write_u64(desc + 8, 40).unwrap();
    m.write_u64(desc + 16, helper).unwrap();
    m.write_u64(desc + 24, 0x1410).unwrap();
    let copy = copy_block(&mut m, &names, &copies, block).unwrap().unwrap();
    assert_ne!(copy.object, block);
    assert_eq!(copy.helper, Some(helper));
    m.write_u64(block + 32, 0).unwrap();
    assert_eq!(m.read_u64(copy.object + 32).unwrap(), 0xcafe);
    assert_eq!(
        copy_block(&mut m, &names, &copies, copy.object),
        Ok(Some(BlockCopy {
            object: copy.object,
            helper: None
        }))
    );
    m.write_u64(desc + 8, 0x100000).unwrap();
    assert!(copy_block(&mut m, &names, &copies, block).is_err());
}

#[test]
fn byref_copy_keeps_forwarding_and_mutable_payload_shared() {
    let mut m = GuestMemory::new();
    m.map_region(0x1000, 4096);
    let src = 0x1100;
    m.write_u64(src + 8, src).unwrap();
    m.write_u32(src + 16, 0).unwrap();
    m.write_u32(src + 20, 32).unwrap();
    m.write_u64(src + 24, 7).unwrap();
    let copies: BlockCopies = Default::default();
    let copy = copy_byref(&mut m, &copies, src).unwrap();
    assert_ne!(copy.object, src);
    assert_eq!(copy.helper, None);
    assert_eq!(m.read_u64(src + 8).unwrap(), copy.object);
    assert_eq!(m.read_u64(copy.object + 8).unwrap(), copy.object);
    m.write_u64(copy.object + 24, 12).unwrap();
    let next = copy_byref(&mut m, &copies, src).unwrap();
    assert_eq!(next.object, copy.object);
    assert_eq!(m.read_u64(next.object + 24).unwrap(), 12);
}
