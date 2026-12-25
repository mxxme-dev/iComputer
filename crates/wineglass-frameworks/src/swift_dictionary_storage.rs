//! Scoped native Swift Dictionary tail storage for the validated specialization
//! String : WeakContainer<HeartbeatStorage>, String:String, String:Any and
//! AnyHashable(String):Any. Swift 5.10 DictionaryStorage.swift,
//! HashTable.swift, Metadata.h and the compiler-emitted callers define the ABI.
//! SDK resize/copy allocates an EMPTY storage; guest callers migrate elements.
//! This local model deliberately omits ObjC dispatch/resilient instantiation.
//! Until tail ARC deinitialization is available, allocations are bounded pinned
//! objects; they are never reported as uniquely owned or falsely destroyed.
use super::{stub_handler, GuestCallbackResult, GuestMemory, StubOutcome, StubRegistry};
mod bridge;
mod value;
use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
};
pub(super) use value::{dictionary_value_types, DictionaryValueCache, DictionaryValueTypes};
use wineglass_runtime::stubs::{StubArgs, StubHandler};

const DESCRIPTOR: &str = "_$ss18_DictionaryStorageCMn";
const RESIZE: &str =
    "_$ss18_DictionaryStorageC6resize8original8capacity4moveAByxq_Gs05__RawaB0C_SiSbtFZ";
