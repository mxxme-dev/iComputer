//! Read compiler-emitted Objective-C protocol metadata from indexed guest
//! classes. Only the documented absolute objc2 class_ro/protocol list ABI
//! is supported here; no assumed system protocol or service conformance.
use super::{
    guest_objc_class_name, mask48, stub_handler, FrameworkState, GuestMemory, StubOutcome,
    StubRegistry,
};
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};

const MAX_LIST: usize = 1024;
const MAX_PROTOCOLS: usize = 4096;
const MAX_CLASSES: usize = 64;
type Names = HashMap<u64, String>;

fn word(mem: &GuestMemory, base: u64, off: u64) -> Option<u64> {
    mem.read_u64(base.checked_add(off)?).ok().map(mask48)
}
fn protocol_name(mem: &GuestMemory, names: &Names, ptr: u64) -> Option<String> {
    let ptr = mask48(ptr);
    if ptr == 0 || ptr & 7 != 0 {
        return None;
    }
    // A loader-bound protocol data import has a verified symbol name, but
    // no readable inherited protocol list in this emulator.
    if let Some(name) = names
        .get(&ptr)
        .and_then(|s| s.trim_start_matches('_').strip_prefix("OBJC_PROTOCOL_$_"))
    {
        return (!name.is_empty() && name.len() < 256).then(|| name.to_owned());
    }
    // objc4 protocol_t has size and flags after eight pointer words. Static
    // Clang records have a null ISA until objc runtime registration; allow
    // null or the actual imported Protocol class, never arbitrary object ISA.
    let size = u64::from(mem.read_u32(ptr.checked_add(64)?).ok()?);
    if !(72..=128).contains(&size) || size & 7 != 0 || !mem.is_mapped(ptr, size) {
        return None;
    }
    let isa = word(mem, ptr, 0)?;
    if isa != 0
        && !names.get(&isa).is_some_and(|s| {
            matches!(
                s.trim_start_matches('_'),
                "OBJC_CLASS_$_Protocol" | "OBJC_CLASS_$___IncompleteProtocol"
            )
        })
    {
        return None;
    }
    let s = mem.read_cstring(word(mem, ptr, 8)?, 256).ok()?;
    (!s.is_empty() && s.len() < 256 && s.bytes().all(|b| b.is_ascii_graphic())).then_some(s)
}
fn protocol_list(mem: &GuestMemory, list: u64) -> Option<Vec<u64>> {
    if list == 0 {
        return Some(Vec::new());
    }
    if list & 7 != 0 {
        return None;
    }
    let len = usize::try_from(mem.read_u64(list).ok()?).ok()?;
    if len > MAX_LIST || !mem.is_mapped(list, 8 + 8 * len as u64) {
        return None;
    }
    (0..len)
        .map(|i| word(mem, list, 8 + 8 * i as u64).filter(|p| *p != 0))
        .collect()
}
fn any_protocol(
    mem: &GuestMemory,
    names: &Names,
    mut pending: Vec<u64>,
    target: &str,
) -> Option<bool> {
    let mut seen = HashSet::new();
    let mut incomplete = false;
    while let Some(p) = pending.pop() {
        if !seen.insert(p) {
            continue;
        }
        if seen.len() > MAX_PROTOCOLS {
            return None;
        }
        let Some(name) = protocol_name(mem, names, p) else {
            incomplete = true;
            continue;
        };
        // objc4 canonicalizes protocol duplicates by mangled name, not
        // pointer. E.g. one image can contain two FIRLibrary descriptors.
        if name == target {
            return Some(true);
        }
        if names.contains_key(&p) {
            incomplete = true; // imported protocol inheritance is unavailable
            continue;
        }
        if let Some(children) = word(mem, p, 16).and_then(|l| protocol_list(mem, l)) {
            if pending.len().saturating_add(children.len()) > MAX_PROTOCOLS {
                return None;
            }
            pending.extend(children);
        } else {
            incomplete = true;
        }
    }
    if incomplete {
        None
    } else {
        Some(false)
    }
}
fn class_ptr(g: &FrameworkState, mem: &GuestMemory, receiver: u64) -> Option<u64> {
    let (ptr, is_meta) = g.indexed_class_target(mem, receiver)?;
    if is_meta {
        return None;
    }
    let (name, ro) = guest_objc_class_name(mem, ptr);
    (ro != 0 && g.guest_classes.get(&name) == Some(&ptr)).then_some(ptr)
}
fn search_class(
    g: &FrameworkState,
    mem: &GuestMemory,
    names: &Names,
    mut class: u64,
    proto: u64,
    inherited: bool,
) -> Option<bool> {
    let target = protocol_name(mem, names, proto)?;
    let mut seen = HashSet::new();
    let mut incomplete = false;
    for _ in 0..MAX_CLASSES {
        if !seen.insert(class) {
            return None;
        }
        let (name, ro) = guest_objc_class_name(mem, class);
        if ro == 0 || g.guest_classes.get(&name) != Some(&class) {
            return None;
        }
        match word(mem, ro, 40)
            .and_then(|p| protocol_list(mem, p))
            .and_then(|list| any_protocol(mem, names, list, &target))
        {
            Some(true) => return Some(true),
            Some(false) => {}
            None => incomplete = true,
        }
        if !inherited {
            return (!incomplete).then_some(false);
        }
        let parent = word(mem, class, 8)?;
        if parent == 0 {
            return (!incomplete).then_some(false);
        }
        if !g.guest_classes.values().any(|&p| p == parent) {
            // Parent is a system import; its protocol lists are unavailable.
            // We cannot certify a negative answer through unmodeled parents.
            return None;
        }
        class = parent;
    }
    None
}
pub(super) fn class_message(
    g: &FrameworkState,
    mem: &GuestMemory,
    names: &Names,
    receiver: u64,
    proto: u64,
) -> Option<StubOutcome> {
    let class = class_ptr(g, mem, receiver)?;
    if proto == 0 {
        return Some(StubOutcome::Return(0));
    }
    Some(match search_class(g, mem, names, class, proto, true) {
        Some(conforms) => StubOutcome::Return(u64::from(conforms)),
        None => StubOutcome::MissingMessage,
    })
}
pub(super) fn instance_message(
    g: &FrameworkState,
    mem: &GuestMemory,
    names: &Names,
    receiver: u64,
    proto: u64,
) -> Option<StubOutcome> {
    let name = g.objc.object_class(receiver)?;
    let class = *g.guest_classes.get(name)?;
    class_message(g, mem, names, class, proto)
}
// Only protocols represented by loader imports or registered guest class
// lists can be recovered by name. Standalone, unindexed protocol_t records
// are intentionally not invented or discovered by scanning arbitrary memory.
fn protocol_from_name(
    g: &FrameworkState,
    mem: &GuestMemory,
    names: &Names,
    target: &str,
) -> Option<u64> {
    if target.is_empty() || target.len() >= 256 || !target.bytes().all(|b| b.is_ascii_graphic()) {
        return None;
    }
    let imported = names
        .keys()
        .copied()
        .filter(|p| {
            names
                .get(p)
                .is_some_and(|s| s.trim_start_matches('_').starts_with("OBJC_PROTOCOL_$_"))
                && protocol_name(mem, names, *p).as_deref() == Some(target)
        })
        .min();
    if imported.is_some() {
        return imported;
    }
    let mut pending = Vec::new();
    for (&class, name) in g.guest_classes.iter().map(|(name, class)| (class, name)) {
        let (actual_name, ro) = guest_objc_class_name(mem, class);
        if ro == 0 || &actual_name != name {
            continue;
        }
        if let Some(list) = word(mem, ro, 40).and_then(|b| protocol_list(mem, b)) {
            pending.extend(list);
            if pending.len() > MAX_PROTOCOLS * 4 {
                return None;
            }
        }
    }
    let mut seen = HashSet::new();
    let mut found = None;
    while let Some(p) = pending.pop() {
        if !seen.insert(p) {
            continue;
        }
        if seen.len() > MAX_PROTOCOLS {
            return None;
        }
        if let Some(name) = protocol_name(mem, names, p) {
            if name == target {
                found = Some(found.map_or(p, |old: u64| old.min(p)));
            }
            if !names.contains_key(&p) {
                if let Some(children) = word(mem, p, 16).and_then(|b| protocol_list(mem, b)) {
                    pending.extend(children);
                    if pending.len() > MAX_PROTOCOLS * 4 {
                        return None;
                    }
                }
            }
        }
    }
    found
}

