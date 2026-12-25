//! Layout-only Dictionary<Key,Value> metadata for the exact certified pair.
//! Swift 5.10 Dictionary.swift, DictionaryVariant.swift and BridgeStorage.swift:
//! one frozen variant word containing Builtin.BridgeObject. Its lifetime uses
//! the actual loader-created BridgeObject value witnesses, not POD or no-ops.
//! No generic instantiation pattern, associated conformance or reflection is
//! modeled beyond the validated String : WeakContainer specialization.
use super::{hash_valid, key_valid, named, put_rel, rel, value_valid, GuestMemory, StubArgs};
use std::collections::HashMap;

#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub(crate) struct DictionaryValueTypes {
    source: u64,
    key: u64,
    hashable: u64,
    bridge_vwt: u64,
}
#[derive(Default)]
pub(crate) struct DictionaryValueCache(HashMap<(DictionaryValueTypes, u64), u64>);
fn bridge_valid(m: &GuestMemory, p: u64) -> bool {
    m.is_mapped(p, 88)
        && m.read_u64(p + 64).ok() == Some(8)
        && m.read_u64(p + 72).ok() == Some(8)
        && m.read_u32(p + 80).ok() == Some(0x10007)
        && m.read_u32(p + 84).ok() == Some(1)
        && (0..8).all(|i| {
            m.read_u64(p + i * 8)
                .ok()
                .is_some_and(|f| f != 0 && m.is_mapped(f, 4))
        })
}
fn descriptor_name(m: &GuestMemory, d: u64, name: &str) -> bool {
    rel(m, d + 8)
        .and_then(|p| m.read_cstring(p, 128).ok())
        .as_deref()
        == Some(name)
}
fn firebase_descriptor(m: &GuestMemory, d: u64, name: &str) -> bool {
    if !descriptor_name(m, d, name) {
        return false;
    }
    let Some(field) = d.checked_add(4) else {
        return false;
    };
    let Ok(raw) = m.read_u32(field) else {
        return false;
    };
    if raw == 0 {
        return false;
    }
    let Some(parent) = field.checked_add_signed((raw & !1) as i32 as i64) else {
        return false;
    };
    let parent = if raw & 1 != 0 {
        let Ok(p) = m.read_u64(parent) else {
            return false;
        };
        p
    } else {
        parent
    };
    m.read_u32(parent).ok().is_some_and(|f| f & 0x1f == 0)
        && descriptor_name(m, parent, "FirebaseCoreInternal")
}
fn weak_value_valid(m: &GuestMemory, p: u64) -> bool {
    if !value_valid(m, p) {
        return false;
    }
    let Some(d) = m.read_u64(p + 8).ok() else {
        return false;
    };
    if m.read_u32(d).ok() != Some(0xd1) || !firebase_descriptor(m, d, "WeakContainer") {
        return false;
    }
    let Some(arg) = m.read_u64(p + 16).ok() else {
        return false;
    };
    arg.checked_sub(8)
        .and_then(|x| m.read_u64(x).ok())
        .is_some_and(|vwt| m.is_native_swift_vwt(vwt))
        && m.read_u64(arg + 64).ok().is_some_and(|d| {
            m.read_u32(d).ok().is_some_and(|f| f & 0x9f == 0x10)
                && firebase_descriptor(m, d, "HeartbeatStorage")
        })
}
/// Capture exact loader-certified metadata and witnesses before a guest callback
/// resolves the WeakContainer argument. The imported SDK descriptor identity is
/// retained as a specialization key; we never dereference its unresolved stub.
pub(crate) fn dictionary_value_types(
    a: &StubArgs,
    m: &GuestMemory,
) -> Option<DictionaryValueTypes> {
    let source = named(a, "_$sSDMn", |p| m.is_mapped(p, 4))?;
    let key = named(a, "_$sSSN", |p| key_valid(m, p))?;
    let hashable = named(a, "_$sSSSHsWP", |p| hash_valid(m, p, key))?;
    let bridge_vwt = named(a, "_$sBbWV", |p| bridge_valid(m, p))?;
    Some(DictionaryValueTypes {
        source,
        key,
        hashable,
        bridge_vwt,
    })
}
impl DictionaryValueCache {
    /// Resolve the actual loader-certified Any metadata address point, not the
    /// unresolved full-record symbol slot. Exact String:Any specialization.
    pub(crate) fn bind_any(&mut self, a: &StubArgs, m: &mut GuestMemory) -> Option<u64> {
        let types = dictionary_value_types(a, m)?;
        let full = named(a, "_$sypN", |p| {
            p.checked_add(8)
                .is_some_and(|meta| super::any_valid(m, meta))
        })?;
        self.bind(m, types, full.checked_add(8)?)
    }
    pub(crate) fn bind(
        &mut self,
        m: &mut GuestMemory,
        types: DictionaryValueTypes,
        value: u64,
    ) -> Option<u64> {
        if !key_valid(m, types.key)
            || !hash_valid(m, types.hashable, types.key)
            || !bridge_valid(m, types.bridge_vwt)
            || !(weak_value_valid(m, value) || super::any_valid(m, value))
        {
            return None;
        }
        if let Some(&meta) = self.0.get(&(types, value)) {
            return Some(meta);
        }
        if self.0.len() >= 8 {
            return None;
        }
        let module = rel(m, m.read_u64(types.key + 8).ok()? + 4)?;
        let protocol = rel(m, m.read_u64(types.hashable).ok()?)?;
        if m.read_u32(protocol).ok() != Some(0x30043) {
            return None;
        }
        let base = m.allocate_scratch(4096)?;
        let result = (|| {
            let meta = base + 0x100;
            let desc = base + 0x200;
            let name = base + 0x300;
            let generic_key = base + 0x340;
            m.write_bytes(name, b"Dictionary\0").ok()?;
            m.write_bytes(generic_key, b"x\0").ok()?;
            m.write_u64(meta - 8, types.bridge_vwt).ok()?;
            m.write_u64(meta, 0x200).ok()?;
            m.write_u64(meta + 8, desc).ok()?;
            for (off, p) in [(16, types.key), (24, value), (32, types.hashable)] {
                m.write_u64(meta + off, p).ok()?;
            }
            m.write_u64(meta + 40, 0).ok()?; // _variant at byte zero, offset vector at word 5
                                             // StructDescriptor + generic context; no field reflection/accessor/pattern.
            m.write_u32(desc, 0xd1).ok()?;
            put_rel(m, desc + 4, module)?;
            put_rel(m, desc + 8, name)?;
            m.write_u32(desc + 20, 1).ok()?;
            m.write_u32(desc + 24, 5).ok()?;
            m.write_u32(desc + 36, 0x10002).ok()?;
            m.write_u32(desc + 40, 3).ok()?;
            m.write_bytes(desc + 44, &[0x80, 0x80, 0, 0]).ok()?;
            m.write_u32(desc + 48, 0x80).ok()?;
            put_rel(m, desc + 52, generic_key)?;
            put_rel(m, desc + 56, protocol)?;
            Some(meta)
        })();
        if let Some(meta) = result {
            self.0.insert((types, value), meta);
        } else {
            m.release_scratch(base);
        }
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn frozen_dictionary_metadata_reuses_actual_bridge_value_witnesses_and_identity() {
        let mut m = GuestMemory::new();
        m.map_region(0x10000, 0x4000);
        let (key, key_desc, swift_module, hash_conf, hash_proto, hashable) =
            (0x10100, 0x10200, 0x10300, 0x10400, 0x10500, 0x10600);
        let key_vwt = 0x10800;
        m.write_u64(key - 8, key_vwt).unwrap();
        m.write_u64(key, 0x200).unwrap();
        m.write_u64(key + 8, key_desc).unwrap();
        m.write_u64(key_vwt + 64, 16).unwrap();
        m.write_u64(key_vwt + 72, 16).unwrap();
        m.write_u32(key_vwt + 80, 0x10007).unwrap();
        m.write_u32(key_desc, 0x51).unwrap();
        put_rel(&mut m, key_desc + 4, swift_module).unwrap();
        put_rel(&mut m, hash_conf, hash_proto).unwrap();
        put_rel(&mut m, hash_conf + 4, key_desc).unwrap();
        put_rel(&mut m, hash_conf + 8, hashable).unwrap();
        m.write_u32(hash_proto, 0x30043).unwrap();
        m.write_u64(hashable, hash_conf).unwrap();
        for i in 1..5 {
            m.write_u64(hashable + 8 * i, 0x11000 + 4 * i).unwrap();
        }
        let (value, value_vwt, weak_desc, arg, arg_desc, firebase, native_vwt, bridge_vwt) = (
            0x11100, 0x11200, 0x11300, 0x11400, 0x11500, 0x11600, 0x11800, 0x11900,
        );
        m.write_u64(value - 8, value_vwt).unwrap();
        m.write_u64(value, 0x200).unwrap();
        m.write_u64(value + 8, weak_desc).unwrap();
        m.write_u64(value + 16, arg).unwrap();
        m.write_u64(value_vwt + 8, 0x11a00).unwrap();
        m.mark_image_executable(0x11a00, 4);
        m.write_u64(value_vwt + 64, 8).unwrap();
        m.write_u64(value_vwt + 72, 8).unwrap();
        m.write_u32(value_vwt + 80, 0x130007).unwrap();
        m.write_u32(weak_desc, 0xd1).unwrap();
        m.write_u32(arg_desc, 0x50).unwrap();
        m.write_u64(arg - 8, native_vwt).unwrap();
        m.mark_native_swift_vwt(native_vwt);
        m.write_u64(arg + 64, arg_desc).unwrap();
        for (desc, addr, name) in [
            (weak_desc, 0x11700, b"WeakContainer\0".as_slice()),
            (arg_desc, 0x11720, b"HeartbeatStorage\0".as_slice()),
            (firebase, 0x11740, b"FirebaseCoreInternal\0".as_slice()),
        ] {
            put_rel(&mut m, desc + 8, addr).unwrap();
            m.write_bytes(addr, name).unwrap();
            if desc != firebase {
                put_rel(&mut m, desc + 4, firebase).unwrap();
            }
        }
        for i in 0..8 {
            m.write_u64(bridge_vwt + 8 * i, 0x11b00 + i * 4).unwrap();
        }
        m.write_u64(bridge_vwt + 64, 8).unwrap();
        m.write_u64(bridge_vwt + 72, 8).unwrap();
        m.write_u32(bridge_vwt + 80, 0x10007).unwrap();
        m.write_u32(bridge_vwt + 84, 1).unwrap();
        let types = DictionaryValueTypes {
            source: 0x10080,
            key,
            hashable,
            bridge_vwt,
        };
        let mut c = DictionaryValueCache::default();
        let meta = c.bind(&mut m, types, value).unwrap();
        assert_eq!(c.bind(&mut m, types, value), Some(meta));
        assert_eq!(m.read_u64(meta - 8).unwrap(), bridge_vwt);
        assert_eq!(m.read_u64(meta).unwrap(), 0x200);
        assert_eq!(m.read_u64(meta + 16).unwrap(), key);
        assert_eq!(m.read_u64(meta + 24).unwrap(), value);
        assert_eq!(m.read_u64(meta + 32).unwrap(), hashable);
        let desc = m.read_u64(meta + 8).unwrap();
        assert!(descriptor_name(&m, desc, "Dictionary"));
        assert_eq!(m.read_u32(desc + 16).unwrap(), 0);
        assert_eq!(m.read_u32(desc + 20).unwrap(), 1);
        assert_eq!(m.read_u32(desc + 24).unwrap(), 5);
        assert_eq!(rel(&m, desc + 56), Some(hash_proto));
        let any = wineglass_runtime::swift_existential::bind_inline_opaque(&mut m, None).unwrap();
        let any_dict = c.bind(&mut m, types, any).unwrap();
        assert_ne!(any_dict, meta);
        assert_eq!(c.bind(&mut m, types, any), Some(any_dict));
        assert_eq!(m.read_u64(any_dict - 8).unwrap(), bridge_vwt);
        assert_eq!(m.read_u64(any_dict + 24).unwrap(), any);
        // Lookup uses imported full Any metadata identity and actual certified
        // address point. A fake lookalike or wrong symbol cannot bind.
        let a = StubArgs {
            name: "swift_getTypeByMangledNameInContext",
            args: [0; 8],
            fp: [0; 8],
            call_site: 0,
            guest_pc: 0,
            on_main_thread: true,
            sp: 0,
            all_regs: [0; 31],
            addr_names: std::sync::Arc::new(HashMap::from([
                (types.source, "_$sSDMn".into()),
                (key, "_$sSSN".into()),
                (hashable, "_$sSSSHsWP".into()),
                (bridge_vwt, "_$sBbWV".into()),
                (any - 8, "_$sypN".into()),
            ])),
        };
        assert_eq!(c.bind_any(&a, &mut m), Some(any_dict));
        m.write_u32(any + 12, 1).unwrap();
        assert_eq!(c.bind_any(&a, &mut m), None);
        m.write_u32(value_vwt + 80, 7).unwrap();
        assert_eq!(c.bind(&mut m, types, value), None);
    }
}
