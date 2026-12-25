//! Scoped Darwin Foundation NSDictionary-to-Swift Dictionary bridge. The real
//! Swift 5.0 Foundation NSDictionary.swift implementation maps nil to empty,
//! and builds native String-keyed dictionaries, using last-wins for keys equal
//! under Swift's canonical Unicode equality. Swift BridgeObjectiveC.swift
//! `_bridgeAnyObjectToAny` preserves actual nonnil ObjC object identities.
//! No host environment access, no fabricated empty result for nonempty input.
mod reverse;
use super::{
    allocate, any_valid, bind_metadata, empty, fail, hash_valid, imported, key_valid, named,
    previous, stub_handler, validate, GuestMemory, Layout, State, StubArgs, StubHandler,
    StubOutcome, StubRegistry, Types,
};
use crate::FrameworkState;
use icu_normalizer::ComposingNormalizerBorrowed;
use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
};
const SYMBOL: &str =
    "_$sSD10FoundationE36_unconditionallyBridgeFromObjectiveCySDyxq_GSo12NSDictionaryCSgFZ";
const RAW: &str = "wineglass_swift_string_raw_hash";
const AGE: &str = "_$ss6HasherV5_hash4seed_S2i_s6UInt64VtFZ";
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Input {
    Nil,
    Empty,
    Nonempty,
    Unknown,
}
fn input(g: &FrameworkState, source: u64) -> Input {
    if source == 0 {
        return Input::Nil;
    }
    match g.dictionaries.get(&source) {
        Some(d)
            if g.objc
                .object_class(source)
                .is_some_and(|c| g.objc.is_subclass_of(c, "NSDictionary")) =>
        {
            if d.is_empty() {
                Input::Empty
            } else {
                Input::Nonempty
            }
        }
        _ => Input::Unknown,
    }
}
fn known_specialization(a: &StubArgs, m: &GuestMemory) -> bool {
    let (key, value, hash) = (a.args[1], a.args[2], a.args[3]);
    imported(a, key, "_$sSSN")
        && key_valid(m, key)
        && imported(a, hash, "_$sSSSHsWP")
        && hash_valid(m, hash, key)
        && (value == key
            || value
                .checked_sub(8)
                .is_some_and(|p| imported(a, p, "_$sypN")))
}
fn call(
    h: &Option<StubHandler>,
    name: &'static str,
    a: &StubArgs,
    m: &mut GuestMemory,
    o: &mut Vec<u8>,
    args: [u64; 8],
) -> Option<u64> {
    let mut f = a.clone();
    f.name = name;
    f.args = args;
    f.all_regs[..8].copy_from_slice(&args);
    match (h.as_ref()?.lock().unwrap())(&f, m, o) {
        StubOutcome::Return(v) => Some(v),
        _ => None,
    }
}
#[derive(Clone, Copy)]
struct Entry {
    key: (u64, u64),
    value: [u64; 4],
    retain: Option<u64>,
}
fn prepare(
    g: &mut FrameworkState,
    a: &StubArgs,
    m: &mut GuestMemory,
    any: bool,
) -> Option<Vec<Entry>> {
    let input = g.dictionaries.get(&a.args[0])?.clone();
    if input.is_empty() || input.len() > 4096 {
        return None;
    }
    let mut seen: HashMap<String, usize> = HashMap::new();
    let mut entries: Vec<Entry> = Vec::new();
    let nfc = ComposingNormalizerBorrowed::new_nfc();
    for (key, value) in input {
        // NSDictionary entries must really be represented by known objects;
        // never infer from host environment or coerce unknown values to empty.
        let name = g.get_string(key)?.to_owned();
        let key = g.swift_string_cache.encode(m, &name)?;
        let entry = if any {
            if value == 0 {
                return None;
            }
            let meta = crate::swift_objc_metadata::metadata_for_foundation_object(g, a, m, value)?;
            if m.read_u64(meta).ok() != Some(0x305) {
                return None;
            }
            Entry {
                key,
                value: [value, 0, 0, meta],
                retain: Some(value),
            }
        } else {
            let text = g.get_string(value)?.to_owned();
            let (lo, hi) = g.swift_string_cache.encode(m, &text)?;
            Entry {
                key,
                value: [lo, hi, 0, 0],
                retain: None,
            }
        };
        let normalized = nfc.normalize(&name).into_owned();
        if let Some(&i) = seen.get(&normalized) {
            entries[i] = entry;
        } else {
            seen.insert(normalized, entries.len());
            entries.push(entry);
        }
    }
    Some(entries)
}
fn insert(m: &mut GuestMemory, p: u64, l: Layout, hash: u64, entry: Entry) -> Option<()> {
    let mut bucket = hash & (l.buckets - 1);
    for _ in 0..l.buckets {
        let word = p + 64 + (bucket / 64) * 8;
        let bits = m.read_u64(word).ok()?;
        let bit = 1u64 << (bucket % 64);
        if bits & bit == 0 {
            let count = m.read_u64(p + 16).ok()?;
            if count >= l.capacity {
                return None;
            }
            let key = p + l.keys + bucket * 16;
            let value = p + l.values + bucket * l.value_stride;
            m.write_u64(key, entry.key.0).ok()?;
            m.write_u64(key + 8, entry.key.1).ok()?;
            for i in 0..l.value_stride / 8 {
                m.write_u64(value + i * 8, entry.value[i as usize]).ok()?;
            }
            m.write_u64(word, bits | bit).ok()?;
            m.write_u64(p + 16, count + 1).ok()?;
            return Some(());
        }
        bucket = (bucket + 1) & (l.buckets - 1);
    }
    None
}
fn unpublished_cleanup(st: &mut State, m: &mut GuestMemory, p: u64) {
    if let Some(record) = st.allocations.remove(&p) {
        st.bytes = st.bytes.saturating_sub(record.layout.size);
        m.release_scratch(p);
    }
}
struct Calls {
    raw: Option<StubHandler>,
    age: Option<StubHandler>,
    retain: Option<StubHandler>,
    release: Option<StubHandler>,
}
fn bridge_nonempty(
    a: &StubArgs,
    m: &mut GuestMemory,
    o: &mut Vec<u8>,
    framework: &Arc<Mutex<FrameworkState>>,
    store: &Arc<Mutex<State>>,
    calls: &Calls,
) -> Option<u64> {
    let (key, value, hashable) = (a.args[1], a.args[2], a.args[3]);
    let any = value != key;
    if any && !any_valid(m, value) {
        return None;
    }
    let source = named(a, super::DESCRIPTOR, |p| m.is_mapped(p, 4))?;
    let reference_vwt = named(a, "_$sBoWV", |p| m.is_native_swift_vwt(p))?;
    let types = Types {
        source,
        key,
        value,
        hashable,
        reference_vwt,
    };
    let entries = prepare(&mut framework.lock().unwrap(), a, m, any)?;
    let l = Layout::capacity_with(entries.len() as u64, if any { 32 } else { 16 })?;
    let mut st = store.lock().unwrap();
    let meta = if let Some(&meta) = st.metadata.get(&types) {
        meta
    } else {
        let meta = bind_metadata(m, types)?;
        st.metadata.insert(types, meta);
        meta
    };
    let p = allocate(&mut st, m, meta, l, None)?;
    // Use real registered Hasher implementation and exact process key. No
    // host hash maps' randomized seed leaks into the guest dictionary layout.
    let result = (|| {
        let age = call(&calls.age, AGE, a, m, o, [0, p, 0, 0, 0, 0, 0, 0])?;
        m.write_u32(p + 36, age as u32).ok()?;
        let seed = m.read_u64(p + 40).ok()?;
        for entry in &entries {
            let hash = call(
                &calls.raw,
                RAW,
                a,
                m,
                o,
                [seed, entry.key.0, entry.key.1, 0, 0, 0, 0, 0],
            )?;
            insert(m, p, l, hash, *entry)?;
        }
        let rec = st.allocations[&p];
        if validate(m, p, rec)?.0 != entries.len() as u64 {
            return None;
        }
        Some(())
    })();
    if result.is_none() {
        unpublished_cleanup(&mut st, m, p);
        return None;
    }
    drop(st);
    // Retain actual ObjC values only after every entry was constructed and the
    // bitmap/count validate; rollback retains if no storage was published.
    let mut retained = Vec::new();
    for obj in entries.iter().filter_map(|e| e.retain) {
        if call(
            &calls.retain,
            "objc_retain",
            a,
            m,
            o,
            [obj, 0, 0, 0, 0, 0, 0, 0],
        ) != Some(obj)
        {
            for old in retained {
                let _ = call(
                    &calls.release,
                    "objc_release",
                    a,
                    m,
                    o,
                    [old, 0, 0, 0, 0, 0, 0, 0],
                );
            }
            unpublished_cleanup(&mut store.lock().unwrap(), m, p);
            return None;
        }
        retained.push(obj);
    }
    eprintln!("[wineglass:swift] Dictionary Foundation bridge stored {} actual entries ({}-byte value stride)",entries.len(),l.value_stride);
    Some(p)
}
pub(super) fn install(
    reg: &mut StubRegistry,
    state: Arc<Mutex<FrameworkState>>,
    store: Arc<Mutex<State>>,
) {
    reverse::install(reg, state.clone(), store.clone());
    let prior = reg.registered_handler(SYMBOL);
    let calls = Calls {
        raw: reg.registered_handler(RAW),
        age: reg.registered_handler(AGE),
        retain: reg.registered_handler("objc_retain"),
        release: reg.registered_handler("objc_release"),
    };
    reg.register(SYMBOL,stub_handler(move |a,m,o| {
        let source=input(&state.lock().unwrap(),a.args[0]);
        if known_specialization(a,m) {
            if matches!(source,Input::Nil|Input::Empty) {
                if let Some(p)=named(a,"__swiftEmptyDictionarySingleton",|p|empty(m,a,p)) {
                    eprintln!("[wineglass:swift] Dictionary Foundation bridge verified {source:?} -> empty singleton");
                    return StubOutcome::Return(p);
                }
            }else if source==Input::Nonempty {
                return bridge_nonempty(a,m,o,&state,&store,&calls).map_or_else(||fail("actual Foundation dictionary could not be bridged safely"),StubOutcome::Return);
            }
        }
        let reason = if source == Input::Unknown {
            let g = state.lock().unwrap();
            if g.objc.object_class(a.args[0]).is_some_and(|c| g.objc.is_subclass_of(c,"NSDictionary")) { 1 } else { 2 }
        } else if !known_specialization(a,m) { 3 } else { 4 };
        // 1 = recognized NSDictionary without initialized backing; 2 = unknown
        // object/class; 3 = unsupported generic metadata; 4 = empty singleton
        // unavailable. Do not log keys, values, object descriptions or content.
        eprintln!("[wineglass:swift] Dictionary Foundation bridge unsupported reason={reason} source={:#x} key={:#x} value={:#x} hash={:#x} site={:#x}",a.args[0],a.args[1],a.args[2],a.args[3],a.call_site);
        previous(&prior,a,m,o)
    }));
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn bridge_distinguishes_nil_actual_empty_and_nonempty_sources() {
        let mut g = FrameworkState::new();
        assert_eq!(input(&g, 0), Input::Nil);
        assert_eq!(input(&g, 0xdead), Input::Unknown);
        let d = g.objc.alloc_object("NSDictionary");
        g.dictionaries.insert(d, vec![]);
        assert_eq!(input(&g, d), Input::Empty);
        let k = g.ns_string("key".into());
        let v = g.ns_string("value".into());
        g.dictionaries.get_mut(&d).unwrap().push((k, v));
        assert_eq!(input(&g, d), Input::Nonempty);
    }
    #[test]
    fn real_tail_insert_probes_collisions_and_preserves_four_word_values() {
        let mut st = State::default();
        let mut m = GuestMemory::new();
        let l = Layout::capacity_with(2, 32).unwrap();
        let p = allocate(&mut st, &mut m, 0x1000, l, Some((5, 7))).unwrap();
        let e1 = Entry {
            key: (11, 12),
            value: [1, 2, 3, 4],
            retain: None,
        };
        let e2 = Entry {
            key: (21, 22),
            value: [5, 6, 7, 8],
            retain: None,
        };
        insert(&mut m, p, l, 3, e1).unwrap();
        insert(&mut m, p, l, 3, e2).unwrap();
        assert_eq!(m.read_u64(p + 64).unwrap(), (!15u64) | 9);
        assert_eq!(m.read_u64(p + 16).unwrap(), 2);
        assert_eq!(m.read_u64(p + l.keys + 48).unwrap(), 11);
        assert_eq!(m.read_u64(p + l.values + 96 + 24).unwrap(), 4);
        assert_eq!(m.read_u64(p + l.keys).unwrap(), 21);
        assert_eq!(m.read_u64(p + l.values + 24).unwrap(), 8);
        assert_eq!(validate(&m, p, st.allocations[&p]), Some((2, 5, 7)));
    }
}