const COPY: &str = "_$ss18_DictionaryStorageC4copy8originalAByxq_Gs05__RawaB0C_tFZ";
const ALLOCATE: &str = "_$ss18_DictionaryStorageC8allocate8capacityAByxq_GSi_tFZ";
const PINNED: u64 = 0x80000004ffffffff;
const MAX_BUCKETS: u64 = 16384;
const MAX_STORAGE: usize = 256;
const MAX_BYTES: u64 = 16 * 1024 * 1024;
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct Layout {
    scale: u8,
    buckets: u64,
    words: u64,
    capacity: u64,
    keys: u64,
    values: u64,
    key_stride: u64,
    value_stride: u64,
    size: u64,
}
impl Layout {
    #[cfg(test)]
    fn scale(scale: u8) -> Option<Self> {
        Self::scale_with(scale, 8)
    }
    fn scale_with(scale: u8, value_stride: u64) -> Option<Self> {
        Self::scale_typed(scale, 16, value_stride)
    }
    fn scale_typed(scale: u8, key_stride: u64, value_stride: u64) -> Option<Self> {
        let buckets = 1u64.checked_shl(scale.into())?;
        if buckets > MAX_BUCKETS
            || !matches!(key_stride, 8 | 16 | 40)
            || !matches!(value_stride, 8 | 16 | 32)
        {
            return None;
        }
        let words = (buckets + 63) / 64;
        // Header 64 bytes, bitmap words, aligned typed keys and values.
        let keys = 64 + 8 * words;
        let values = keys + key_stride * buckets;
        Some(Self {
            scale,
            buckets,
            words,
            capacity: 3 * buckets / 4,
            keys,
            values,
            key_stride,
            value_stride,
            size: values + value_stride * buckets,
        })
    }
    #[cfg(test)]
    fn capacity(request: u64) -> Option<Self> {
        Self::capacity_with(request, 8)
    }
    fn capacity_with(request: u64, value_stride: u64) -> Option<Self> {
        Self::capacity_typed(request, 16, value_stride)
    }
    fn capacity_typed(request: u64, key_stride: u64, value_stride: u64) -> Option<Self> {
        if request > MAX_BUCKETS {
            return None;
        }
        let n = request.max(1);
        let buckets = ((4 * n + 2) / 3)
            .max(n + 1)
            .max(2)
            .checked_next_power_of_two()?;
        Self::scale_typed(buckets.trailing_zeros() as u8, key_stride, value_stride)
    }
    fn filler(self) -> u64 {
        if self.buckets < 64 {
            u64::MAX << self.buckets
        } else {
            0
        }
    }
}
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
struct Types {
    source: u64,
    key: u64,
    value: u64,
    hashable: u64,
    reference_vwt: u64,
}
#[derive(Clone, Copy)]
struct Allocation {
    meta: u64,
    layout: Layout,
}
#[derive(Default)]
struct State {
    metadata: HashMap<Types, u64>,
    allocations: HashMap<u64, Allocation>,
    bytes: u64,
}
fn imported(a: &StubArgs, p: u64, n: &str) -> bool {
    a.addr_names
        .get(&p)
        .is_some_and(|s| s.strip_prefix('_').unwrap_or(s) == n.strip_prefix('_').unwrap_or(n))
}
fn named(a: &StubArgs, name: &str, valid: impl Fn(u64) -> bool) -> Option<u64> {
    let mut matched = a
        .addr_names
        .keys()
        .copied()
        .filter(|&p| imported(a, p, name) && valid(p));
    let p = matched.next()?;
    if matched.next().is_some() {
        None
    } else {
        Some(p)
    }
}
fn rel(m: &GuestMemory, p: u64) -> Option<u64> {
    let d = m.read_u32(p).ok()? as i32 as i64;
    if d == 0 {
        None
    } else {
        p.checked_add_signed(d)
    }
}
fn put_rel(m: &mut GuestMemory, p: u64, t: u64) -> Option<()> {
    let d = i32::try_from(i128::from(t) - i128::from(p)).ok()?;
    if d == 0 {
        return None;
    }
    m.write_u32(p, d as u32).ok()
}
fn key_valid(m: &GuestMemory, p: u64) -> bool {
    m.read_u64(p).ok() == Some(0x200)
        && p.checked_sub(8)
            .and_then(|v| m.read_u64(v).ok())
            .is_some_and(|w| {
                m.read_u64(w + 64).ok() == Some(16)
                    && m.read_u64(w + 72).ok() == Some(16)
                    && m.read_u32(w + 80).ok() == Some(0x10007)
            })
        && m.read_u64(p + 8)
            .ok()
            .is_some_and(|d| m.read_u32(d).ok() == Some(0x51))
}
fn hash_valid(m: &GuestMemory, p: u64, key: u64) -> bool {
    m.is_mapped(p, 40)
        && m.read_u64(p).ok().is_some_and(|c| {
            m.is_mapped(c, 16)
                && rel(m, c + 4) == m.read_u64(key + 8).ok()
                && rel(m, c + 8) == Some(p)
        })
        && (1..5).all(|i| {
            m.read_u64(p + 8 * i)
                .ok()
                .is_some_and(|f| f != 0 && m.is_mapped(f, 4))
        })
}
fn value_valid(m: &GuestMemory, p: u64) -> bool {
    m.read_u64(p).ok() == Some(0x200)
        && p.checked_sub(8)
            .and_then(|v| m.read_u64(v).ok())
            .is_some_and(|w| {
                m.read_u64(w + 64).ok() == Some(8)
                    && m.read_u64(w + 72).ok() == Some(8)
                    && m.read_u32(w + 80).ok() == Some(0x130007)
                    && m.read_u64(w + 8)
                        .ok()
                        .is_some_and(|f| m.is_image_executable(f))
            })
}
fn any_valid(m: &GuestMemory, value: u64) -> bool {
    wineglass_runtime::swift_existential::is_certified_inline_opaque(m, value)
        && m.read_u64(value).ok() == Some(0x303)
        && m.read_u32(value + 8).ok() == Some(0x80000000)
        && m.read_u32(value + 12).ok() == Some(0)
        && value
            .checked_sub(8)
            .and_then(|p| m.read_u64(p).ok())
            .is_some_and(|w| {
                m.read_u64(w + 64).ok() == Some(32)
                    && m.read_u64(w + 72).ok() == Some(32)
                    && m.read_u32(w + 80).ok() == Some(0x30007)
            })
}
fn descriptor_identity(m: &GuestMemory, d: u64, nominal: &str, module: &str) -> bool {
    let name = |p: u64| rel(m, p.checked_add(8)?).and_then(|v| m.read_cstring(v, 128).ok());
    name(d).as_deref() == Some(nominal)
        && rel(m, d + 4).is_some_and(|p| {
            m.read_u32(p).ok().is_some_and(|f| f & 0x1f == 0) && name(p).as_deref() == Some(module)
        })
}
fn subscriber_key(m: &GuestMemory, key: u64) -> bool {
    m.read_u64(key).ok() == Some(0x201)
        && m.read_u64(key + 8).ok().is_some_and(|d| {
            m.read_u32(d).ok() == Some(0x52)
                && m.read_u32(d + 20).ok() == Some(0)
                && m.read_u32(d + 24).ok() == Some(3)
                && descriptor_identity(m, d, "SessionsSubscriberName", "FirebaseSessions")
        })
        && key
            .checked_sub(8)
            .and_then(|p| m.read_u64(p).ok())
            .is_some_and(|v| {
                m.read_u64(v + 64).ok() == Some(8)
                    && m.read_u64(v + 72).ok() == Some(8)
                    && m.read_u32(v + 80).ok() == Some(7)
                    && m.read_u32(v + 84).ok() == Some(0)
            })
}
fn indirect_rel(m: &GuestMemory, p: u64) -> Option<u64> {
    let d = m.read_u32(p).ok()?;
    if d == 0 {
        return None;
    }
    let t = p.checked_add_signed((d & !1) as i32 as i64)?;
    if d & 1 == 1 {
        m.read_u64(t).ok()
    } else {
        Some(t)
    }
}
fn subscriber_hash_proto(m: &GuestMemory, h: u64, key: u64) -> Option<u64> {
    if !subscriber_key(m, key) || !m.is_mapped(h, 40) {
        return None;
    }
    let d = m.read_u64(key + 8).ok()?;
    let conf = m.read_u64(h).ok()?;
    if rel(m, conf + 4) != Some(d)
        || m.read_u32(conf + 12).ok() != Some(0x30000)
        || m.read_u32(conf + 8).ok() != Some(0)
        || m.read_u32(conf + 16).ok() != Some(4)
    {
        return None;
    }
    let eq = m.read_u64(h + 8).ok()?;
    let ec = m.read_u64(eq).ok()?;
    if rel(m, ec + 4) != Some(d)
        || m.read_u32(ec + 12).ok() != Some(0x30000)
        || m.read_u32(ec + 16).ok() != Some(1)
        || rel(m, ec + 24) != m.read_u64(eq + 8).ok()
        || !m.is_image_executable(m.read_u64(eq + 8).ok()?)
    {
        return None;
    }
    for i in 0..3u64 {
        let f = m.read_u64(h + 16 + i * 8).ok()?;
        if rel(m, conf + 32 + i * 8) != Some(f) || !m.is_image_executable(f) {
            return None;
        }
    }
    indirect_rel(m, conf)
}
fn promise_descriptor(m: &GuestMemory, d: u64) -> bool {
    m.read_u32(d).ok() == Some(0x800000d0)
        && m.read_u32(d + 28).ok() == Some(13)
        && m.read_u32(d + 32).ok() == Some(3)
        && m.read_u32(d + 36).ok() == Some(1)
        && descriptor_identity(m, d, "Promise", "Promises")
}
fn promise_value(m: &GuestMemory, p: u64) -> bool {
    m.is_mapped(p, 104)
        && m.read_u32(p + 40).ok() == Some(2)
        && m.read_u32(p + 48).ok() == Some(24)
        && m.read_u32(p + 56).ok() == Some(128)
        && m.read_u32(p + 60).ok() == Some(24)
        && m.read_u64(p + 64)
            .ok()
            .is_some_and(|d| promise_descriptor(m, d))
        && m.read_u64(p + 80)
            .ok()
            .is_some_and(|v| m.is_empty_tuple_metadata(v))
        && m.read_u64(p + 88).ok() == Some(16)
        && p.checked_sub(8)
            .and_then(|v| m.read_u64(v).ok())
            .is_some_and(|v| m.is_native_swift_vwt(v))
        && m.read_u64(p + 96)
            .ok()
            .is_some_and(|v| m.is_image_executable(v))
}
fn key_stride(m: &GuestMemory, types: Types) -> Option<u64> {
    if key_valid(m, types.key) {
        Some(16)
    } else if subscriber_key(m, types.key) {
        Some(8)
    } else if super::swift_any_hashable::valid_metadata(m, types.key, types.hashable)
        && any_valid(m, types.value)
    {
        Some(40)
    } else {
        None
    }
}
fn value_stride(m: &GuestMemory, types: Types) -> Option<u64> {
    if subscriber_key(m, types.key) {
        return promise_value(m, types.value).then_some(8);
    }
    if types.value == types.key && key_valid(m, types.key) {
        Some(16)
    } else if value_valid(m, types.value) {
        Some(8)
    } else if any_valid(m, types.value) {
        Some(32)
    } else {
        None
    }
}
fn bind_metadata(m: &mut GuestMemory, types: Types) -> Option<u64> {
    if key_stride(m, types).is_none()
        || value_stride(m, types).is_none()
        || !m.is_native_swift_vwt(types.reference_vwt)
    {
        return None;
    }
    let (swift_module, hash_proto) = if subscriber_key(m, types.key) {
        let proto = subscriber_hash_proto(m, types.hashable, types.key)?;
        (rel(m, proto + 4)?, proto)
    } else if super::swift_any_hashable::valid_metadata(m, types.key, types.hashable) {
        (
            rel(m, m.read_u64(types.key + 8).ok()? + 4)?,
            rel(m, m.read_u64(types.hashable).ok()?)?,
        )
    } else {
        if !hash_valid(m, types.hashable, types.key) {
            return None;
        }
        (
            rel(m, m.read_u64(types.key + 8).ok()? + 4)?,
            rel(m, m.read_u64(types.hashable).ok()?)?,
        )
    };
    if m.read_u32(hash_proto).ok() != Some(0x30043) {
        return None;
    }
    let base = m.allocate_scratch(4096)?;
    let result = (|| {
        let meta = base + 0x100;
        let descriptor = base + 0x200;
        let name = base + 0x300;
        let generic_key = base + 0x340;
        m.write_bytes(name, b"_DictionaryStorage\0").ok()?;
        m.write_bytes(generic_key, b"x\0").ok()?;
        // Local class metadata, native ref VWT, but no ObjC ISA/superclass or
        // actual SDK generic instantiation function. Only our checked native
        // storage routines consume it; ObjC/class dispatch remains unsupported.
        m.write_u64(meta - 16, 0).ok()?;
        m.write_u64(meta - 8, types.reference_vwt).ok()?;
        m.write_u64(meta, 0).ok()?;
        m.write_u32(meta + 40, 2).ok()?;
        m.write_u32(meta + 48, 64).ok()?;
        m.write_u32(meta + 52, 7).ok()?;
        m.write_u32(meta + 56, 120).ok()?;
        m.write_u32(meta + 60, 16).ok()?;
        m.write_u64(meta + 64, descriptor).ok()?;
        for (off, p) in [(80, types.key), (88, types.value), (96, types.hashable)] {
            m.write_u64(meta + off, p).ok()?;
        }
        // Nominal generic descriptor with the real two type parameters and
        // Key:Hashable requirement. Generic runtime allocation and reflection
        // are absent; no fake pattern, metadata accessor or superclass.
        m.write_u32(descriptor, 0xd0).ok()?;
        put_rel(m, descriptor + 4, swift_module)?;
        put_rel(m, descriptor + 8, name)?;
        m.write_u32(descriptor + 24, 2).ok()?;
        m.write_u32(descriptor + 28, 13).ok()?;
        m.write_u32(descriptor + 32, 3).ok()?;
        // Generic context header at +44: instantiation cache and pattern (nil),
        // NumParams=2, NumRequirements=1, NumKeyArguments=3, flags=0.
        m.write_u32(descriptor + 52, 0x00010002).ok()?;
        m.write_u32(descriptor + 56, 3).ok()?;
        m.write_bytes(descriptor + 60, &[0x80, 0x80, 0, 0]).ok()?;
        m.write_u32(descriptor + 64, 0x80).ok()?;
        put_rel(m, descriptor + 68, generic_key)?;
        put_rel(m, descriptor + 72, hash_proto)?;
        Some(meta)
    })();
    if result.is_none() {
        m.release_scratch(base);
    }
    result
}
#[derive(Clone, Copy)]
struct PromiseIdentity {
    descriptor: u64,
    accessor: u64,
    void: u64,
}
fn identify_promise(
    a: &StubArgs,
    m: &GuestMemory,
    addr: u64,
    name: &[u8],
) -> Option<PromiseIdentity> {
    if name.len() != 9 || name[0] != 2 || &name[5..] != b"yytG" {
        return None;
    }
    let descriptor = m.read_u64(rel(m, addr.checked_add(1)?)?).ok()?;
    if !promise_descriptor(m, descriptor) {
        return None;
    }
    let accessor = rel(m, descriptor + 12)?;
    if !m.is_image_executable(accessor) {
        return None;
    }
    let void = named(a, "wineglass_swift_void_metadata_address_point", |p| {
        m.is_empty_tuple_metadata(p)
    })?;
    Some(PromiseIdentity {
        descriptor,
        accessor,
        void,
    })
}
fn promise_callback<F>(id: PromiseIdentity, done: F) -> super::GuestCallback
where
    F: Fn(u64, &mut GuestMemory) -> GuestCallbackResult + Send + Sync + 'static,
{
    super::GuestCallback::new(
        id.accessor,
        [0, id.void, 0, 0, 0, 0, 0, 0],
        move |ret, m| {
            let p = ret.x[0];
            if ret.x[1] != 0
                || !promise_value(m, p)
                || m.read_u64(p + 64).ok() != Some(id.descriptor)
                || m.read_u64(p + 80).ok() != Some(id.void)
            {
                return GuestCallbackResult::Fail("Promise compiler metadata");
            }
            done(p, m)
        },
    )
}
fn lookup_subscriber_dictionary(
    state: &Arc<Mutex<State>>,
    a: &StubArgs,
    m: &GuestMemory,
    name: &[u8],
) -> Option<StubOutcome> {
    if name.len() != 21
        || name[0] != 2
        || name[5] != b'y'
        || name[6] != 2
        || name[11] != 2
        || &name[16..] != b"yytGG"
    {
        return None;
    }
    let source = m.read_u64(rel(m, a.args[0].checked_add(1)?)?).ok()?;
    if !imported(a, source, DESCRIPTOR) {
        return None;
    }
    let enum_desc = m.read_u64(rel(m, a.args[0].checked_add(7)?)?).ok()?;
    let id = identify_promise(a, m, a.args[0].checked_add(11)?, &name[11..20])?;
    let reference_vwt = named(a, "_$sBoWV", |p| m.is_native_swift_vwt(p))?;
    let st = state.clone();
    super::swift_subscriber_set::lookup_subscriber_with(a, m, enum_desc, move |key, hashable, m| {
        if !subscriber_key(m, key) || subscriber_hash_proto(m, hashable, key).is_none() {
            return GuestCallbackResult::Fail("subscriber dictionary key witness");
        }
        let st = st.clone();
        GuestCallbackResult::Call(promise_callback(id, move |value, m| {
            let types = Types {
                source,
                key,
                value,
                hashable,
                reference_vwt,
            };
            let mut st = st.lock().unwrap();
            if let Some(&meta) = st.metadata.get(&types) {
                return GuestCallbackResult::Return(meta);
            }
            let Some(meta) = bind_metadata(m, types) else {
                return GuestCallbackResult::Fail("subscriber DictionaryStorage metadata");
            };
            st.metadata.insert(types, meta);
            GuestCallbackResult::Return(meta)
        }))
    })
}
// Exact compiler symbolic spelling for _DictionaryStorage<String, Any>:
// indirect nominal descriptor (0x02 + rel32), then ySSypG. The same canonical
// specialization may already have been instantiated by NSDictionary bridging.
// Resolve its genuine imported String/Any/hash/reference witnesses and reuse
// the shared storage ledger rather than supplying a second incompatible type.
fn lookup_string_any(
    state: &Arc<Mutex<State>>,
    a: &StubArgs,
    m: &mut GuestMemory,
    name: &[u8],
) -> Option<StubOutcome> {
    if name.len() != 11 || name[0] != 2 || &name[5..] != b"ySSypG" {
        return None;
    }
    let source = m.read_u64(rel(m, a.args[0].checked_add(1)?)?).ok()?;
    if !imported(a, source, DESCRIPTOR) || !m.is_mapped(source, 4) {
        return None;
    }
    let Some(key) = named(a, "_$sSSN", |p| key_valid(m, p)) else {
        return Some(fail("String metadata unavailable"));
    };
    let Some(hashable) = named(a, "_$sSSSHsWP", |p| hash_valid(m, p, key)) else {
        return Some(fail("String Hashable unavailable"));
    };
    // The exported `$sypN` is the metadata header, and the actual address
    // point consumed by generic arguments follows its VWT pointer at +8.
    let Some(any_header) = named(a, "_$sypN", |p| {
        p.checked_add(8).is_some_and(|meta| any_valid(m, meta))
    }) else {
        return Some(fail("certified Any metadata unavailable"));
    };
    let value = any_header.checked_add(8)?;
    let Some(reference_vwt) = named(a, "_$sBoWV", |p| m.is_native_swift_vwt(p)) else {
        return Some(fail("native reference witness unavailable"));
    };
    let types = Types {
        source,
        key,
        value,
        hashable,
        reference_vwt,
    };
    let mut st = state.lock().unwrap();
    if let Some(&meta) = st.metadata.get(&types) {
        return Some(StubOutcome::Return(meta));
    }
    let Some(meta) = bind_metadata(m, types) else {
        return Some(fail("String:Any DictionaryStorage metadata unsupported"));
    };
    st.metadata.insert(types, meta);
    eprintln!("[wineglass:swift] DictionaryStorage<String,Any> verified metadata");
    Some(StubOutcome::Return(meta))
}

