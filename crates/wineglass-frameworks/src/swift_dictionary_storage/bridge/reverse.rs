//! Reverse bridge for scoped native Swift Dictionary<String, Any> and
//! Dictionary<AnyHashable(String), Any> storage.
//! Extract only certified occupied buckets and genuine inline class values.
//! No fabricated NSDictionary for unknown storage or unsupported value types.
use super::{
    any_valid, call, empty, fail, known_specialization, stub_handler, validate, GuestMemory, State,
    StubArgs, StubOutcome, StubRegistry,
};
use crate::FrameworkState;
use icu_normalizer::ComposingNormalizerBorrowed;
use std::{
    collections::HashSet,
    sync::{Arc, Mutex},
};
use wineglass_runtime::stubs::StubHandler;

const SYMBOL: &str = "_$sSD10FoundationE19_bridgeToObjectiveCSo12NSDictionaryCyF";
const MAX_ENTRIES: u64 = 4096;
const MAX_KEY_BYTES: usize = 16 * 1024 * 1024;

struct Entry {
    key: String,
    object: u64,
    meta: u64,
}

// The Swift conversion to Dictionary<AnyHashable, Any> can return the shared
// native empty singleton directly. It does not construct an AnyHashable key
// or instantiate a typed storage for that branch. Admit that genuine empty
// representation only for the exact imported key/hash pair, and still demand
// the certified Any metadata. Nonempty uses the certified String-backed key representation.
const ANY_HASHABLE: &str = "_$ss11AnyHashableVN";
const ANY_HASHABLE_HASH: &str = "_$ss11AnyHashableVSHsWP";
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(u8)]
enum Failure {
    ValueMetadata = 1,
    KeySpecialization = 2,
    UnknownStorage = 3,
    StorageMetadata = 4,
    StorageLayout = 5,
    KeyRepresentation = 6,
    ValueRepresentation = 7,
    ObjectIdentity = 8,
    Retain = 9,
}
fn rejected(a: &StubArgs, reason: Failure) {
    // Addresses/enum code only, never inspect or print keys or payload values.
    eprintln!(
        "[wineglass:swift] Dictionary reverse bridge rejected reason={} storage={:#x} key_metadata={:#x} value_metadata={:#x} hash_witness={:#x} site={:#x}",
        reason as u8, a.args[0], a.args[1], a.args[2], a.args[3], a.call_site
    );
}
fn extract(st: &State, a: &StubArgs, m: &GuestMemory) -> Result<Vec<Entry>, Failure> {
    let [p, key, value, hash, ..] = a.args;
    if key == value
        || !any_valid(m, value)
        || !value
            .checked_sub(8)
            .is_some_and(|p| super::imported(a, p, "_$sypN"))
    {
        return Err(Failure::ValueMetadata);
    }
    let string = known_specialization(a, m);
    let any_hashable = super::imported(a, key, ANY_HASHABLE)
        && super::imported(a, hash, ANY_HASHABLE_HASH)
        && key != 0
        && hash != 0
        && key != hash
        && m.is_mapped(key, 8)
        && m.is_mapped(hash, 8);
    if empty(m, a, p) {
        return if string || any_hashable {
            Ok(Vec::new())
        } else {
            Err(Failure::KeySpecialization)
        };
    }
    let any_hashable = any_hashable
        && crate::swift_any_hashable::valid_key(a, m, key)
        && crate::swift_any_hashable::valid_hash(a, m, key, hash);
    if !string && !any_hashable {
        return Err(Failure::KeySpecialization);
    }
    let record = *st.allocations.get(&p).ok_or(Failure::UnknownStorage)?;
    // The allocation ledger and registered exact specialization must agree.
    let mut identities = st.metadata.iter().filter(|(t, meta)| {
        **meta == record.meta
            && t.key == key
            && t.value == value
            && t.hashable == hash
            && super::imported(a, t.source, super::super::DESCRIPTOR)
            && m.is_native_swift_vwt(t.reference_vwt)
    });
    let (types, _) = identities.next().ok_or(Failure::StorageMetadata)?;
    if identities.next().is_some()
        || record.meta.checked_sub(8).and_then(|p| m.read_u64(p).ok()) != Some(types.reference_vwt)
        || m.read_u64(record.meta + 80).ok() != Some(key)
        || m.read_u64(record.meta + 88).ok() != Some(value)
        || m.read_u64(record.meta + 96).ok() != Some(hash)
        || record.layout.key_stride != if string { 16 } else { 40 }
        || record.layout.value_stride != 32
    {
        return Err(Failure::StorageMetadata);
    }
    let (count, _, _) = validate(m, p, record).ok_or(Failure::StorageLayout)?;
    if count > MAX_ENTRIES {
        return Err(Failure::StorageLayout);
    }
    let layout = record.layout;
    let mut entries = Vec::with_capacity(count as usize);
    let mut seen = HashSet::new();
    let nfc = ComposingNormalizerBorrowed::new_nfc();
    let mut key_bytes = 0usize;
    for bucket in 0..layout.buckets {
        let bits = m
            .read_u64(p + 64 + 8 * (bucket / 64))
            .map_err(|_| Failure::StorageLayout)?;
        if bits & (1u64 << (bucket % 64)) == 0 {
            continue;
        }
        let key_addr = p + layout.keys + bucket * layout.key_stride;
        let (lo, hi) = if string {
            (
                m.read_u64(key_addr)
                    .map_err(|_| Failure::KeyRepresentation)?,
                m.read_u64(key_addr + 8)
                    .map_err(|_| Failure::KeyRepresentation)?,
            )
        } else {
            crate::swift_any_hashable::decode_string(a, m, key_addr)
                .ok_or(Failure::KeyRepresentation)?
        };
        let string = crate::swift_hasher::string(m, lo, hi).ok_or(Failure::KeyRepresentation)?;
        key_bytes = key_bytes
            .checked_add(string.len())
            .ok_or(Failure::KeyRepresentation)?;
        if key_bytes > MAX_KEY_BYTES || !seen.insert(nfc.normalize(&string).into_owned()) {
            return Err(Failure::KeyRepresentation);
        }
        let object_addr = p + layout.values + bucket * 32;
        let object = m
            .read_u64(object_addr)
            .map_err(|_| Failure::ValueRepresentation)?;
        let meta = m
            .read_u64(object_addr + 24)
            .map_err(|_| Failure::ValueRepresentation)?;
        // The certified Any value witness supports inline ObjCClassWrapper
        // payloads, not arbitrary boxed/numeric/native values. Preserve only
        // actual object identities, never construct substitutes for the rest.
        if object == 0 || m.read_u64(meta).ok() != Some(0x305) {
            return Err(Failure::ValueRepresentation);
        }
        entries.push(Entry {
            key: string,
            object,
            meta,
        });
    }
    if entries.len() as u64 == count {
        Ok(entries)
    } else {
        Err(Failure::StorageLayout)
    }
}

