//! Scoped Set<the actual FirebaseSessions SessionsSubscriberName enum>
//! and native Set storage. Uses compiler-emitted resilient Equatable/Hashable
//! witnesses and real POD64 enum metadata. Stdlib Set ABI layout is modeled,
//! not generic reflection or fabricated witness methods.
use crate::{
    stub_handler, GuestCallback, GuestCallbackResult, GuestMemory, StubOutcome, StubRegistry,
};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use wineglass_runtime::stubs::{StubArgs, StubHandler};

type Names = HashMap<u64, String>;
const PINNED: u64 = 0x80000004ffffffff;
const DESCRIPTOR: &str = "_$ss11_SetStorageCMn";
const LOOKUP: &str = "swift_getTypeByMangledNameInContext";
const RESIZE: &str = "_$ss11_SetStorageC6resize8original8capacity4moveAByxGs05__RawaB0C_SiSbtFZ";
const COPY: &str = "_$ss11_SetStorageC4copy8originalAByxGs05__RawaB0C_tFZ";
const ALLOCATE: &str = "_$ss11_SetStorageC8allocate8capacityAByxGSi_tFZ";
fn rel(m: &GuestMemory, p: u64) -> Option<u64> {
    let d = m.read_u32(p).ok()? as i32 as i64;
    (d != 0).then(|| p.checked_add_signed(d)).flatten()
}
fn indirect(m: &GuestMemory, p: u64) -> Option<u64> {
    let d = m.read_u32(p).ok()?;
    if d == 0 {
        return None;
    }
    let q = p.checked_add_signed((d & !1) as i32 as i64)?;
    if d & 1 == 1 {
        m.read_u64(q).ok()
    } else {
        Some(q)
    }
}
fn name(m: &GuestMemory, d: u64) -> Option<String> {
    m.read_cstring(rel(m, d.checked_add(8)?)?, 128).ok()
}
fn named(n: &Names, p: u64, s: &str) -> bool {
    n.get(&p)
        .is_some_and(|v| v.trim_start_matches('_') == s.trim_start_matches('_'))
}
fn exact_symbol(n: &Names, s: &str, valid: impl Fn(u64) -> bool) -> Option<u64> {
    let mut found = n.keys().copied().filter(|&p| named(n, p, s) && valid(p));
    let p = found.next()?;
    found.next().is_none().then_some(p)
}
fn enum_desc(m: &GuestMemory, d: u64) -> bool {
    if m.read_u32(d).ok() != Some(0x52)
        || name(m, d).as_deref() != Some("SessionsSubscriberName")
        || m.read_u32(d + 20).ok() != Some(0)
        || m.read_u32(d + 24).ok() != Some(3)
    {
        return false;
    }
    rel(m, d + 4).is_some_and(|p| {
        m.read_u32(p).ok().is_some_and(|f| f & 0x1f == 0)
            && name(m, p).as_deref() == Some("FirebaseSessions")
    })
}
fn atomic_desc(m: &GuestMemory, d: u64) -> bool {
    if m.read_u32(d).ok() != Some(0x800000d0) || name(m, d).as_deref() != Some("AtomicBox") {
        return false;
    }
    rel(m, d + 4).is_some_and(|p| {
        m.read_u32(p).ok() == Some(0xc2)
            && rel(m, p + 4).is_some_and(|p| {
                name(m, p).as_deref() == Some("FirebaseSessions")
                    && m.read_u32(p).ok().is_some_and(|f| f & 0x1f == 0)
            })
    })
}
fn enum_meta(m: &GuestMemory, n: &Names, meta: u64, d: u64) -> bool {
    if !enum_desc(m, d)
        || m.read_u64(meta).ok() != Some(0x201)
        || m.read_u64(meta + 8).ok() != Some(d)
    {
        return false;
    }
    meta.checked_sub(8)
        .and_then(|p| m.read_u64(p).ok())
        .is_some_and(|w| {
            named(n, w, "_$sBi64_WV")
                && m.read_u64(w + 64).ok() == Some(8)
                && m.read_u64(w + 72).ok() == Some(8)
                && m.read_u32(w + 80).ok() == Some(7)
                && m.read_u32(w + 84).ok() == Some(0)
        })
}
fn conf_shape(m: &GuestMemory, n: &Names, c: u64, d: u64, hash: bool) -> bool {
    let proto = if hash { "_$sSHMp" } else { "_$sSQMp" };
    let count = if hash { 4 } else { 1 };
    m.read_u32(c + 12).ok() == Some(0x30000)
        && m.read_u32(c + 8).ok() == Some(0)
        && rel(m, c + 4) == Some(d)
        && indirect(m, c).is_some_and(|p| named(n, p, proto))
        && m.read_u32(c + 16).ok() == Some(count)
        && m.read_u32(c + 20 + count as u64 * 8).ok() == Some(0x10000)
        && m.read_u32(c + 24 + count as u64 * 8).ok() == Some(0)
}
fn conformances(m: &GuestMemory, n: &Names, d: u64) -> Option<(u64, u64)> {
    // Actual file-backed __swift5_proto index populated by the loader.
    // Validate identities and exact descriptor shape rather than guessing
    // adjacent addresses or scanning unrelated guest memory.
    let mut eq = None;
    let mut hash = None;
    for &c in m.swift_conformance_descriptors() {
        for (want, slot) in [(false, &mut eq), (true, &mut hash)] {
            if conf_shape(m, n, c, d, want) {
                if slot.replace(c).is_some() {
                    return None;
                }
            }
        }
    }
    Some((eq?, hash?))
}
fn methods(m: &GuestMemory, n: &Names, eq: u64, hash: u64) -> Option<(u64, [u64; 3])> {
    // Swift resilient witness pairs: actual requirement symbol identity and
    // executable compiler implementation. Base protocol entry is a symbolic
    // accessor ref (kind7) to the real guest Equatable witness cache helper.
    if !indirect(m, eq + 20).is_some_and(|p| named(n, p, "_$sSQ2eeoiySbx_xtFZTq"))
        || !indirect(m, hash + 20).is_some_and(|p| named(n, p, "_$sSHSQTb"))
    {
        return None;
    }
    let eq_fn = rel(m, eq + 24)?;
    let base = rel(m, hash + 24)?;
    if m.read_bytes(base, 1).ok()?.as_slice() != [7]
        || !rel(m, base + 1).is_some_and(|p| m.is_image_executable(p))
    {
        return None;
    }
    let mut f = [0; 3];
    for (i, s) in [
        "_$sSH9hashValueSivgTq",
        "_$sSH4hash4intoys6HasherVz_tFTq",
        "_$sSH13_rawHashValue4seedS2i_tFTq",
    ]
    .iter()
    .enumerate()
    {
        let r = hash + 28 + i as u64 * 8;
        if !indirect(m, r).is_some_and(|p| named(n, p, s)) {
            return None;
        }
        f[i] = rel(m, r + 4)?;
    }
    if !m.is_image_executable(eq_fn) || !f.iter().all(|&p| m.is_image_executable(p)) {
        return None;
    }
    Some((eq_fn, f))
}
#[derive(Default)]
struct State {
    strings: crate::swift_immutable_strings::Cache,
    witness: HashMap<u64, (u64, u64)>,
    set: HashMap<u64, u64>,
    storage: HashMap<u64, u64>,
    allocated: HashMap<u64, (u64, Layout)>,
}
impl State {
    fn witnesses(&mut self, m: &mut GuestMemory, n: &Names, meta: u64) -> Option<(u64, u64)> {
        let d = m.read_u64(meta + 8).ok()?;
        if !enum_meta(m, n, meta, d) {
            return None;
        }
        if let Some(&v) = self.witness.get(&meta) {
            return Some(v);
        }
        let (eq, hash) = conformances(m, n, d)?;
        let (eq_fn, h) = methods(m, n, eq, hash)?;
        if self.witness.len() >= 8 {
            return None;
        }
        let p = m.allocate_scratch(128)?;
        let q = p + 32;
        for (a, v) in [
            (p, eq),
            (p + 8, eq_fn),
            (q, hash),
            (q + 8, p),
            (q + 16, h[0]),
            (q + 24, h[1]),
            (q + 32, h[2]),
        ] {
            m.write_u64(a, v).ok()?;
        }
        let v = (p, q);
        self.witness.insert(meta, v);
        Some(v)
    }
}
/// Invoke actual compiler enum accessor and runtime Hashable lookup (our
/// resilient-witness hook materializes real compiler functions, shared cache).
pub(super) fn lookup_subscriber_with<F>(
    a: &StubArgs,
    m: &GuestMemory,
    d: u64,
    completion: F,
) -> Option<StubOutcome>
where
    F: Fn(u64, u64, &mut GuestMemory) -> GuestCallbackResult + Send + Sync + 'static,
{
    if !enum_desc(m, d) {
        return None;
    }
    let names = a.addr_names.clone();
    let accessor = rel(m, d + 12)?;
    if !m.is_image_executable(accessor) {
        return Some(StubOutcome::Exit(134));
    }
    let (_, hash) = conformances(m, &names, d)?;
    let get = exact_symbol(&names, "swift_getWitnessTable", |_| true)?;
    let completion = Arc::new(completion);
    Some(StubOutcome::GuestCallback(GuestCallback::new(
        accessor,
        [0; 8],
        move |ret, m| {
            let meta = ret.x[0];
            if ret.x[1] != 0 || !enum_meta(m, &names, meta, d) {
                return GuestCallbackResult::Fail("subscriber enum POD64 metadata");
            }
            let completion = completion.clone();
            GuestCallbackResult::Call(GuestCallback::new(
                get,
                [hash, meta, 0, 0, 0, 0, 0, 0],
                move |ret, m| {
                    let h = ret.x[0];
                    if m.read_u64(h).ok() != Some(hash) {
                        return GuestCallbackResult::Fail("subscriber Hashable witness");
                    }
                    completion(meta, h, m)
                },
            ))
        },
    )))
}
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct Layout {
    scale: u8,
    buckets: u64,
    words: u64,
    capacity: u64,
    elements: u64,
    size: u64,
}
impl Layout {
    fn scale(scale: u8) -> Option<Self> {
        let buckets = 1u64.checked_shl(scale.into())?;
        if buckets > 1024 {
            return None;
        }
        let words = (buckets + 63) / 64;
        let elements = 56 + 8 * words;
        Some(Self {
            scale,
            buckets,
            words,
            capacity: 3 * buckets / 4,
            elements,
            size: elements + 8 * buckets,
        })
    }
    fn capacity(n: u64) -> Option<Self> {
        if n > 768 {
            return None;
        }
        let n = n.max(1);
        let b = ((4 * n + 2) / 3)
            .max(n + 1)
            .max(2)
            .checked_next_power_of_two()?;
        Self::scale(b.trailing_zeros() as u8)
    }
    fn filler(self) -> u64 {
        if self.buckets < 64 {
            u64::MAX << self.buckets
        } else {
            0
        }
    }
}
fn bridge_vwt(m: &GuestMemory, n: &Names) -> Option<u64> {
    exact_symbol(n, "_$sBbWV", |p| {
        m.read_u64(p + 64).ok() == Some(8)
            && m.read_u64(p + 72).ok() == Some(8)
            && m.read_u32(p + 80).ok() == Some(0x10007)
            && m.read_u32(p + 84).ok() == Some(1)
            && (0..8).all(|i| {
                m.read_u64(p + 8 * i)
                    .ok()
                    .is_some_and(|v| v != 0 && m.is_mapped(v, 4))
            })
    })
}
impl State {
    fn set_meta(&mut self, m: &mut GuestMemory, n: &Names, element: u64, hash: u64) -> Option<u64> {
        if let Some(&p) = self.set.get(&element) {
            return Some(p);
        }
        let w = bridge_vwt(m, n)?;
        let p = m.allocate_scratch(128)? + 16;
        // Set is a frozen single BridgeObject word, with actual element and
        // hash witness. Unavailable SDK nominal descriptor intentionally nil.
        for (off, v) in [(0, 0x200), (8, 0), (16, element), (24, hash), (32, 0)] {
            m.write_u64(p + off, v).ok()?;
        }
        m.write_u64(p - 8, w).ok()?;
        self.set.insert(element, p);
        Some(p)
    }
    fn storage_meta(
        &mut self,
        m: &mut GuestMemory,
        n: &Names,
        element: u64,
        hash: u64,
    ) -> Option<u64> {
        if let Some(&p) = self.storage.get(&element) {
            return Some(p);
        }
        let w = exact_symbol(n, "_$sBoWV", |p| m.is_native_swift_vwt(p))?;
        let p = m.allocate_scratch(256)? + 16;
        // Tail storage is pinned and used solely by checked specialized Set
        // allocator/copy/resize. No fictional nominal class ISA or destroyer.
        m.write_u64(p - 8, w).ok()?;
        m.write_u32(p + 40, 2).ok()?;
        m.write_u32(p + 48, 56).ok()?;
        m.write_u32(p + 52, 7).ok()?;
        m.write_u64(p + 80, element).ok()?;
        m.write_u64(p + 88, hash).ok()?;
        self.storage.insert(element, p);
        Some(p)
    }
    fn allocate(
        &mut self,
        m: &mut GuestMemory,
        meta: u64,
        l: Layout,
        copy: Option<(u32, u64)>,
    ) -> Option<u64> {
        if self.allocated.len() >= 256 {
            return None;
        }
        let p = m.allocate_scratch(l.size)?;
        let (age, seed) = copy.unwrap_or((
            ((p >> 12) as u32).wrapping_mul(0x9e3779b9),
            if std::env::var("SWIFT_DETERMINISTIC_HASHING").ok().as_deref() == Some("1") {
                l.scale.into()
            } else {
                p
            },
        ));
        for (off, v) in [
            (0, meta),
            (8, PINNED),
            (16, 0),
            (24, l.capacity),
            (40, seed),
            (48, p + l.elements),
        ] {
            m.write_u64(p + off, v).ok()?;
        }
        m.write_u32(p + 32, l.scale.into()).ok()?;
        m.write_u32(p + 36, age).ok()?;
        for i in 0..l.words {
            m.write_u64(p + 56 + 8 * i, l.filler()).ok()?;
        }
        self.allocated.insert(p, (meta, l));
        Some(p)
    }
}
fn previous(
    p: &Option<StubHandler>,
    a: &StubArgs,
    m: &mut GuestMemory,
    o: &mut Vec<u8>,
) -> StubOutcome {
    p.as_ref()
        .map_or_else(|| StubOutcome::Return(0), |h| (h.lock().unwrap())(a, m, o))
}
fn fail(s: &str) -> StubOutcome {
    eprintln!("[Swift] subscriber Set unsupported: {s}");
    StubOutcome::Exit(134)
}
fn validate(m: &GuestMemory, p: u64, meta: u64, l: Layout) -> Option<(u32, u64)> {
    if !m.is_mapped(p, l.size)
        || m.read_u64(p).ok() != Some(meta)
        || m.read_u64(p + 8).ok() != Some(PINNED)
        || m.read_u64(p + 24).ok() != Some(l.capacity)
        || m.read_u32(p + 32).ok()? & 255 != u32::from(l.scale)
        || m.read_u64(p + 48).ok() != Some(p + l.elements)
    {
        return None;
    }
    let count = m.read_u64(p + 16).ok()?;
    if count > l.capacity {
        return None;
    }
    let mut actual = 0;
    for i in 0..l.words {
        let bits = m.read_u64(p + 56 + i * 8).ok()?;
        if bits & l.filler() != l.filler() {
            return None;
        }
        for j in 0..64 {
            let idx = i * 64 + j;
            if idx < l.buckets && bits & (1 << j) != 0 {
                // Real enum has three discriminants, each is a POD64 slot.
                if m.read_u64(p + l.elements + idx * 8).ok()? > 2 {
                    return None;
                }
                actual += 1;
            }
        }
    }
    if actual != count {
        return None;
    }
    Some((m.read_u32(p + 36).ok()?, m.read_u64(p + 40).ok()?))
}
fn empty(m: &GuestMemory, n: &Names, p: u64) -> bool {
    named(n, p, "__swiftEmptySetSingleton")
        && m.is_mapped(p, 64)
        && m.read_u64(p + 8).ok() == Some(PINNED)
        && m.read_u64(p + 16).ok() == Some(0)
        && m.read_u64(p + 24).ok() == Some(0)
        && m.read_u64(p + 32).ok() == Some(0)
        && m.read_u64(p + 48).ok() == Some(1)
        && m.read_u64(p + 56).ok() == Some(!1)
}
fn operation(s: &mut State, a: &StubArgs, m: &mut GuestMemory, op: u8) -> StubOutcome {
    let meta = a.all_regs[20];
    if !s.storage.values().any(|&v| v == meta) {
        return fail("unknown storage specialization");
    }
    let mut copy_args = None;
    let l = if op == 0 {
        Layout::capacity(a.args[0])
    } else {
        let old = a.args[0];
        let (old_l, age, seed) = if empty(m, &a.addr_names, old) {
            (Layout::scale(0).unwrap(), 0, 0)
        } else {
            let Some(&(old_meta, l)) = s.allocated.get(&old) else {
                return fail("unknown original storage");
            };
            if old_meta != meta {
                return fail("different original metadata");
            }
            let Some((age, seed)) = validate(m, old, meta, l) else {
                return fail("invalid original storage");
            };
            (l, age, seed)
        };
        if op == 1 {
            copy_args = Some((age, seed));
            Some(old_l)
        } else {
            if a.args[2] > 1 || a.args[1] < old_l.capacity {
                return fail("invalid resize arguments");
            }
            Layout::capacity(a.args[1])
        }
    };
    let Some(l) = l else { return fail("capacity") };
    let Some(p) = s.allocate(m, meta, l, copy_args) else {
        return fail("allocation");
    };
    // Guest's specialized copy/resize loop performs actual migration, count,
    // hashing and insertion; never fabricate membership or mutate old storage.
    if copy_args.is_none() {
        if let Some(hash) = exact_symbol(
            &a.addr_names,
            "_$ss6HasherV5_hash4seed_S2i_s6UInt64VtFZ",
            |p| m.is_mapped(p, 4),
        ) {
            return StubOutcome::GuestCallback(GuestCallback::new(
                hash,
                [0, p, 0, 0, 0, 0, 0, 0],
                move |ret, m| {
                    if m.write_u32(p + 36, ret.x[0] as u32).is_err() {
                        return GuestCallbackResult::Fail("Set age");
                    }
                    GuestCallbackResult::Return(p)
                },
            ));
        }
    }
    StubOutcome::Return(p)
}
fn description_method(m: &GuestMemory, n: &Names, d: u64) -> Option<u64> {
    let mut found = None;
    for &c in m.swift_conformance_descriptors() {
        if m.read_u32(c + 12).ok() != Some(0x30000)
            || m.read_u32(c + 8).ok() != Some(0)
            || rel(m, c + 4) != Some(d)
            || !indirect(m, c).is_some_and(|p| named(n, p, "_$ss23CustomStringConvertibleMp"))
            || m.read_u32(c + 16).ok() != Some(1)
            || m.read_u32(c + 28).ok() != Some(0x10000)
            || m.read_u32(c + 32).ok() != Some(0)
            || !indirect(m, c + 20)
                .is_some_and(|p| named(n, p, "_$ss23CustomStringConvertibleP11descriptionSSvgTq"))
        {
            continue;
        }
        let method = rel(m, c + 24)?;
        if !m.is_image_executable(method) || found.replace(method).is_some() {
            return None;
        }
    }
    found
}
fn member_slots(s: &State, a: &StubArgs, m: &GuestMemory) -> Option<Vec<u64>> {
    let storage = a.args[0];
    let element = a.args[1];
    let d = m.read_u64(element + 8).ok()?;
    if !enum_meta(m, &a.addr_names, element, d)
        || s.witness.get(&element).map(|p| p.1) != Some(a.args[2])
    {
        return None;
    }
    if empty(m, &a.addr_names, storage) {
        return Some(Vec::new());
    }
    let &(meta, l) = s.allocated.get(&storage)?;
    if s.storage.get(&element) != Some(&meta) {
        return None;
    }
    validate(m, storage, meta, l)?;
    let mut slots = Vec::new();
    for i in 0..l.buckets {
        let bits = m.read_u64(storage + 56 + (i / 64) * 8).ok()?;
        if bits & (1 << (i % 64)) != 0 {
            slots.push(storage + l.elements + i * 8);
        }
    }
    // A three-case enum Set cannot contain duplicates or more than 3 values.
    let mut seen = 0u8;
    for &p in &slots {
        let v = m.read_u64(p).ok()?;
        if v > 2 || seen & (1 << v) != 0 {
            return None;
        }
        seen |= 1 << v;
    }
    Some(slots)
}
fn description_callback(
    state: Arc<Mutex<State>>,
    method: u64,
    slots: Arc<Vec<u64>>,
    index: usize,
    prefix: String,
) -> GuestCallback {
    let slot = slots[index];
    GuestCallback::new(method, [0; 8], move |ret, m| {
        // Swift compiler's actual CustomStringConvertible witness yields each
        // live case's spelling. No inferred labels or placeholder descriptions.
        let Some(text) = crate::swift_url::string_pair(m, ret.x[0], ret.x[1]) else {
            return GuestCallbackResult::Fail("subscriber enum description ABI");
        };
        let mut next = prefix.clone();
        if index != 0 {
            next.push_str(", ");
        }
        next.push_str(&text);
        if index + 1 < slots.len() {
            return GuestCallbackResult::Call(description_callback(
                state.clone(),
                method,
                slots.clone(),
                index + 1,
                next,
            ));
        }
        next.push(']');
        state.lock().unwrap().strings.encode(m, &next).map_or(
            GuestCallbackResult::Fail("Set description string"),
            |(a, b)| GuestCallbackResult::Return2(a, b),
        )
    })
    .with_swift_context(slot)
}
fn description(state: &Arc<Mutex<State>>, a: &StubArgs, m: &mut GuestMemory) -> StubOutcome {
    let mut s = state.lock().unwrap();
    let Some(slots) = member_slots(&s, a, m) else {
        return fail("Set description input");
    };
    if slots.is_empty() {
        return s.strings.encode(m, "[]").map_or_else(
            || fail("Set description string"),
            |(x, y)| StubOutcome::Return2(x, y),
        );
    }
    let Some(d) = m.read_u64(a.args[1] + 8).ok() else {
        return fail("Set description metadata");
    };
    let Some(method) = description_method(m, &a.addr_names, d) else {
        return fail("Set description witness");
    };
    drop(s);
    StubOutcome::GuestCallback(description_callback(
        state.clone(),
        method,
        Arc::new(slots),
        0,
        "[".into(),
    ))
}
pub(super) fn install(reg: &mut StubRegistry) {
    let st = Arc::new(Mutex::new(State::default()));
    let prior = reg.registered_handler("swift_getWitnessTable");
    let cache = st.clone();
    reg.register(
        "swift_getWitnessTable",
        stub_handler(move |a, m, o| {
            let meta = a.args[1];
            if let Some(d) = meta.checked_add(8).and_then(|p| m.read_u64(p).ok()) {
                if enum_meta(m, &a.addr_names, meta, d) {
                    if let Some((eq, hash)) = conformances(m, &a.addr_names, d) {
                        if a.args[0] == eq || a.args[0] == hash {
                            return cache
                                .lock()
                                .unwrap()
                                .witnesses(m, &a.addr_names, meta)
                                .map_or_else(
                                    || fail("resilient conformance binding"),
                                    |(e, h)| {
                                        StubOutcome::Return(if a.args[0] == eq { e } else { h })
                                    },
                                );
                        }
                    }
                }
            }
            previous(&prior, a, m, o)
        }),
    );
    let prior = reg.registered_handler(LOOKUP);
    let cache = st.clone();
    reg.register(
        LOOKUP,
        stub_handler(move |a, m, o| {
            let ptr = a.args[0];
            let len = a.args[1];
            if !matches!(len, 12 | 16) {
                return previous(&prior, a, m, o);
            }
            let Ok(b) = m.read_bytes(ptr, len as usize) else {
                return previous(&prior, a, m, o);
            };
            let (atomic, element) = if len == 16
                && b[0] == 1
                && &b[5..9] == b"yShy"
                && b[9] == 2
                && &b[14..] == b"GG"
            {
                let Some(d) = rel(m, ptr + 1).filter(|&d| atomic_desc(m, d)) else {
                    return previous(&prior, a, m, o);
                };
                let Some(e) = rel(m, ptr + 10).and_then(|p| m.read_u64(p).ok()) else {
                    return previous(&prior, a, m, o);
                };
                (Some(d), e)
            } else if len == 12 && b[0] == 2 && b[5] == b'y' && b[6] == 2 && b[11] == b'G' {
                let Some(source) = rel(m, ptr + 1).and_then(|p| m.read_u64(p).ok()) else {
                    return previous(&prior, a, m, o);
                };
                if !named(&a.addr_names, source, DESCRIPTOR) {
                    return previous(&prior, a, m, o);
                }
                let Some(e) = rel(m, ptr + 7).and_then(|p| m.read_u64(p).ok()) else {
                    return previous(&prior, a, m, o);
                };
                (None, e)
            } else {
                return previous(&prior, a, m, o);
            };
            if !enum_desc(m, element) {
                return previous(&prior, a, m, o);
            }
            let names = a.addr_names.clone();
            let cache = cache.clone();
            lookup_subscriber_with(a, m, element, move |meta, hash, m| {
                let mut s = cache.lock().unwrap();
                if let Some(d) = atomic {
                    let Some(set) = s.set_meta(m, &names, meta, hash) else {
                        return GuestCallbackResult::Fail("Set value metadata");
                    };
                    drop(s);
                    let Some(accessor) = rel(m, d + 12).filter(|&p| m.is_image_executable(p))
                    else {
                        return GuestCallbackResult::Fail("AtomicBox accessor");
                    };
                    GuestCallbackResult::Call(GuestCallback::new(
                        accessor,
                        [0x3f, set, 0, 0, 0, 0, 0, 0],
                        move |ret, m| {
                            let p = ret.x[0];
                            if ret.x[1] != 0x3f
                                || m.read_u64(p + 64).ok() != Some(d)
                                || m.read_u64(p + 80).ok() != Some(set)
                                || m.read_u64(p + 88).ok() != Some(16)
                                || m.read_u64(p + 96).ok() != Some(24)
                                || m.read_u32(p + 48).ok() != Some(32)
                                || !p
                                    .checked_sub(8)
                                    .and_then(|p| m.read_u64(p).ok())
                                    .is_some_and(|p| m.is_native_swift_vwt(p))
                            {
                                return GuestCallbackResult::Fail("AtomicBox compiler layout");
                            }
                            GuestCallbackResult::Return(p)
                        },
                    ))
                } else {
                    s.storage_meta(m, &names, meta, hash).map_or(
                        GuestCallbackResult::Fail("Set storage metadata"),
                        GuestCallbackResult::Return,
                    )
                }
            })
            .unwrap_or_else(|| fail("subscriber metadata/conformance lookup"))
        }),
    );
    let state = st.clone();
    reg.register(
        "_$sSh11descriptionSSvg",
        stub_handler(move |a, m, _| description(&state, a, m)),
    );
    for (n, op) in [(ALLOCATE, 0), (COPY, 1), (RESIZE, 2)] {
        let state = st.clone();
        reg.register(
            n,
            stub_handler(move |a, m, _| operation(&mut state.lock().unwrap(), a, m, op)),
        );
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn resilient_witnesses_use_actual_compiler_methods_and_canonical_base() {
        let mut m = GuestMemory::new();
        m.map_region(0x10000, 0x5000);
        let mut names = HashMap::new();
        let (d, module, meta, vwt, eq, hash) = (
            0x10100u64, 0x10200u64, 0x10300u64, 0x10400u64, 0x11000u64, 0x11028u64,
        );
        fn relative(m: &mut GuestMemory, p: u64, target: u64, indirect: bool) {
            let delta = (target as i64 - p as i64) as u32;
            m.write_u32(p, delta | u32::from(indirect)).unwrap();
        }
        m.write_u32(d, 0x52).unwrap();
        m.write_u32(d + 24, 3).unwrap();
        relative(&mut m, d + 4, module, false);
        relative(&mut m, d + 8, 0x11100, false);
        relative(&mut m, module + 8, 0x11200, false);
        m.write_bytes(0x11100, b"SessionsSubscriberName\0").unwrap();
        m.write_bytes(0x11200, b"FirebaseSessions\0").unwrap();
        m.write_u64(meta - 8, vwt).unwrap();
        m.write_u64(meta, 0x201).unwrap();
        m.write_u64(meta + 8, d).unwrap();
        m.write_u64(vwt + 64, 8).unwrap();
        m.write_u64(vwt + 72, 8).unwrap();
        m.write_u32(vwt + 80, 7).unwrap();
        names.insert(vwt, "_$sBi64_WV".into());
        for (c, count, proto, sym) in [
            (eq, 1u32, 0x12000u64, "_$sSQMp"),
            (hash, 4u32, 0x12020u64, "_$sSHMp"),
        ] {
            names.insert(proto, sym.into());
            relative(&mut m, c, proto, false);
            relative(&mut m, c + 4, d, false);
            m.write_u32(c + 12, 0x30000).unwrap();
            m.write_u32(c + 16, count).unwrap();
            m.write_u32(c + 20 + count as u64 * 8, 0x10000).unwrap();
        }
        let eq_fn = 0x13000u64;
        for (i, (r, sym, f)) in [
            (eq + 20, "_$sSQ2eeoiySbx_xtFZTq", eq_fn),
            (hash + 20, "_$sSHSQTb", 0x13101),
            (hash + 28, "_$sSH9hashValueSivgTq", 0x13010),
            (hash + 36, "_$sSH4hash4intoys6HasherVz_tFTq", 0x13020),
            (hash + 44, "_$sSH13_rawHashValue4seedS2i_tFTq", 0x13030),
        ]
        .into_iter()
        .enumerate()
        {
            let q = 0x12100 + i as u64 * 8;
            names.insert(q, sym.into());
            relative(&mut m, r, q, false);
            relative(&mut m, r + 4, f, false);
        }
        m.write_bytes(0x13101, &[7]).unwrap();
        relative(&mut m, 0x13102, 0x13040, false);
        m.mark_image_executable(0x13000, 0x80);
        // Only genuine loader-indexed descriptors are eligible.
        assert!(conformances(&m, &names, d).is_none());
        m.set_swift_conformance_descriptors(vec![eq, hash]);
        let mut state = State::default();
        let (e, h) = state.witnesses(&mut m, &names, meta).unwrap();
        assert_eq!(m.read_u64(e).unwrap(), eq);
        assert_eq!(m.read_u64(e + 8).unwrap(), eq_fn);
        assert_eq!(m.read_u64(h).unwrap(), hash);
        assert_eq!(m.read_u64(h + 8).unwrap(), e);
        assert_eq!(m.read_u64(h + 16).unwrap(), 0x13010);
        assert_eq!(state.witnesses(&mut m, &names, meta), Some((e, h)));
        // The real empty storage singleton yields the canonical Swift "[]".
        let empty_storage = 0x14000u64;
        for (off, v) in [(8, PINNED), (48, 1), (56, !1)] {
            m.write_u64(empty_storage + off, v).unwrap();
        }
        names.insert(empty_storage, "__swiftEmptySetSingleton".into());
        let desc = 0x11300u64;
        names.insert(0x12180, "_$ss23CustomStringConvertibleMp".into());
        names.insert(
            0x12188,
            "_$ss23CustomStringConvertibleP11descriptionSSvgTq".into(),
        );
        relative(&mut m, desc, 0x12180, false);
        relative(&mut m, desc + 4, d, false);
        m.write_u32(desc + 12, 0x30000).unwrap();
        m.write_u32(desc + 16, 1).unwrap();
        relative(&mut m, desc + 20, 0x12188, false);
        relative(&mut m, desc + 24, 0x13050, false);
        m.write_u32(desc + 28, 0x10000).unwrap();
        m.set_swift_conformance_descriptors(vec![eq, hash, desc]);
        assert_eq!(description_method(&m, &names, d), Some(0x13050));
        let state = Arc::new(Mutex::new(state));
        let mut a = StubArgs {
            name: "_$sSh11descriptionSSvg",
            args: [empty_storage, meta, h, 0, 0, 0, 0, 0],
            fp: [0; 8],
            call_site: 0,
            guest_pc: 0,
            on_main_thread: true,
            sp: 0,
            all_regs: [0; 31],
            addr_names: Arc::new(names.clone()),
        };
        let StubOutcome::Return2(lo, hi) = description(&state, &a, &mut m) else {
            panic!("empty Set description")
        };
        assert_eq!(
            crate::swift_url::string_pair(&m, lo, hi).as_deref(),
            Some("[]")
        );
        // A nonempty Set executes the compiler description witness, never
        // substitutes hardcoded names; malformed member data is rejected.
        let l = Layout::capacity(1).unwrap();
        let storage_meta = 0x14500;
        let p = {
            let mut s = state.lock().unwrap();
            s.storage.insert(meta, storage_meta);
            s.allocate(&mut m, storage_meta, l, None).unwrap()
        };
        m.write_u64(p + 56, !3 | 1).unwrap();
        m.write_u64(p + 16, 1).unwrap();
        m.write_u64(p + l.elements, 1).unwrap();
        a.args[0] = p;
        assert!(matches!(
            description(&state, &a, &mut m),
            StubOutcome::GuestCallback(_)
        ));
        m.write_u64(p + l.elements, 3).unwrap();
        assert_eq!(description(&state, &a, &mut m), StubOutcome::Exit(134));
        m.write_u32(hash + 16, 3).unwrap();
        assert!(conformances(&m, &names, d).is_none());
    }
    #[test]
    fn set_layout_uses_actual_header_bitmap_and_elements() {
        let mut m = GuestMemory::new();
        let mut s = State::default();
        let l = Layout::capacity(1).unwrap();
        assert_eq!((l.scale, l.capacity, l.elements, l.size), (1, 1, 64, 80));
        let p = s.allocate(&mut m, 0x10000, l, None).unwrap();
        assert_eq!(m.read_u64(p + 48).unwrap(), p + 64);
        assert_eq!(m.read_u64(p + 56).unwrap(), !3);
        assert!(validate(&m, p, 0x10000, l).is_some());
        m.write_u64(p + 56, !3 | 1).unwrap();
        m.write_u64(p + 16, 1).unwrap();
        m.write_u64(p + 64, 2).unwrap();
        assert!(validate(&m, p, 0x10000, l).is_some());
        m.write_u64(p + 64, 3).unwrap();
        assert!(validate(&m, p, 0x10000, l).is_none());
    }
}
