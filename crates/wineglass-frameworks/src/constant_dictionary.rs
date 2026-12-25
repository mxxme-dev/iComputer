//! Materialize Clang's immutable Objective-C constant dictionary objects.
//! Only loader-bound NSConstantDictionary records with the verified 64-bit
//! layout are accepted; every key and value is the original guest object.
use super::{foundation_data, FrameworkState, GuestMemory};
use std::collections::HashSet;
use wineglass_runtime::stubs::StubArgs;

const CLASS: &str = "NSConstantDictionary";
const MAX_ENTRIES: usize = 4096;
const MAX_KEY: usize = 4096;
const MAX_KEYS_TEXT: usize = 1024 * 1024;

fn objects(g: &FrameworkState, mem: &GuestMemory, pointer: u64, count: usize) -> Option<Vec<u64>> {
    if count == 0 {
        return Some(Vec::new());
    }
    if pointer == 0 || pointer & 7 != 0 {
        return None;
    }
    let bytes = mem
        .read_contiguous_bytes(pointer, count.checked_mul(8)?)
        .ok()?;
    let ids = bytes
        .chunks_exact(8)
        .map(|p| u64::from_le_bytes(p.try_into().unwrap()))
        .collect::<Vec<_>>();
    if ids
        .iter()
        .any(|&id| id == 0 || (g.objc.object_class(id).is_none() && !mem.is_mapped(id, 8)))
    {
        return None;
    }
    Some(ids)
}

// Only unique NSString keys have fully modeled equality in this adapter.
// Reject duplicate or unknown equality semantics instead of claiming the
// raw record count is the number of unique NSDictionary entries.
fn unique_string_keys(
    g: &FrameworkState,
    a: &StubArgs,
    mem: &GuestMemory,
    keys: &[u64],
) -> Option<()> {
    let mut seen = HashSet::with_capacity(keys.len());
    let mut text_bytes = 0usize;
    for &key in keys {
        let text = if let Some(text) = g.get_string(key) {
            if text.len() > MAX_KEY {
                return None;
            }
            text.to_owned()
        } else {
            let len = mem.read_u64(key.checked_add(24)?).ok()?;
            if len > MAX_KEY as u64 {
                return None;
            }
            foundation_data::constant_cfstring(a, mem, key)?
        };
        text_bytes = text_bytes.checked_add(text.len())?;
        if text_bytes > MAX_KEYS_TEXT || !seen.insert(text) {
            return None;
        }
    }
    Some(())
}