fn snapshot(
    a: &StubArgs,
    m: &mut GuestMemory,
    o: &mut Vec<u8>,
    framework: &Arc<Mutex<FrameworkState>>,
    store: &Arc<Mutex<State>>,
    retain: &Option<StubHandler>,
    release: &Option<StubHandler>,
) -> Option<u64> {
    let entries = match extract(&store.lock().unwrap(), a, m) {
        Ok(entries) => entries,
        Err(reason) => {
            rejected(a, reason);
            return None;
        }
    };
    if !entries.is_empty() && (retain.is_none() || release.is_none()) {
        rejected(a, Failure::Retain);
        return None;
    }
    {
        let mut g = framework.lock().unwrap();
        for entry in &entries {
            // Verify against the actual modeled object's dynamic class and
            // genuine unique class wrapper, not just its claimed metadata kind.
            if crate::swift_objc_metadata::metadata_for_foundation_object(
                &mut g,
                a,
                m,
                entry.object,
            ) != Some(entry.meta)
            {
                rejected(a, Failure::ObjectIdentity);
                return None;
            }
        }
    }
    // Independently retain the values for the newly created NSDictionary before
    // publishing it; source storage may subsequently be released by the caller.
    let mut retained = Vec::new();
    for entry in &entries {
        if call(
            retain,
            "objc_retain",
            a,
            m,
            o,
            [entry.object, 0, 0, 0, 0, 0, 0, 0],
        ) != Some(entry.object)
        {
            for object in retained {
                let _ = call(
                    release,
                    "objc_release",
                    a,
                    m,
                    o,
                    [object, 0, 0, 0, 0, 0, 0, 0],
                );
            }
            rejected(a, Failure::Retain);
            return None;
        }
        retained.push(entry.object);
    }
    let mut g = framework.lock().unwrap();
    // NSString keys are newly owned objects. Transfer them into the dictionary
    // alongside the retained values; no mutation or rehashing of source storage.
    let items = entries
        .into_iter()
        .map(|entry| (g.ns_string(entry.key), entry.object))
        .collect::<Vec<_>>();
    let count = items.len();
    let dict = g.objc.alloc_object("NSDictionary");
    g.dictionaries.insert(dict, items);
    eprintln!("[wineglass:swift] Dictionary reverse bridge stored {count} actual entries");
    Some(dict)
}

