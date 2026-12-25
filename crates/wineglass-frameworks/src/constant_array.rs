//! Clang's 64-bit Objective-C immutable array literal ABI: ISA, count,
//! pointer to the original object references. Recognize only the actual
//! loader-bound NSConstantArray class, and never synthesize missing items.
use super::{foundation_data, FrameworkState, GuestMemory};
use wineglass_runtime::stubs::StubArgs;

const CLASS: &str = "NSConstantArray";
const MAX_ENTRIES: usize = 4096;
fn string(g: &FrameworkState, a: &StubArgs, m: &GuestMemory, id: u64) -> Option<String> {
    g.get_string(id)
        .map(str::to_owned)
        .or_else(|| foundation_data::constant_cfstring(a, m, id))
}
fn object(g: &FrameworkState, a: &StubArgs, m: &GuestMemory, id: u64) -> bool {
    if id == 0 {
        return false;
    }
    if g.objc.object_class(id).is_some()
        || g.objc.class_name_for_handle(id).is_some()
        || string(g, a, m, id).is_some()
    {
        return true;
    }
    // Recognize an actual mapped instance whose ISA resolves to a known class,
    // not arbitrary mapped bytes or an unresolved imported data symbol.
    if id & 7 != 0 {
        return false;
    }
    m.read_u64(id).ok().map(super::mask48).is_some_and(|isa| {
        g.objc.class_name_for_handle(isa).is_some()
            || g.class_metadata.contains_key(&isa)
            || a.addr_names
                .get(&isa)
                .is_some_and(|s| s.trim_start_matches('_').starts_with("OBJC_CLASS_$_"))
    })
}
pub(super) fn materialize(
    g: &mut FrameworkState,
    a: &StubArgs,
    m: &GuestMemory,
    receiver: u64,
) -> Option<bool> {
    if let Some(cls) = g.objc.object_class(receiver) {
        if cls != CLASS {
            return None;
        }
        if g.arrays.contains_key(&receiver) {
            return Some(true);
        }
    }
    let isa = super::mask48(m.read_u64(receiver).ok()?);
    if a.addr_names.get(&isa)?.trim_start_matches('_') != "OBJC_CLASS_$_NSConstantArray" {
        return None;
    }
    let decode = || {
        if receiver & 7 != 0 {
            return None;
        }
        let count = usize::try_from(m.read_u64(receiver.checked_add(8)?).ok()?).ok()?;
        if count > MAX_ENTRIES {
            return None;
        }
        let items = super::mask48(m.read_u64(receiver.checked_add(16)?).ok()?);
        if count == 0 {
            return Some(Vec::new());
        }
        if items == 0 || items & 7 != 0 {
            return None;
        }
        let bytes = m.read_contiguous_bytes(items, count.checked_mul(8)?).ok()?;
        let ids = bytes
            .chunks_exact(8)
            .map(|p| super::mask48(u64::from_le_bytes(p.try_into().unwrap())))
            .collect::<Vec<_>>();
        ids.iter().all(|&id| object(g, a, m, id)).then_some(ids)
    };
    let Some(items) = decode() else {
        return Some(false);
    };
    g.objc.register_class(CLASS, Some("NSArray"), Vec::new());
    g.objc.alloc_object_at(receiver, CLASS);
    g.arrays.insert(receiver, items);
    Some(true)
}
/// Object identity and actual modeled NSString equality; other equality
/// methods are not emulated by guessing. If there is no definite match and
/// an unknown comparison was required, report unsupported.
pub(super) fn contains(
    g: &FrameworkState,
    a: &StubArgs,
    m: &GuestMemory,
    receiver: u64,
    needle: u64,
) -> Option<bool> {
    let items = g.arrays.get(&receiver)?;
    if needle == 0 {
        return Some(false);
    }
    if items.contains(&needle) {
        return Some(true);
    }
    let target = string(g, a, m, needle);
    let mut unknown = false;
    for &item in items {
        match (string(g, a, m, item), target.as_ref()) {
            (Some(lhs), Some(rhs)) if &lhs == rhs => return Some(true),
            (Some(_), Some(_)) => {}
            _ => unknown = true,
        }
    }
    if unknown {
        None
    } else {
        Some(false)
    }
}