// Exact compiler symbolic spelling for _DictionaryStorage<AnyHashable, Any>:
// indirect nominal descriptor, y, indirect AnyHashable nominal, ypG. Only
// the certified String-backed AnyHashable representation is supported by the
// key witnesses. Preserve one actual typed storage identity per tuple.
fn lookup_any_hashable_any(
    state: &Arc<Mutex<State>>,
    a: &StubArgs,
    m: &mut GuestMemory,
    name: &[u8],
) -> Option<StubOutcome> {
    if name.len() != 14 || name[0] != 2 || name[5] != b'y' || name[6] != 2 || &name[11..] != b"ypG"
    {
        return None;
    }
    let source = m.read_u64(rel(m, a.args[0].checked_add(1)?)?).ok()?;
    let key_desc = m.read_u64(rel(m, a.args[0].checked_add(7)?)?).ok()?;
    if !imported(a, source, DESCRIPTOR)
        || !m.is_mapped(source, 4)
        || !imported(a, key_desc, "_$ss11AnyHashableVMn")
        || !m.is_mapped(key_desc, 4)
    {
        return None;
    }
    let Some(key) = named(a, "_$ss11AnyHashableVN", |p| {
        super::swift_any_hashable::valid_key(a, m, p) && m.read_u64(p + 8).ok() == Some(key_desc)
    }) else {
        return Some(fail("certified AnyHashable metadata unavailable"));
    };
    let Some(hashable) = named(a, "_$ss11AnyHashableVSHsWP", |p| {
        super::swift_any_hashable::valid_hash(a, m, key, p)
    }) else {
        return Some(fail("certified AnyHashable Hashable unavailable"));
    };
    let Some(any_header) = named(a, "_$sypN", |p| {
        p.checked_add(8).is_some_and(|meta| any_valid(m, meta))
    }) else {
        return Some(fail("certified Any metadata unavailable"));
    };
    let value = any_header.checked_add(8)?;
    let Some(reference_vwt) = named(a, "_$sBoWV", |p| m.is_native_swift_vwt(p)) else {
        return Some(fail("native reference witness unavailable"));
    };
    let types = Types {
        source,
        key,
        value,
        hashable,
        reference_vwt,
    };
    let mut st = state.lock().unwrap();
    if let Some(&meta) = st.metadata.get(&types) {
        return Some(StubOutcome::Return(meta));
    }
    let Some(meta) = bind_metadata(m, types) else {
        return Some(fail(
            "AnyHashable:Any DictionaryStorage metadata unsupported",
        ));
    };
    st.metadata.insert(types, meta);
    eprintln!("[wineglass:swift] DictionaryStorage<AnyHashable,Any> verified metadata");
    Some(StubOutcome::Return(meta))
}

