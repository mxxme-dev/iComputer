//! Bounded mutable Objective-C set for supported equality domains. Stores
//! original object references, not copied/recreated members. Guest classes
//! use canonical class identity; NSStrings use value equality; other object
//! classes with unmodeled equality fail explicitly.
use super::{
    foundation_data, guest_objc_class_name, mask48, FrameworkState, GuestMemory, StubOutcome,
};
use std::collections::HashSet;
use wineglass_runtime::stubs::StubArgs;
const MAX_COLLECTION: usize = 32768;
const MAX_TEXT: usize = 4096;

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
enum Key {
    String(String),
    Class(String, bool),
    Object(u64),
}
fn class_identity(
    g: &FrameworkState,
    mem: &GuestMemory,
    a: &StubArgs,
    obj: u64,
) -> Option<(String, bool)> {
    if let Some((ptr, meta)) = g.indexed_class_target(mem, obj) {
        let (name, ro) = guest_objc_class_name(mem, ptr);
        if ro == 0
            || g.guest_classes.get(&name) != Some(&ptr)
            || g.indexed_guest_method_imp(mem, &name, "isEqual:", true)
                .is_some()
        {
            return None;
        }
        return Some((name, meta));
    }
    if let Some(name) = g.objc.class_name_for_handle(obj) {
        if g.indexed_guest_method_imp(mem, name, "isEqual:", true)
            .is_none()
        {
            return Some((name.to_owned(), false));
        }
        return None;
    }
    let symbol = a.addr_names.get(&mask48(obj))?.trim_start_matches('_');
    let (name, is_meta) = if let Some(name) = symbol.strip_prefix("OBJC_CLASS_$_") {
        (name, false)
    } else {
        (symbol.strip_prefix("OBJC_METACLASS_$_")?, true)
    };
    if name.is_empty()
        || g.indexed_guest_method_imp(mem, name, "isEqual:", true)
            .is_some()
    {
        return None;
    }
    Some((name.to_owned(), is_meta))
}
fn key(g: &FrameworkState, mem: &GuestMemory, a: &StubArgs, obj: u64) -> Option<Key> {
    if obj == 0 {
        return None;
    }
    if let Some(s) = g.get_string(obj).map(str::to_owned).or_else(|| {
        let len = mem.read_u64(obj.checked_add(24)?).ok()?;
        if len > MAX_TEXT as u64 {
            return None;
        }
        foundation_data::constant_cfstring(a, mem, obj)
    }) {
        return (s.len() <= MAX_TEXT).then_some(Key::String(s));
    }
    if let Some((name, meta)) = class_identity(g, mem, a, obj) {
        return Some(Key::Class(name, meta));
    }
    // NSObject's default -isEqual: is identity, not a guessed value hash.
    // Do not infer this for objects with potentially overridden equality.
    (g.objc.object_class(obj) == Some("NSObject") && !g.guest_classes.contains_key("NSObject"))
        .then_some(Key::Object(obj))
}
fn missing(g: &mut FrameworkState, sel: &str, a: &StubArgs) -> StubOutcome {
    g.missing_message("-NSMutableSet".into(), sel, a.call_site)
}
fn keys(
    g: &FrameworkState,
    mem: &GuestMemory,
    a: &StubArgs,
    items: &[u64],
) -> Option<HashSet<Key>> {
    items.iter().map(|&id| key(g, mem, a, id)).collect()
}
fn cache_string(g: &mut FrameworkState, id: u64, k: Key) {
    // Existing StoreKit/JSON helpers read the original string IDs through
    // this cache. Caching a verified CF constant is not a replacement object.
    if let Key::String(s) = k {
        g.strings.entry(id).or_insert(s);
    }
}
pub(super) fn class_message(
    g: &mut FrameworkState,
    cls: &str,
    sel: &str,
    a: &StubArgs,
) -> Option<StubOutcome> {
    if cls != "NSMutableSet" {
        return None;
    }
    match sel {
        "set" | "setWithCapacity:" => {
            if sel == "setWithCapacity:" && a.args[2] > MAX_COLLECTION as u64 {
                return Some(StubOutcome::Return(0));
            }
            let r = g.objc.alloc_object(cls);
            g.arrays.insert(r, vec![]);
            Some(StubOutcome::Return(r))
        }
        _ => None,
    }
}
pub(super) fn message(
    g: &mut FrameworkState,
    r: u64,
    sel: &str,
    a: &StubArgs,
    mem: &GuestMemory,
) -> Option<StubOutcome> {
    if g.objc.object_class(r) != Some("NSMutableSet") {
        return None;
    }
    if matches!(sel, "init" | "initWithCapacity:") {
        if sel == "initWithCapacity:" && a.args[2] > MAX_COLLECTION as u64 {
            return Some(StubOutcome::Return(0));
        }
        g.arrays.entry(r).or_default();
        return Some(StubOutcome::Return(r));
    }
    // Legacy string-set representation in Foundation JSON is still handled
    // by that adapter. Newly allocated/initialized sets use real references.
    if !g.arrays.contains_key(&r) {
        return None;
    }
    let result = match sel {
        "count" => StubOutcome::Return(g.arrays[&r].len() as u64),
        "anyObject" => StubOutcome::Return(g.arrays[&r].first().copied().unwrap_or(0)),
        "allObjects" => {
            let elements = g.arrays[&r].clone();
            let arr = g.objc.alloc_object("NSArray");
            g.arrays.insert(arr, elements);
            StubOutcome::Return(arr)
        }
        "removeAllObjects" => {
            g.arrays.get_mut(&r)?.clear();
            StubOutcome::Return(0)
        }
        "containsObject:" | "addObject:" | "removeObject:" => {
            let obj = a.args[2];
            if obj == 0 && sel == "containsObject:" {
                return Some(StubOutcome::Return(0));
            }
            let Some(k) = key(g, mem, a, obj) else {
                return Some(missing(g, sel, a));
            };
            let found = (|| {
                for (i, &other) in g.arrays[&r].iter().enumerate() {
                    let other_key = key(g, mem, a, other)?;
                    if other_key == k {
                        return Some(Some(i));
                    }
                }
                Some(None)
            })();
            let Some(found) = found else {
                return Some(missing(g, sel, a));
            };
            if sel == "containsObject:" {
                return Some(StubOutcome::Return(found.is_some() as u64));
            }
            if sel == "removeObject:" {
                if let Some(i) = found {
                    g.arrays.get_mut(&r)?.remove(i);
                }
            } else if found.is_none() {
                if g.arrays[&r].len() >= MAX_COLLECTION {
                    return Some(missing(g, sel, a));
                }
                cache_string(g, obj, k);
                g.arrays.get_mut(&r)?.push(obj);
            }
            StubOutcome::Return(0)
        }
        "unionSet:" | "minusSet:" => {
            let other = a.args[2];
            if !matches!(g.objc.object_class(other), Some("NSSet" | "NSMutableSet")) {
                return Some(missing(g, sel, a));
            }
            let Some(other) = g.arrays.get(&other).cloned() else {
                return Some(missing(g, sel, a));
            };
            let own = g.arrays[&r].clone();
            let Some(mut own_keys) = keys(g, mem, a, &own) else {
                return Some(missing(g, sel, a));
            };
            let Some(other_keys) = keys(g, mem, a, &other) else {
                return Some(missing(g, sel, a));
            };
            if sel == "minusSet:" {
                let mut retained = Vec::new();
                for id in own {
                    let Some(k) = key(g, mem, a, id) else {
                        return Some(missing(g, sel, a));
                    };
                    if !other_keys.contains(&k) {
                        retained.push(id);
                    }
                }
                g.arrays.insert(r, retained);
            } else {
                let mut merged = own;
                let mut cache = Vec::new();
                for id in other {
                    let Some(k) = key(g, mem, a, id) else {
                        return Some(missing(g, sel, a));
                    };
                    if own_keys.insert(k.clone()) {
                        merged.push(id);
                        cache.push((id, k));
                    }
                    if merged.len() > MAX_COLLECTION {
                        return Some(missing(g, sel, a));
                    }
                }
                for (id, k) in cache {
                    cache_string(g, id, k);
                }
                g.arrays.insert(r, merged);
            }
            StubOutcome::Return(0)
        }
        _ => return None,
    };
    Some(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{collections::HashMap, sync::Arc};
    #[test]
    fn initialized_set_deduplicates_strings_and_actual_class_identity() {
        let mut g = FrameworkState::new();
        let mut m = GuestMemory::new();
        m.map_region(0x10000, 0x1000);
        let class = 0x10100;
        let ro = 0x10200;
        m.write_u64(class + 32, ro | 2).unwrap();
        m.write_u64(ro + 24, 0x10300).unwrap();
        m.write_bytes(0x10300, b"SetFixtureClass\0").unwrap();
        g.guest_classes.insert("SetFixtureClass".into(), class);
        let handle = g
            .objc
            .register_class("SetFixtureClass", Some("NSObject"), vec![]);
        let r = g.objc.alloc_object("NSMutableSet");
        let s1 = g.ns_string("same".into());
        let s2 = g.ns_string("same".into());
        let mut a = StubArgs {
            name: "objc_msgSend",
            args: [r, 0, 0, 0, 0, 0, 0, 0],
            fp: [0; 8],
            call_site: 0,
            guest_pc: 0,
            on_main_thread: true,
            sp: 0,
            all_regs: [0; 31],
            addr_names: Arc::new(HashMap::new()),
        };
        assert_eq!(
            message(&mut g, r, "init", &a, &m),
            Some(StubOutcome::Return(r))
        );
        for value in [s1, s2, class, handle, s1] {
            a.args[2] = value;
            assert_eq!(
                message(&mut g, r, "addObject:", &a, &m),
                Some(StubOutcome::Return(0))
            );
        }
        assert_eq!(g.arrays[&r], vec![s1, class]);
        assert_eq!(
            message(&mut g, r, "count", &a, &m),
            Some(StubOutcome::Return(2))
        );
        a.args[2] = handle;
        assert_eq!(
            message(&mut g, r, "containsObject:", &a, &m),
            Some(StubOutcome::Return(1))
        );
        assert_eq!(
            message(&mut g, r, "removeObject:", &a, &m),
            Some(StubOutcome::Return(0))
        );
        let unstored = g.objc.alloc_object("NSURL");
        a.args[2] = unstored;
        assert_eq!(
            message(&mut g, r, "addObject:", &a, &m),
            Some(StubOutcome::MissingMessage)
        );
        assert_eq!(g.arrays[&r], vec![s1]);
        let Some(StubOutcome::Return(arr)) = message(&mut g, r, "allObjects", &a, &m) else {
            panic!("set contents")
        };
        assert_eq!(g.arrays[&arr], vec![s1]);
    }
}