/// Returns None for unrelated receivers, Some(false) for a recognized but
/// malformed/unsupported literal, and Some(true) for a decoded dictionary.
/// Missing data never synthesizes an empty dictionary for a nonempty record.
pub(super) fn materialize(
    g: &mut FrameworkState,
    a: &StubArgs,
    mem: &GuestMemory,
    receiver: u64,
) -> Option<bool> {
    if let Some(class) = g.objc.object_class(receiver) {
        return (class == CLASS && g.dictionaries.contains_key(&receiver)).then_some(true);
    }
    let isa = super::mask48(mem.read_u64(receiver).ok()?);
    if a.addr_names.get(&isa)?.trim_start_matches('_') != "OBJC_CLASS_$_NSConstantDictionary" {
        return None;
    }
    let entries = (|| {
        // Clang's 64-bit __objc_dictobj record is five words: bound ISA,
        // immutable constant flags=1, element count, keys ptr, values ptr.
        if receiver & 7 != 0 || mem.read_u64(receiver.checked_add(8)?).ok()? != 1 {
            return None;
        }
        let count = usize::try_from(mem.read_u64(receiver.checked_add(16)?).ok()?).ok()?;
        if count > MAX_ENTRIES {
            return None;
        }
        let keys = objects(g, mem, mem.read_u64(receiver.checked_add(24)?).ok()?, count)?;
        unique_string_keys(g, a, mem, &keys)?;
        let values = objects(g, mem, mem.read_u64(receiver.checked_add(32)?).ok()?, count)?;
        Some(keys.into_iter().zip(values).collect::<Vec<_>>())
    })();
    let Some(entries) = entries else {
        return Some(false);
    };
    g.objc
        .register_class(CLASS, Some("NSDictionary"), Vec::new());
    g.objc.alloc_object_at(receiver, CLASS);
    g.dictionaries.insert(receiver, entries);
    Some(true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{install_framework_stubs, StubOutcome, StubRegistry};
    use std::sync::{Arc, Mutex};
    use wineglass_runtime::ResolvedImport;

    #[test]
    fn immutable_constant_dictionary_preserves_real_keys_and_values() {
        let state = Arc::new(Mutex::new(FrameworkState::new()));
        let mut registry = StubRegistry::with_builtins();
        install_framework_stubs(&mut registry, state.clone());
        registry.set_resolved_imports(&[
            ResolvedImport {
                name: "_OBJC_CLASS_$_NSConstantDictionary".into(),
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
        let mut mem = GuestMemory::new();
        mem.map_region(0x1000, 0x1000);
        for (addr, isa, flags, len, keys, values) in [
            (0x1100, 0x7000, 1, 2, 0x1200, 0x1210),
            (0x1130, 0x7000, 1, 1, 0x1200, 0x1230),
            (0x1160, 0x7000, 1, MAX_ENTRIES as u64 + 1, 0x1200, 0x1210),
            (0x1190, 0x7000, 2, 1, 0x1200, 0x1210),
            (0x1400, 0x7000, 1, 2, 0x1480, 0x1210),
            (0x1440, 0x7000, 1, 2, 0x1490, 0x1210),
            (0x1500, 0x7000, 1, 2, 0x1ff8, 0x1210),
            (0x1540, 0x7020, 1, 2, 0x1200, 0x1210),
        ] {
            for (i, word) in [isa, flags, len, keys, values].into_iter().enumerate() {
                mem.write_u64(addr + i as u64 * 8, word).unwrap();
            }
        }
        let (second_key, first_value, second_value, equivalent) = {
            let mut g = state.lock().unwrap();
            (
                g.ns_string("second".into()),
                g.ns_string("value one".into()),
                g.ns_string("value two".into()),
                g.ns_string("first".into()),
            )
        };
        for (addr, obj) in [
            (0x1200, 0x1300),
            (0x1208, second_key),
            (0x1210, first_value),
            (0x1218, second_value),
            (0x1230, 0),
            (0x1480, 0x1300),
            (0x1488, 0x1300),
            (0x1490, 0x1300),
            (0x1498, equivalent),
            (0x1ff8, 0x1300),
        ] {
            mem.write_u64(addr, obj).unwrap();
        }
        mem.write_u64(0x1300, 0x7010).unwrap();
        mem.write_u64(0x1308, 0x7c8).unwrap();
        mem.write_u64(0x1310, 0x1340).unwrap();
        mem.write_u64(0x1318, 5).unwrap();
        mem.write_bytes(0x1340, b"first").unwrap();
        let mut send = |receiver, selector: &str, arg| {
            let sel = state.lock().unwrap().objc.intern_selector(selector);
            registry
                .dispatch(
                    "objc_msgSend",
                    [receiver, sel, arg, 0, 0, 0, 0, 0],
                    0,
                    0,
                    0,
                    &mut mem,
                )
                .unwrap()
        };
        let StubOutcome::Return(keys) = send(0x1100, "allKeys", 0) else {
            panic!("expected actual keys")
        };
        assert_eq!(
            state.lock().unwrap().arrays[&keys],
            vec![0x1300, second_key]
        );
        assert_eq!(send(0x1100, "count", 0), StubOutcome::Return(2));
        assert_eq!(
            send(0x1100, "objectForKey:", equivalent),
            StubOutcome::Return(first_value)
        );
        assert_eq!(
            send(0x1100, "objectForKeyedSubscript:", second_key),
            StubOutcome::Return(second_value)
        );
        let StubOutcome::Return(copy) = send(0x1100, "mutableCopy", 0) else {
            panic!("copy")
        };
        assert_eq!(
            state.lock().unwrap().dictionaries[&copy],
            vec![(0x1300, first_value), (second_key, second_value)]
        );
        for bad in [0x1130, 0x1160, 0x1190, 0x1400, 0x1440, 0x1500] {
            assert_eq!(send(bad, "allKeys", 0), StubOutcome::MissingMessage);
            assert!(!state.lock().unwrap().dictionaries.contains_key(&bad));
        }
        let _ = send(0x1540, "allKeys", 0);
        assert!(!state.lock().unwrap().dictionaries.contains_key(&0x1540));
    }
}