pub(super) fn install(
    reg: &mut StubRegistry,
    framework: Arc<Mutex<FrameworkState>>,
    store: Arc<Mutex<State>>,
) {
    let retain = reg.registered_handler("objc_retain");
    let release = reg.registered_handler("objc_release");
    reg.register(
        SYMBOL,
        stub_handler(move |a, m, o| {
            snapshot(a, m, o, &framework, &store, &retain, &release).map_or_else(
                || fail("unsupported Dictionary reverse bridge storage or value"),
                StubOutcome::Return,
            )
        }),
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::swift_dictionary_storage::bridge::{insert, Entry as Bucket};
    use crate::swift_dictionary_storage::{
        allocate, bind_metadata, lookup_any_hashable_any, lookup_string_any, operation, put_rel,
        Layout, Operation, Types, DESCRIPTOR, PINNED,
    };
    use std::{
        collections::HashMap,
        sync::atomic::{AtomicUsize, Ordering},
    };

    #[test]
    fn reverse_bridge_preserves_certified_entries_and_retains_each_value() {
        let mut m = GuestMemory::new();
        m.map_region(0x100000, 0x4000);
        let (
            key,
            key_w,
            key_desc,
            module,
            conf,
            hash,
            proto,
            source,
            native_w,
            unknown_w,
            empty_storage,
        ) = (
            0x100100, 0x100200, 0x100300, 0x100400, 0x100500, 0x100600, 0x100700, 0x100800,
            0x100900, 0x100a00, 0x102000,
        );
        m.write_u64(key - 8, key_w).unwrap();
        m.write_u64(key, 0x200).unwrap();
        m.write_u64(key + 8, key_desc).unwrap();
        m.write_u64(key_w + 64, 16).unwrap();
        m.write_u64(key_w + 72, 16).unwrap();
        m.write_u32(key_w + 80, 0x10007).unwrap();
        m.write_u32(key_desc, 0x51).unwrap();
        put_rel(&mut m, key_desc + 4, module).unwrap();
        m.write_u32(proto, 0x30043).unwrap();
        put_rel(&mut m, conf, proto).unwrap();
        put_rel(&mut m, conf + 4, key_desc).unwrap();
        put_rel(&mut m, conf + 8, hash).unwrap();
        m.write_u64(hash, conf).unwrap();
        for i in 1..5 {
            m.write_u64(hash + 8 * i, 0x101000).unwrap();
        }
        m.mark_native_swift_vwt(native_w);
        m.write_u64(unknown_w, unknown_w + 0x100).unwrap();
        m.write_u64(unknown_w + 8, unknown_w + 0x180).unwrap();
        m.write_u64(unknown_w + 16, unknown_w + 0x100).unwrap();
        m.write_u64(unknown_w + 64, 8).unwrap();
        m.write_u64(unknown_w + 72, 8).unwrap();
        m.write_u32(unknown_w + 80, 0x10007).unwrap();
        m.write_u32(unknown_w + 84, 1).unwrap();
        let value = wineglass_runtime::swift_existential::bind_inline_opaque(&mut m, None).unwrap();
        let types = Types {
            source,
            key,
            value,
            hashable: hash,
            reference_vwt: native_w,
        };
        let meta = bind_metadata(&mut m, types).unwrap();
        let layout = Layout::capacity_with(2, 32).unwrap();
        let mut store = State::default();
        store.metadata.insert(types, meta);
        let p = allocate(&mut store, &mut m, meta, layout, None).unwrap();
        let mut a = StubArgs {
            name: SYMBOL,
            args: [p, key, value, hash, 0, 0, 0, 0],
            fp: [0; 8],
            call_site: 0,
            guest_pc: 0,
            on_main_thread: true,
            sp: 0,
            all_regs: [0; 31],
            addr_names: Arc::new(HashMap::from([
                (key, "_$sSSN".into()),
                (hash, "_$sSSSHsWP".into()),
                (value - 8, "_$sypN".into()),
                (source, DESCRIPTOR.into()),
                (native_w, "_$sBoWV".into()),
                (unknown_w, "_$sBOWV".into()),
                (0x103000, "_OBJC_CLASS_$_NSObject".into()),
                (0x103008, "_OBJC_CLASS_$_NSString".into()),
                (empty_storage, "__swiftEmptyDictionarySingleton".into()),
                (0x103100, ANY_HASHABLE.into()),
                (0x103108, ANY_HASHABLE_HASH.into()),
            ])),
        };
        let mut g = FrameworkState::new();
        let first = g.objc.alloc_object("NSObject");
        let other = g.ns_string("actual value".into());
        let first_meta =
            crate::swift_objc_metadata::metadata_for_foundation_object(&mut g, &a, &mut m, first)
                .unwrap();
        let other_meta =
            crate::swift_objc_metadata::metadata_for_foundation_object(&mut g, &a, &mut m, other)
                .unwrap();
        for (text, object, ty) in [("first", first, first_meta), ("other", other, other_meta)] {
            let entry = Bucket {
                key: crate::encode_swift_small_string(text).unwrap(),
                value: [object, 0, 0, ty],
                retain: None,
            };
            insert(&mut m, p, layout, 0, entry).unwrap();
        }
        let framework = Arc::new(Mutex::new(g));
        let store = Arc::new(Mutex::new(store));
        // Exact symbolic mangled lookup used by the resize caller when an
        // NSDictionary-derived Swift String:Any dictionary grows.
        let name_addr = 0x101100u64;
        let got = 0x101200u64;
        let mut name = [0u8; 11];
        name[0] = 2;
        name[1..5].copy_from_slice(&((got as i64 - name_addr as i64 - 1) as i32).to_le_bytes());
        name[5..].copy_from_slice(b"ySSypG");
        m.write_bytes(name_addr, &name).unwrap();
        m.write_u64(got, source).unwrap();
        let mut lookup_args = a.clone();
        lookup_args.args = [name_addr, 11, 0, 0, 0, 0, 0, 0];
        let fresh = Arc::new(Mutex::new(State::default()));
        let Some(StubOutcome::Return(fresh_meta)) =
            lookup_string_any(&fresh, &lookup_args, &mut m, &name)
        else {
            panic!("String:Any mangled lookup")
        };
        assert_eq!(m.read_u64(fresh_meta + 80).unwrap(), key);
        assert_eq!(m.read_u64(fresh_meta + 88).unwrap(), value);
        assert_eq!(m.read_u64(fresh_meta + 96).unwrap(), hash);
        assert_eq!(
            lookup_string_any(&fresh, &lookup_args, &mut m, &name),
            Some(StubOutcome::Return(fresh_meta))
        );
        assert_eq!(
            lookup_string_any(&store, &lookup_args, &mut m, &name),
            Some(StubOutcome::Return(meta))
        );
        m.write_u64(got, hash).unwrap();
        assert!(lookup_string_any(&store, &lookup_args, &mut m, &name).is_none());
        m.write_u64(got, source).unwrap();
        let mut resize = a.clone();
        resize.args = [p, 8, 0, 0, 0, 0, 0, 0];
        resize.all_regs[20] = meta;
        let StubOutcome::Return(grown) = operation(
            &mut store.lock().unwrap(),
            &resize,
            &mut m,
            Operation::Resize,
        ) else {
            panic!("String:Any resize")
        };
        assert_ne!(grown, p);
        {
            let st = store.lock().unwrap();
            let record = st.allocations[&grown];
            assert_eq!(record.layout.key_stride, 16);
            assert_eq!(record.layout.value_stride, 32);
            assert!(record.layout.capacity >= 8);
            assert_eq!(validate(&m, grown, record).unwrap().0, 0);
            assert_eq!(validate(&m, p, st.allocations[&p]).unwrap().0, 2);
        }
        // Copy is the companion Swift SDK allocation path; it preserves the
        // table layout/age/seed for the guest's subsequent bucket migration.
        let StubOutcome::Return(copied) =
            operation(&mut store.lock().unwrap(), &resize, &mut m, Operation::Copy)
        else {
            panic!("String:Any copy")
        };
        {
            let st = store.lock().unwrap();
            let original = st.allocations[&p];
            let copied_record = st.allocations[&copied];
            assert_eq!(copied_record.layout, original.layout);
            let (_, age, seed) = validate(&m, p, original).unwrap();
            assert_eq!(validate(&m, copied, copied_record), Some((0, age, seed)));
            assert_eq!(validate(&m, p, original).unwrap().0, 2);
        }
        let copies = Arc::new(AtomicUsize::new(0));
        let c = copies.clone();
        let retain = Some(stub_handler(move |a, _, _| {
            c.fetch_add(1, Ordering::Relaxed);
            StubOutcome::Return(a.args[0])
        }));
        let releases = Arc::new(AtomicUsize::new(0));
        let d = releases.clone();
        let release = Some(stub_handler(move |_, _, _| {
            d.fetch_add(1, Ordering::Relaxed);
            StubOutcome::Return(0)
        }));
        let mut out = Vec::new();
        let dict = snapshot(&a, &mut m, &mut out, &framework, &store, &retain, &release).unwrap();
        {
            let g = framework.lock().unwrap();
            assert_eq!(g.objc.object_class(dict), Some("NSDictionary"));
            let result = g
                .dictionaries
                .get(&dict)
                .unwrap()
                .iter()
                .map(|&(key, value)| (g.get_string(key).unwrap().to_owned(), value))
                .collect::<HashMap<_, _>>();
            assert_eq!(
                result,
                HashMap::from([("first".into(), first), ("other".into(), other)])
            );
        }
        assert_eq!(copies.load(Ordering::Relaxed), 2);
        // Genuine empty singleton is independently validated; never interpret
        // a null/unknown allocation as the empty Dictionary.
        m.write_u64(empty_storage + 8, PINNED).unwrap();
        m.write_u64(empty_storage + 64, !1u64).unwrap();
        a.args[0] = empty_storage;
        let dict = snapshot(&a, &mut m, &mut out, &framework, &store, &retain, &release).unwrap();
        assert!(framework.lock().unwrap().dictionaries[&dict].is_empty());
        // Native String:Any -> AnyHashable:Any conversion takes the shared
        // singleton for genuine empty source; the key type is not instantiated.
        let mut anyhash = a.clone();
        anyhash.args[1] = 0x103100;
        anyhash.args[3] = 0x103108;
        let erased = snapshot(
            &anyhash, &mut m, &mut out, &framework, &store, &retain, &release,
        )
        .unwrap();
        assert!(framework.lock().unwrap().dictionaries[&erased].is_empty());
        anyhash.args[3] = hash; // wrong actual Hashable identity
        assert!(
            snapshot(&anyhash, &mut m, &mut out, &framework, &store, &retain, &release).is_none()
        );
        anyhash.args[3] = 0x103108;
        anyhash.args[0] = p; // nonempty or unknown typed storage is unsupported
        assert!(
            snapshot(&anyhash, &mut m, &mut out, &framework, &store, &retain, &release).is_none()
        );
        anyhash.args[0] = 0;
        assert!(
            snapshot(&anyhash, &mut m, &mut out, &framework, &store, &retain, &release).is_none()
        );
        anyhash.args[0] = empty_storage;
        m.write_u64(empty_storage + 16, 1).unwrap(); // not a genuine empty singleton
        assert!(
            snapshot(&anyhash, &mut m, &mut out, &framework, &store, &retain, &release).is_none()
        );
        m.write_u64(empty_storage + 16, 0).unwrap();
        a.args[0] = 0;
        assert!(snapshot(&a, &mut m, &mut out, &framework, &store, &retain, &release).is_none());
        a.args[0] = p;
        m.write_u64(p + layout.values + 24, other_meta).unwrap();
        assert!(snapshot(&a, &mut m, &mut out, &framework, &store, &retain, &release).is_none());
        assert_eq!(copies.load(Ordering::Relaxed), 2);
        assert_eq!(releases.load(Ordering::Relaxed), 0);
        m.write_u64(p + layout.values + 24, first_meta).unwrap();
        // If a later retain fails, the first must be released and no new
        // NSDictionary published.
        let count_before = framework.lock().unwrap().dictionaries.len();
        let fail_second = Some(stub_handler(move |a, _, _| {
            StubOutcome::Return(if a.args[0] == first { first } else { 0 })
        }));
        assert!(snapshot(
            &a,
            &mut m,
            &mut out,
            &framework,
            &store,
            &fail_second,
            &release
        )
        .is_none());
        assert_eq!(framework.lock().unwrap().dictionaries.len(), count_before);
        assert_eq!(releases.load(Ordering::Relaxed), 1);

        // The native converter allocates the real AnyHashable:Any storage
        // and inserts five-word String-backed key boxes plus actual Any values.
        // Construct the exact loader metadata shape, then exercise the actual
        // compiler symbolic lookup and storage allocator before simulating
        // its native bucket writes. The separate AnyHashable tests exercise
        // the dynamic cast, witnesses and real hash operation.
        let ah_desc = 0x103200u64;
        let ah_key = 0x103100u64;
        let ah_hash = 0x103300u64;
        let ah_vwt = 0x103400u64;
        let ah_conf = 0x103500u64;
        let ah_name = 0x103580u64;
        let box_meta = 0x103600u64;
        let box_witness = 0x103680u64;
        let box_desc = 0x103700u64;
        let box_name = 0x103780u64;
        m.write_u64(ah_key - 8, ah_vwt).unwrap();
        m.write_u64(ah_key, 0x200).unwrap();
        m.write_u64(ah_key + 8, ah_desc).unwrap();
        m.write_u32(ah_desc, 0x51).unwrap();
        put_rel(&mut m, ah_desc + 4, module).unwrap();
        put_rel(&mut m, ah_desc + 8, ah_name).unwrap();
        m.write_bytes(ah_name, b"AnyHashable\0").unwrap();
        m.write_u32(ah_desc + 20, 1).unwrap();
        m.write_u32(ah_desc + 24, 2).unwrap();
        for i in 0..8 {
            m.write_u64(ah_vwt + 8 * i, 0x101000).unwrap();
        }
        m.write_u64(ah_vwt + 64, 40).unwrap();
        m.write_u64(ah_vwt + 72, 40).unwrap();
        m.write_u32(ah_vwt + 80, 0x30007).unwrap();
        put_rel(&mut m, ah_conf, proto).unwrap();
        put_rel(&mut m, ah_conf + 4, ah_desc).unwrap();
        put_rel(&mut m, ah_conf + 8, ah_hash).unwrap();
        m.write_u64(ah_hash, ah_conf).unwrap();
        for i in 1..5 {
            m.write_u64(ah_hash + 8 * i, 0x101000).unwrap();
        }
        m.write_u64(box_meta - 8, key_w).unwrap();
        m.write_u64(box_meta, 0x200).unwrap();
        m.write_u64(box_meta + 8, box_desc).unwrap();
        m.write_u32(box_desc, 0x51).unwrap();
        put_rel(&mut m, box_desc + 4, module).unwrap();
        put_rel(&mut m, box_desc + 8, box_name).unwrap();
        m.write_bytes(box_name, b"_ConcreteHashableBox<String>\0")
            .unwrap();
        m.write_u64(box_witness, box_meta).unwrap();
        let names = Arc::make_mut(&mut a.addr_names);
        names.remove(&0x103108);
        names.insert(ah_hash, ANY_HASHABLE_HASH.into());
        names.insert(ah_desc, "_$ss11AnyHashableVMn".into());
        names.insert(
            box_meta,
            "wineglass_swift_any_hashable_string_box_metadata".into(),
        );
        names.insert(
            box_witness,
            "wineglass_swift_any_hashable_string_box_witness".into(),
        );
        let name_ptr = 0x101300u64;
        let key_got = 0x101380u64;
        let mut name = [0u8; 14];
        name[0] = 2;
        name[5] = b'y';
        name[6] = 2;
        name[11..].copy_from_slice(b"ypG");
        name[1..5].copy_from_slice(&((got as i64 - name_ptr as i64 - 1) as i32).to_le_bytes());
        name[7..11].copy_from_slice(&((key_got as i64 - name_ptr as i64 - 7) as i32).to_le_bytes());
        m.write_bytes(name_ptr, &name).unwrap();
        m.write_u64(key_got, ah_desc).unwrap();
        lookup_args.addr_names = a.addr_names.clone();
        lookup_args.args = [name_ptr, 14, 0, 0, 0, 0, 0, 0];
        let Some(StubOutcome::Return(ah_meta)) =
            lookup_any_hashable_any(&store, &lookup_args, &mut m, &name)
        else {
            panic!("AnyHashable:Any symbolic type")
        };
        assert_eq!(
            lookup_any_hashable_any(&store, &lookup_args, &mut m, &name),
            Some(StubOutcome::Return(ah_meta))
        );
        m.write_u64(key_got, key_desc).unwrap();
        assert!(lookup_any_hashable_any(&store, &lookup_args, &mut m, &name).is_none());
        m.write_u64(key_got, ah_desc).unwrap();
        let mut alloc_args = a.clone();
        alloc_args.args[0] = 2;
        alloc_args.all_regs[20] = ah_meta;
        let StubOutcome::Return(ah_storage) = operation(
            &mut store.lock().unwrap(),
            &alloc_args,
            &mut m,
            Operation::Allocate,
        ) else {
            panic!("AnyHashable:Any allocation")
        };
        let layout = store.lock().unwrap().allocations[&ah_storage].layout;
        assert_eq!(
            (
                layout.buckets,
                layout.keys,
                layout.values,
                layout.key_stride,
                layout.value_stride,
                layout.size
            ),
            (4, 72, 232, 40, 32, 360)
        );
        // Simulate converter's native insertion collision and wrap (buckets3,0).
        for (bucket, text, obj, obj_meta) in [
            (3, "first", first, first_meta),
            (0, "other", other, other_meta),
        ] {
            let (lo, hi) = crate::encode_swift_small_string(text).unwrap();
            let k = ah_storage + layout.keys + bucket * 40;
            for (i, w) in [lo, hi, 0, box_meta, box_witness].into_iter().enumerate() {
                m.write_u64(k + 8 * i as u64, w).unwrap();
            }
            let v = ah_storage + layout.values + bucket * 32;
            for (i, w) in [obj, 0, 0, obj_meta].into_iter().enumerate() {
                m.write_u64(v + 8 * i as u64, w).unwrap();
            }
        }
        m.write_u64(ah_storage + 64, !15u64 | 9).unwrap();
        m.write_u64(ah_storage + 16, 2).unwrap();
        a.args = [ah_storage, ah_key, value, ah_hash, 0, 0, 0, 0];
        let dict = snapshot(&a, &mut m, &mut out, &framework, &store, &retain, &release).unwrap();
        {
            let g = framework.lock().unwrap();
            let items = g.dictionaries[&dict]
                .iter()
                .map(|&(key, val)| (g.get_string(key).unwrap().to_owned(), val))
                .collect::<HashMap<_, _>>();
            assert_eq!(
                items,
                HashMap::from([("first".into(), first), ("other".into(), other)])
            );
        }
        // An unknown concrete box or wrong witness is not any valid String.
        m.write_u64(ah_storage + layout.keys + 32, 0).unwrap();
        assert!(snapshot(&a, &mut m, &mut out, &framework, &store, &retain, &release).is_none());
    }
}