pub(super) fn install(reg: &mut StubRegistry, state: Arc<Mutex<FrameworkState>>) {
    let st = state.clone();
    reg.register(
        "NSStringFromProtocol",
        stub_handler(move |a, mem, _| {
            let Some(name) = protocol_name(mem, &a.addr_names, a.args[0]) else {
                return StubOutcome::Return(0);
            };
            let mut g = st.lock().unwrap();
            StubOutcome::Return(g.ns_string(name))
        }),
    );
    let st = state.clone();
    reg.register(
        "protocol_getName",
        stub_handler(move |a, mem, _| {
            let Some(name) = protocol_name(mem, &a.addr_names, a.args[0]) else {
                return StubOutcome::Return(0);
            };
            let mut g = st.lock().unwrap();
            StubOutcome::Return(g.c_strings.get(&name, mem).unwrap_or(0))
        }),
    );
    let st = state.clone();
    reg.register(
        "NSProtocolFromString",
        stub_handler(move |a, mem, _| {
            let g = st.lock().unwrap();
            let name = g
                .get_string(a.args[0])
                .map(str::to_owned)
                .or_else(|| super::foundation_data::constant_cfstring(a, mem, a.args[0]));
            StubOutcome::Return(
                name.and_then(|name| protocol_from_name(&g, mem, &a.addr_names, &name))
                    .unwrap_or(0),
            )
        }),
    );
    // The C class_conformsToProtocol primitive examines one class's direct
    // protocol list; NSObject's method explicitly walks its superclasses.
    let active = state.clone();
    reg.register(
        "class_conformsToProtocol",
        stub_handler(move |a, mem, _| {
            let g = active.lock().unwrap();
            let conforms = class_ptr(&g, mem, a.args[0])
                .and_then(|c| search_class(&g, mem, &a.addr_names, c, a.args[1], false))
                == Some(true);
            StubOutcome::Return(u64::from(conforms))
        }),
    );
    reg.register(
        "protocol_conformsToProtocol",
        stub_handler(move |a, mem, _| {
            let conforms = protocol_name(mem, &a.addr_names, a.args[1]).and_then(|target| {
                any_protocol(mem, &a.addr_names, vec![mask48(a.args[0])], &target)
            }) == Some(true);
            StubOutcome::Return(u64::from(conforms))
        }),
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    fn proto(m: &mut GuestMemory, p: u64, n: u64, name: &[u8], parents: u64) {
        m.write_u64(p + 8, n).unwrap();
        m.write_u64(p + 16, parents).unwrap();
        m.write_u32(p + 64, 96).unwrap();
        m.write_bytes(n, name).unwrap();
    }
    fn class(m: &mut GuestMemory, c: u64, ro: u64, n: u64, name: &[u8], parent: u64, list: u64) {
        m.write_u64(c + 8, parent).unwrap();
        m.write_u64(c + 32, ro | 2).unwrap();
        m.write_u64(ro + 24, n).unwrap();
        m.write_u64(ro + 40, list).unwrap();
        m.write_bytes(n, name).unwrap();
    }
    #[test]
    fn foundation_protocol_name_roundtrip_uses_real_registered_protocols() {
        let mut m = GuestMemory::new();
        m.map_region(0x10000, 0x4000);
        let state = Arc::new(Mutex::new(FrameworkState::new()));
        let mut reg = StubRegistry::with_builtins();
        install(&mut reg, state.clone());
        proto(&mut m, 0x10100, 0x12000, b"FixtureProtocol\0", 0);
        proto(&mut m, 0x10200, 0x12020, b"UnindexedProtocol\0", 0);
        class(
            &mut m,
            0x10600,
            0x10800,
            0x12100,
            b"FixtureClass\0",
            0,
            0x11000,
        );
        m.write_u64(0x11000, 1).unwrap();
        m.write_u64(0x11008, 0x10100).unwrap();
        state
            .lock()
            .unwrap()
            .guest_classes
            .insert("FixtureClass".into(), 0x10600);
        let call = |reg: &mut StubRegistry, m: &mut GuestMemory, sym: &str, arg| {
            reg.dispatch(sym, [arg, 0, 0, 0, 0, 0, 0, 0], 0, 0, 0, m)
        };
        let Some(StubOutcome::Return(string)) =
            call(&mut reg, &mut m, "_NSStringFromProtocol", 0x10100)
        else {
            panic!("missing NSStringFromProtocol")
        };
        assert_eq!(
            state.lock().unwrap().get_string(string),
            Some("FixtureProtocol")
        );
        assert_eq!(
            call(&mut reg, &mut m, "_NSProtocolFromString", string),
            Some(StubOutcome::Return(0x10100))
        );
        assert_eq!(
            call(&mut reg, &mut m, "_NSStringFromProtocol", 0),
            Some(StubOutcome::Return(0))
        );
        assert_eq!(
            call(&mut reg, &mut m, "_NSStringFromProtocol", 0x10800),
            Some(StubOutcome::Return(0))
        );
        let unknown = state.lock().unwrap().ns_string("UnindexedProtocol".into());
        assert_eq!(
            call(&mut reg, &mut m, "_NSProtocolFromString", unknown),
            Some(StubOutcome::Return(0))
        );
    }

    #[test]
    fn actual_protocol_lists_duplicate_names_inheritance_and_no_false_yes() {
        let mut m = GuestMemory::new();
        m.map_region(0x10000, 0x4000);
        let mut g = FrameworkState::new();
        let names = HashMap::new();
        // P/Q followed by a second, distinct compiler record for P.
        proto(&mut m, 0x10100, 0x12000, b"P\0", 0);
        proto(&mut m, 0x10200, 0x12010, b"Q\0", 0x11000);
        proto(&mut m, 0x10300, 0x12020, b"P\0", 0);
        proto(&mut m, 0x10400, 0x12030, b"Unrelated\0", 0);
        m.write_u64(0x11000, 1).unwrap();
        m.write_u64(0x11008, 0x10100).unwrap();
        m.write_u64(0x11100, 1).unwrap();
        m.write_u64(0x11108, 0x10200).unwrap();
        class(
            &mut m,
            0x10600,
            0x10800,
            0x12100,
            b"BaseFixture\0",
            0,
            0x11100,
        );
        class(
            &mut m,
            0x10700,
            0x10900,
            0x12120,
            b"ChildFixture\0",
            0x10600,
            0,
        );
        g.guest_classes.insert("BaseFixture".into(), 0x10600);
        g.guest_classes.insert("ChildFixture".into(), 0x10700);
        assert_eq!(
            search_class(&g, &m, &names, 0x10600, 0x10300, false),
            Some(true)
        );
        assert_eq!(
            search_class(&g, &m, &names, 0x10700, 0x10300, false),
            Some(false)
        );
        assert_eq!(
            class_message(&g, &m, &names, 0x10700, 0x10300),
            Some(StubOutcome::Return(1))
        );
        assert_eq!(
            class_message(&g, &m, &names, 0x10700, 0x10400),
            Some(StubOutcome::Return(0))
        );
        let inst = g.objc.alloc_object("ChildFixture");
        assert_eq!(
            instance_message(&g, &m, &names, inst, 0x10300),
            Some(StubOutcome::Return(1))
        );
        assert_eq!(class_message(&g, &m, &names, 0x10800, 0x10300), None);
        m.write_u64(0x11000, MAX_LIST as u64 + 1).unwrap();
        assert_eq!(
            class_message(&g, &m, &names, 0x10700, 0x10400),
            Some(StubOutcome::MissingMessage)
        );
        // Cycle in inherited protocols must terminate; malformed target
        // cannot be treated as a conformance even if pointer matches.
        m.write_u64(0x11000, 1).unwrap();
        m.write_u64(0x11008, 0x10200).unwrap();
        assert_eq!(
            class_message(&g, &m, &names, 0x10700, 0x10400),
            Some(StubOutcome::Return(0))
        );
        m.write_u32(0x10300 + 64, 1).unwrap();
        assert_eq!(
            class_message(&g, &m, &names, 0x10700, 0x10300),
            Some(StubOutcome::MissingMessage)
        );
    }
}