fn lookup(
    state: &Arc<Mutex<State>>,
    a: &StubArgs,
    m: &GuestMemory,
    name: &[u8],
) -> Option<StubOutcome> {
    // Exact shape: indirect _DictionaryStorage, y SS (String), actual
    // WeakContainer<HeartbeatStorage> symbolic suffix, final generic G.
    if name.len() != 21 || name[0] != 2 || &name[5..8] != b"ySS" || name[20] != b'G' {
        return None;
    }
    let source = m.read_u64(rel(m, a.args[0].checked_add(1)?)?).ok()?;
    if !imported(a, source, DESCRIPTOR) {
        return None;
    }
    let Some(key) = named(a, "_$sSSN", |p| key_valid(m, p)) else {
        return Some(fail("String metadata unavailable"));
    };
    let Some(hashable) = named(a, "_$sSSSHsWP", |p| hash_valid(m, p, key)) else {
        return Some(fail("String Hashable unavailable"));
    };
    let Some(reference_vwt) = named(a, "_$sBoWV", |p| m.is_native_swift_vwt(p)) else {
        return Some(fail("native reference value witnesses unavailable"));
    };
    let st = state.clone();
    super::swift_weak_optional::lookup_container_with(
        m,
        a.args[0] + 8,
        &name[8..20],
        move |value, m| {
            let types = Types {
                source,
                key,
                value,
                hashable,
                reference_vwt,
            };
            let mut st = st.lock().unwrap();
            if let Some(&meta) = st.metadata.get(&types) {
                return GuestCallbackResult::Return(meta);
            }
            let Some(meta) = bind_metadata(m, types) else {
                return GuestCallbackResult::Fail("DictionaryStorage metadata unsupported");
            };
            st.metadata.insert(types, meta);
            GuestCallbackResult::Return(meta)
        },
    )
}
fn fail(why: &str) -> StubOutcome {
    eprintln!("[wineglass:swift] DictionaryStorage unsupported: {why}");
    StubOutcome::Exit(134)
}
fn empty(m: &GuestMemory, a: &StubArgs, p: u64) -> bool {
    imported(a, p, "__swiftEmptyDictionarySingleton")
        && m.is_mapped(p, 72)
        && m.read_u64(p + 8).ok() == Some(PINNED)
        && m.read_u64(p + 16).ok() == Some(0)
        && m.read_u64(p + 24).ok() == Some(0)
        && m.read_u64(p + 32).ok() == Some(0)
        && m.read_u64(p + 64).ok() == Some(!1)
}
fn validate(m: &GuestMemory, p: u64, allocation: Allocation) -> Option<(u64, u32, u64)> {
    let l = allocation.layout;
    if !m.is_mapped(p, l.size)
        || m.read_u64(p).ok() != Some(allocation.meta)
        || m.read_u64(p + 8).ok() != Some(PINNED)
        || m.read_u64(p + 24).ok() != Some(l.capacity)
        || m.read_u32(p + 32).ok()? & 0xff != u32::from(l.scale)
        || m.read_u64(p + 48).ok() != Some(p + l.keys)
        || m.read_u64(p + 56).ok() != Some(p + l.values)
    {
        return None;
    }
    let count = m.read_u64(p + 16).ok()?;
    if count > l.capacity {
        return None;
    }
    let mut occupied = 0u64;
    for i in 0..l.words {
        let bits = m.read_u64(p + 64 + 8 * i).ok()?;
        let filler = l.filler();
        if bits & filler != filler {
            return None;
        }
        occupied += u64::from((bits & !filler).count_ones());
    }
    if count != occupied {
        return None;
    }
    Some((count, m.read_u32(p + 36).ok()?, m.read_u64(p + 40).ok()?))
}
fn allocate(
    st: &mut State,
    m: &mut GuestMemory,
    meta: u64,
    l: Layout,
    copy: Option<(u32, u64)>,
) -> Option<u64> {
    if st.allocations.len() >= MAX_STORAGE || st.bytes.checked_add(l.size)? > MAX_BYTES {
        return None;
    }
    let p = m.allocate_scratch(l.size)?;
    let det = std::env::var("SWIFT_DETERMINISTIC_HASHING").ok().as_deref() == Some("1");
    // Per-table seed exactly follows Swift: pointer unless deterministic.
    // For the mutation age we use a fresh address-derived value; exact Swift
    // ObjectIdentifier.hashValue can be substituted by the shared Hasher.
    let (age, seed) = copy.unwrap_or((
        ((p >> 12) as u32).wrapping_mul(0x9e3779b9),
        if det { l.scale.into() } else { p },
    ));
    let valid = (|| {
        for (off, v) in [
            (0, meta),
            (8, PINNED),
            (16, 0),
            (24, l.capacity),
            (40, seed),
            (48, p + l.keys),
            (56, p + l.values),
        ] {
            m.write_u64(p + off, v).ok()?;
        }
        m.write_u32(p + 32, l.scale.into()).ok()?;
        m.write_u32(p + 36, age).ok()?;
        for i in 0..l.words {
            m.write_u64(p + 64 + 8 * i, l.filler()).ok()?;
        }
        Some(())
    })();
    if valid.is_none() {
        m.release_scratch(p);
        return None;
    }
    st.allocations.insert(p, Allocation { meta, layout: l });
    st.bytes += l.size;
    eprintln!(
        "[wineglass:swift] DictionaryStorage pinned allocation size={} capacity={} scale={}",
        l.size, l.capacity, l.scale
    );
    Some(p)
}
#[derive(Clone, Copy)]
enum Operation {
    Resize,
    Copy,
    Allocate,
}
fn operation(st: &mut State, a: &StubArgs, m: &mut GuestMemory, op: Operation) -> StubOutcome {
    let meta = a.all_regs[20];
    let Some((&types, _)) = st.metadata.iter().find(|(_, v)| **v == meta) else {
        return fail("unrecognized specialization metadata");
    };
    let Some(key_stride) = key_stride(m, types) else {
        return fail("invalid specialization key layout");
    };
    let Some(stride) = value_stride(m, types) else {
        return fail("invalid specialization value layout");
    };
    let mut copy_args = None;
    let l = match op {
        Operation::Allocate => Layout::capacity_typed(a.args[0], key_stride, stride),
        Operation::Resize | Operation::Copy => {
            let old = a.args[0];
            let (old_l, age, seed) = if empty(m, a, old) {
                (Layout::scale_typed(0, key_stride, stride).unwrap(), 0, 0)
            } else {
                let Some(&record) = st.allocations.get(&old) else {
                    return fail("unknown original storage");
                };
                if record.meta != meta {
                    return fail("wrong original storage type");
                }
                let Some((_, age, seed)) = validate(m, old, record) else {
                    return fail("corrupted original storage");
                };
                (record.layout, age, seed)
            };
            if matches!(op, Operation::Copy) {
                copy_args = Some((age, seed));
                Some(old_l)
            } else {
                if a.args[2] > 1 || a.args[1] < old_l.capacity {
                    return fail("invalid resize request");
                }
                Layout::capacity_typed(a.args[1], key_stride, stride)
            }
        }
    };
    let Some(l) = l else {
        return fail("requested capacity exceeds safe limit");
    };
    // The guest owns migration: copy/move contents later, then may clear old
    // occupancy/count. Never alter original storage in these allocation calls.
    let Some(p) = allocate(st, m, meta, l, copy_args) else {
        return fail("pinned storage allocation budget");
    };
    // ObjectIdentifier(storage).hashValue is the seed-zero UInt64 hash of
    // its actual address. Reuse the registered Swift Hasher and process key.
    if copy_args.is_none() {
        if let Some(hash) = named(a, "_$ss6HasherV5_hash4seed_S2i_s6UInt64VtFZ", |p| {
            m.is_mapped(p, 4)
        }) {
            return StubOutcome::GuestCallback(super::GuestCallback::new(
                hash,
                [0, p, 0, 0, 0, 0, 0, 0],
                move |ret, m| {
                    if m.write_u32(p + 36, ret.x[0] as u32).is_err() {
                        return GuestCallbackResult::Fail("DictionaryStorage age update");
                    }
                    GuestCallbackResult::Return(p)
                },
            ));
        }
        eprintln!("[wineglass:swift] DictionaryStorage uses address-derived index age (Hasher import unavailable)");
    }
    StubOutcome::Return(p)
}
fn previous(
    h: &Option<StubHandler>,
    a: &StubArgs,
    m: &mut GuestMemory,
    o: &mut Vec<u8>,
) -> StubOutcome {
    h.as_ref()
        .map_or_else(|| StubOutcome::Return(0), |h| (h.lock().unwrap())(a, m, o))
}
pub(super) fn install(reg: &mut StubRegistry, framework: Arc<Mutex<crate::FrameworkState>>) {
    let st = Arc::new(Mutex::new(State::default()));
    bridge::install(reg, framework, st.clone());
    let prior = reg.registered_handler("swift_getTypeByMangledNameInContext");
    let cache = st.clone();
    reg.register(
        "swift_getTypeByMangledNameInContext",
        stub_handler(move |a, m, o| {
            if let Some(name) = usize::try_from(a.args[1])
                .ok()
                .filter(|n| matches!(*n, 9 | 11 | 14 | 21))
                .and_then(|n| m.read_bytes(a.args[0], n).ok())
            {
                if let Some(id) = identify_promise(a, m, a.args[0], &name) {
                    return StubOutcome::GuestCallback(promise_callback(id, |p, _| {
                        GuestCallbackResult::Return(p)
                    }));
                }
                if let Some(result) = lookup_string_any(&cache, a, m, &name) {
                    return result;
                }
                if let Some(result) = lookup_any_hashable_any(&cache, a, m, &name) {
                    return result;
                }
                if let Some(result) = lookup_subscriber_dictionary(&cache, a, m, &name) {
                    return result;
                }
                if let Some(result) = lookup(&cache, a, m, &name) {
                    return result;
                }
            }
            previous(&prior, a, m, o)
        }),
    );
    for (name, op) in [
        (RESIZE, Operation::Resize),
        (COPY, Operation::Copy),
        (ALLOCATE, Operation::Allocate),
    ] {
        let st = st.clone();
        reg.register(
            name,
            stub_handler(move |a, m, _| operation(&mut st.lock().unwrap(), a, m, op)),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn typed_eight_byte_key_storage_separates_keys_values_and_bitmap() {
        let l = Layout::capacity_typed(3, 8, 8).unwrap();
        assert_eq!(
            (l.buckets, l.capacity, l.keys, l.values, l.size),
            (4, 3, 72, 104, 136)
        );
        let mut st = State::default();
        let mut m = GuestMemory::new();
        let p = allocate(&mut st, &mut m, 0x1000, l, Some((5, 7))).unwrap();
        m.write_u64(p + l.keys + 8, 2).unwrap();
        m.write_u64(p + l.values + 8, 0x1234).unwrap();
        m.write_u64(p + 64, !0xf | 2).unwrap();
        m.write_u64(p + 16, 1).unwrap();
        assert_eq!(m.read_u64(p + l.keys + 8).unwrap(), 2);
        assert_eq!(m.read_u64(p + l.values + 8).unwrap(), 0x1234);
        assert_eq!(validate(&m, p, st.allocations[&p]), Some((1, 5, 7)));
        assert!(Layout::capacity_typed(1, 4, 8).is_none());
    }

    #[test]
    fn layout_and_tail_allocation_are_real_and_preserve_original() {
        for (request, buckets, capacity) in [
            (0, 2, 1),
            (1, 2, 1),
            (2, 4, 3),
            (3, 4, 3),
            (4, 8, 6),
            (48, 64, 48),
            (49, 128, 96),
        ] {
            let l = Layout::capacity(request).unwrap();
            assert_eq!((l.buckets, l.capacity), (buckets, capacity));
            assert_eq!(l.keys, 64 + 8 * l.words);
            assert_eq!(l.values, l.keys + 16 * l.buckets);
            assert_eq!(l.size, l.values + 8 * l.buckets);
        }
        assert!(Layout::capacity(u64::MAX).is_none());
        let mut st = State::default();
        let mut m = GuestMemory::new();
        let meta = 0x1000;
        let l = Layout::capacity(1).unwrap();
        let old = allocate(&mut st, &mut m, meta, l, Some((123, 456))).unwrap();
        let rec = st.allocations[&old];
        assert_eq!(m.read_u64(old + 64).unwrap(), !3);
        assert_eq!(validate(&m, old, rec), Some((0, 123, 456)));
        m.write_u64(old + 64, !2).unwrap();
        m.write_u64(old + 16, 1).unwrap();
        m.write_u64(old + l.keys, 0xabc).unwrap();
        assert_eq!(validate(&m, old, rec), Some((1, 123, 456)));
        let new = allocate(&mut st, &mut m, meta, Layout::capacity(4).unwrap(), None).unwrap();
        assert_ne!(old, new);
        assert_eq!(m.read_u64(new + 16).unwrap(), 0);
        assert_eq!(m.read_u64(new + 64).unwrap(), !255);
        assert_eq!(m.read_u64(old + l.keys).unwrap(), 0xabc);
        assert_eq!(validate(&m, old, rec), Some((1, 123, 456)));
        m.write_u64(old + 16, 2).unwrap();
        assert!(validate(&m, old, rec).is_none());
    }
}