// NSString componentsSeparatedByString: follows nonoverlapping literal
// sequence matching (CFStringCreateArrayBySeparatingStrings, flags 0).
// The modeled strings are valid Unicode; matching valid UTF-8 substrings
// is equivalent to matching their UTF-16 code-unit sequences, including
// supplementary characters, without slicing through surrogate pairs.
pub(super) fn components(
    g: &mut FrameworkState,
    a: &StubArgs,
    m: &GuestMemory,
    receiver: u64,
    separator: u64,
) -> Option<u64> {
    let source = string(g, a, m, receiver)?;
    let separator = string(g, a, m, separator)?;
    let parts = if separator.is_empty() {
        // CFStringFind with a zero-length needle finds nothing.
        vec![source.as_str()]
    } else {
        source
            .split(separator.as_str())
            .take(MAX_ENTRIES + 1)
            .collect::<Vec<_>>()
    };
    if parts.len() > MAX_ENTRIES {
        return None;
    }
    let ids = parts
        .into_iter()
        .map(|s| g.ns_string(s.to_owned()))
        .collect();
    let array = g.objc.alloc_object("NSArray");
    g.arrays.insert(array, ids);
    Some(array)
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::{install_framework_stubs, StubOutcome, StubRegistry};
    use std::sync::{Arc, Mutex};
    use wineglass_runtime::ResolvedImport;
    #[test]
    fn string_components_preserve_empty_and_unicode_and_real_collections() {
        let state = Arc::new(Mutex::new(FrameworkState::new()));
        let mut reg = StubRegistry::with_builtins();
        install_framework_stubs(&mut reg, state.clone());
        reg.set_resolved_imports(&[ResolvedImport {
            name: "___CFConstantStringClassReference".into(),
            library: None,
            stub_addr: 0x7010,
            known: true,
        }]);
        let mut m = GuestMemory::new();
        m.map_region(0x1000, 0x1000);
        // Actual static CFString ":" and literal source "1:123:ios:a1".
        for (obj, data, bytes) in [
            (0x1100, 0x1300, b":".as_slice()),
            (0x1120, 0x1320, b"1:123:ios:a1".as_slice()),
            (0x1140, 0x1340, b"1".as_slice()),
        ] {
            for (i, w) in [0x7010, 0x7c8, data, bytes.len() as u64]
                .into_iter()
                .enumerate()
            {
                m.write_u64(obj + i as u64 * 8, w).unwrap();
            }
            m.write_bytes(data, bytes).unwrap();
        }
        let (unicode, separator, empty, plain, one, lower, combining) = {
            let mut g = state.lock().unwrap();
            (
                g.ns_string("😀::x::😀::".into()),
                g.ns_string("::".into()),
                g.ns_string("".into()),
                g.ns_string("plain".into()),
                g.ns_string("1".into()),
                g.ns_string("ö".into()),
                g.ns_string("o\u{308}".into()),
            )
        };
        let mut send = |receiver, selector: &str, arg| {
            let sel = state.lock().unwrap().objc.intern_selector(selector);
            reg.dispatch(
                "objc_msgSend",
                [receiver, sel, arg, 0, 0, 0, 0, 0],
                0,
                0,
                0,
                &mut m,
            )
            .unwrap()
        };
        let StubOutcome::Return(array) = send(0x1120, "componentsSeparatedByString:", 0x1100)
        else {
            panic!("split")
        };
        assert_eq!(send(array, "count", 0), StubOutcome::Return(4));
        let StubOutcome::Return(last) = send(array, "objectAtIndex:", 3) else {
            panic!("index")
        };
        assert_eq!(state.lock().unwrap().get_string(last), Some("a1"));
        let StubOutcome::Return(array) = send(unicode, "componentsSeparatedByString:", separator)
        else {
            panic!("split")
        };
        let values = {
            let g = state.lock().unwrap();
            g.arrays[&array]
                .iter()
                .map(|&id| g.get_string(id).unwrap().to_owned())
                .collect::<Vec<_>>()
        };
        assert_eq!(values, ["😀", "x", "😀", ""]);
        let StubOutcome::Return(array) = send(plain, "componentsSeparatedByString:", empty) else {
            panic!("split empty")
        };
        assert_eq!(send(array, "count", 0), StubOutcome::Return(1));
        assert_eq!(send(one, "isEqual:", 0x1140), StubOutcome::Return(1));
        assert_eq!(send(0x1140, "isEqual:", one), StubOutcome::Return(1));
        assert_eq!(send(lower, "isEqual:", combining), StubOutcome::Return(0)); // NSString literal equality
        assert_eq!(
            send(plain, "componentsSeparatedByString:", 0),
            StubOutcome::MissingMessage
        );
    }
    #[test]
    fn constant_array_decodes_real_references_and_string_value_equality() {
        let state = Arc::new(Mutex::new(FrameworkState::new()));
        let mut reg = StubRegistry::with_builtins();
        install_framework_stubs(&mut reg, state.clone());
        reg.set_resolved_imports(&[
            ResolvedImport {
                name: "_OBJC_CLASS_$_NSConstantArray".into(),
                library: None,
                stub_addr: 0x7000,
                known: true,
            },
            ResolvedImport {
                name: "___CFConstantStringClassReference".into(),
                library: None,
                stub_addr: 0x7010,
                known: true,
            },
        ]);
        let mut m = GuestMemory::new();
        m.map_region(0x1000, 0x1000);
        for (addr, isa, count, items) in [
            (0x1100, 0x7000, 2, 0x1200),
            (0x1130, 0x7000, 0, 0),
            (0x1160, 0x7000, 2, 0x1ff8),
            (0x1190, 0x7000, 1, 0x1240),
            (0x11c0, 0x7000, MAX_ENTRIES as u64 + 1, 0x1200),
            (0x11e0, 0x7020, 2, 0x1200),
        ] {
            for (i, w) in [isa, count, items].into_iter().enumerate() {
                m.write_u64(addr + 8 * i as u64, w).unwrap();
            }
        }
        let (second, matching, missing, unknown) = {
            let mut g = state.lock().unwrap();
            (
                g.ns_string("2".into()),
                g.ns_string("1".into()),
                g.ns_string("3".into()),
                g.objc.alloc_object("NSObject"),
            )
        };
        m.write_u64(0x1200, 0x1300).unwrap();
        m.write_u64(0x1208, second).unwrap();
        m.write_u64(0x1ff8, 0x1300).unwrap();
        m.write_u64(0x1240, 0).unwrap();
        m.write_u64(0x1300, 0x7010).unwrap();
        m.write_u64(0x1308, 0x7c8).unwrap();
        m.write_u64(0x1310, 0x1340).unwrap();
        m.write_u64(0x1318, 1).unwrap();
        m.write_bytes(0x1340, b"1").unwrap();
        let mut send = |receiver, selector: &str, arg| {
            let sel = state.lock().unwrap().objc.intern_selector(selector);
            reg.dispatch(
                "objc_msgSend",
                [receiver, sel, arg, 0, 0, 0, 0, 0],
                0,
                0,
                0,
                &mut m,
            )
            .unwrap()
        };
        assert_eq!(send(0x1100, "count", 0), StubOutcome::Return(2));
        assert_eq!(
            send(0x1100, "objectAtIndex:", 0),
            StubOutcome::Return(0x1300)
        );
        assert_eq!(
            send(0x1100, "containsObject:", matching),
            StubOutcome::Return(1)
        );
        assert_eq!(
            send(0x1100, "containsObject:", second),
            StubOutcome::Return(1)
        );
        assert_eq!(
            send(0x1100, "containsObject:", missing),
            StubOutcome::Return(0)
        );
        assert_eq!(
            send(0x1100, "containsObject:", unknown),
            StubOutcome::MissingMessage
        );
        assert_eq!(
            send(0x1130, "containsObject:", matching),
            StubOutcome::Return(0)
        );
        for bad in [0x1160, 0x1190, 0x11c0] {
            assert_eq!(send(bad, "count", 0), StubOutcome::MissingMessage);
            assert!(!state.lock().unwrap().arrays.contains_key(&bad));
        }
        let _ = send(0x11e0, "count", 0);
        assert!(!state.lock().unwrap().arrays.contains_key(&0x11e0));
    }
}
