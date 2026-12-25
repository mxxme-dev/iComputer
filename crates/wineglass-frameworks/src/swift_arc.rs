//! Opt-in native Swift reference counting for certified guest class objects.
//! Uncertified metadata and legacy Foundation/Objective-C/immortal handles retain
//! the existing pinned compatibility behavior. No generic metadata is fabricated.
mod weak;
use super::{stub_handler, GuestMemory, StubOutcome, StubRegistry};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use wineglass_runtime::stubs::{GuestCallback, GuestCallbackResult, StubArgs, StubHandler};

const INITIAL_RC: u64 = 3;
const DEINITING: u64 = 1 << 32;
const MAX_COUNT: u32 = 1 << 30;
const MAX_OBJECTS: usize = 4096;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Phase {
    Live,
    Deiniting,
    DeallocCalled,
}
#[derive(Clone, Copy, Debug)]
struct Object {
    metadata: u64,
    destroyer: u64,
    size: u64,
    mask: u64,
    phase: Phase,
    side: Option<u64>,
}
#[derive(Default)]
struct State {
    objects: HashMap<u64, Object>,
    sides: HashMap<u64, weak::Side>,
}

fn imported(a: &StubArgs, addr: u64, name: &str) -> bool {
    a.addr_names.get(&addr).is_some_and(|n| n.as_str() == name)
}
fn certify(a: &StubArgs, m: &GuestMemory) -> Option<Object> {
    let [metadata, size, mask, ..] = a.args;
    // Fully initialized, non-tail-allocated native Swift class metadata only.
    if metadata == 0
        || metadata % 8 != 0
        || !(16..=1024 * 1024).contains(&size)
        || mask > 4095
        || !(mask + 1).is_power_of_two()
    {
        return None;
    }
    let destroyer = m.read_u64(metadata.checked_sub(16)?).ok()?;
    if !m.is_image_executable(destroyer) {
        return None;
    }
    let vwt = m.read_u64(metadata.checked_sub(8)?).ok()?;
    if !m.is_native_swift_vwt(vwt) {
        return None;
    }
    // Darwin class metadata rodata low bits indicate Swift legacy/stable layout.
    if m.read_u64(metadata.checked_add(32)?).ok()? & 3 == 0 {
        return None;
    }
    let descriptor = m.read_u64(metadata.checked_add(64)?).ok()?;
    if descriptor == 0 || m.read_u32(descriptor).ok()? & 0x1f != 0x10 {
        return None;
    }
    if m.read_u32(metadata.checked_add(44)?).ok()? != 0
        || m.read_u32(metadata.checked_add(48)?).ok()? as u64 != size
    {
        return None;
    }
    let b = m.read_bytes(metadata.checked_add(52)?, 2).ok()?;
    if u16::from_le_bytes([b[0], b[1]]) as u64 != mask {
        return None;
    }
    // Pure native SwiftObject root rather than a foreign Objective-C superclass.
    let mut root = metadata;
    for _ in 0..16 {
        let next = m.read_u64(root.checked_add(8)?).ok()?;
        if imported(a, next, "_OBJC_CLASS_$__TtCs12_SwiftObject") {
            return Some(Object {
                metadata,
                destroyer,
                size,
                mask,
                phase: Phase::Live,
                side: None,
            });
        }
        if next == 0
            || next == root
            || next % 8 != 0
            || m.read_u64(next.checked_add(32)?).ok()? & 3 == 0
        {
            return None;
        }
        root = next;
    }
    None
}
fn refcount_addr(m: &GuestMemory, p: u64, obj: Object) -> Option<u64> {
    let header = p.checked_add(8)?;
    let bits = m.read_u64(header).ok()?;
    match obj.side {
        Some(side) if bits == weak::SIDE_MARK | (side >> 3) && m.read_u64(side).ok()? == p => {
            side.checked_add(16)
        }
        None if bits >> 63 == 0 => Some(header),
        _ => None,
    }
}
fn count(m: &GuestMemory, p: u64, obj: Object) -> Option<u32> {
    let bits = m.read_u64(refcount_addr(m, p, obj)?).ok()?;
    if bits & 0x80000001ffffffff != INITIAL_RC {
        return None;
    }
    Some(((bits >> 33) as u32) + 1)
}
fn set_count(m: &mut GuestMemory, p: u64, obj: Object, n: u32) -> Option<()> {
    if n == 0 || n > MAX_COUNT {
        return None;
    }
    m.write_u64(
        refcount_addr(m, p, obj)?,
        INITIAL_RC | (u64::from(n - 1) << 33),
    )
    .ok()
}
fn fail(operation: &str) -> StubOutcome {
    eprintln!("[wineglass:swift] native ARC rejected: {operation}");
    StubOutcome::Exit(134)
}
fn previous(
    handler: &Option<StubHandler>,
    a: &StubArgs,
    m: &mut GuestMemory,
    out: &mut Vec<u8>,
    default: u64,
) -> StubOutcome {
    handler.as_ref().map_or_else(
        || StubOutcome::Return(default),
        |h| (h.lock().unwrap())(a, m, out),
    )
}
fn allocate(state: &mut State, m: &mut GuestMemory, obj: Object) -> Option<u64> {
    if state.objects.len() >= MAX_OBJECTS {
        return None;
    }
    let p = m.allocate_scratch(obj.size)?;
    if p & obj.mask != 0
        || m.write_u64(p, obj.metadata).is_err()
        || m.write_u64(p + 8, INITIAL_RC).is_err()
    {
        m.release_scratch(p);
        return None;
    }
    state.objects.insert(p, obj);
    Some(p)
}
fn retain(
    state: &Arc<Mutex<State>>,
    m: &mut GuestMemory,
    p: u64,
    n: u32,
    trying: bool,
) -> Option<StubOutcome> {
    let s = state.lock().unwrap();
    let obj = *s.objects.get(&p)?;
    if obj.phase != Phase::Live {
        return Some(if trying {
            StubOutcome::Return(0)
        } else {
            fail("retain non-live object")
        });
    }
    let Some(next) = count(m, p, obj).and_then(|v| v.checked_add(n)) else {
        return Some(fail("retain count"));
    };
    if set_count(m, p, obj, next).is_none() {
        return Some(fail("retain header"));
    }
    Some(StubOutcome::Return(p))
}
fn release(
    state: &Arc<Mutex<State>>,
    m: &mut GuestMemory,
    p: u64,
    n: u32,
    result: u64,
) -> Option<StubOutcome> {
    let mut s = state.lock().unwrap();
    let obj = *s.objects.get(&p)?;
    if obj.phase != Phase::Live {
        return Some(fail("release non-live object"));
    }
    let Some(current) = count(m, p, obj) else {
        return Some(fail("release count"));
    };
    if n > current {
        return Some(fail("overrelease"));
    }
    if n < current {
        if set_count(m, p, obj, current - n).is_none() {
            return Some(fail("release header"));
        }
        return Some(StubOutcome::Return(result));
    }
    let Some(rc_addr) = refcount_addr(m, p, obj) else {
        return Some(fail("deinit header address"));
    };
    if m.write_u64(rc_addr, INITIAL_RC | DEINITING).is_err() {
        return Some(fail("deinit header"));
    }
    s.objects.get_mut(&p).unwrap().phase = Phase::Deiniting;
    drop(s);
    let st = state.clone();
    // Swift heap destroyer is swiftcc context x20, not the C argument x0.
    // The full caller context is restored by GuestCallback on return.
    Some(StubOutcome::GuestCallback(
        GuestCallback::new(obj.destroyer, [0; 8], move |_, m| {
            let mut s = st.lock().unwrap();
            let Some(obj) = s.objects.get(&p).copied() else {
                return GuestCallbackResult::Fail("missing native ARC deinit record");
            };
            if obj.phase != Phase::DeallocCalled {
                return GuestCallbackResult::Fail("native destructor returned without dealloc");
            }
            if weak::free_object(&mut s, m, p, obj).is_none() {
                return GuestCallbackResult::Fail("native weak lifetime finalization failed");
            }
            GuestCallbackResult::Return(result)
        })
        .with_swift_context(p),
    ))
}
fn dealloc(
    state: &Arc<Mutex<State>>,
    m: &mut GuestMemory,
    p: u64,
    size: u64,
    mask: u64,
    uninitialized: bool,
) -> Option<StubOutcome> {
    let mut s = state.lock().unwrap();
    let obj = *s.objects.get(&p)?;
    if size != obj.size || mask != obj.mask {
        return Some(fail("dealloc size/alignment"));
    }
    if uninitialized {
        if obj.phase != Phase::Live || count(m, p, obj) != Some(1) {
            return Some(fail("uninitialized dealloc state"));
        }
        if weak::free_object(&mut s, m, p, obj).is_none() {
            return Some(fail("uninitialized weak lifetime finalization"));
        }
    } else {
        if obj.phase != Phase::Deiniting
            || refcount_addr(m, p, obj).and_then(|addr| m.read_u64(addr).ok())
                != Some(INITIAL_RC | DEINITING)
        {
            return Some(fail("dealloc without last release"));
        }
        s.objects.get_mut(&p)?.phase = Phase::DeallocCalled;
    }
    Some(StubOutcome::Return(0))
}

pub(super) fn install(reg: &mut StubRegistry) {
    if std::env::var("WINEGLASS_NATIVE_SWIFT_ARC").ok().as_deref() != Some("1") {
        return;
    }
    install_enabled(reg);
}
fn install_enabled(reg: &mut StubRegistry) {
    let state = Arc::new(Mutex::new(State::default()));
    {
        let st = state.clone();
        let prev = reg.registered_handler("swift_allocObject");
        reg.register(
            "swift_allocObject",
            stub_handler(move |a, m, out| {
                let Some(obj) = certify(a, m) else {
                    return previous(&prev, a, m, out, 0);
                };
                allocate(&mut st.lock().unwrap(), m, obj)
                    .map_or_else(|| fail("allocation capacity"), StubOutcome::Return)
            }),
        );
    }
    for (name, multiple) in [
        ("swift_retain", false),
        ("swift_retain_n", true),
        ("swift_nonatomic_retain", false),
        ("swift_nonatomic_retain_n", true),
        ("swift_unknownObjectRetain", false),
        ("swift_unknownObjectRetain_n", true),
        ("swift_nonatomic_unknownObjectRetain", false),
        ("swift_nonatomic_unknownObjectRetain_n", true),
        ("swift_bridgeObjectRetain", false),
        ("swift_bridgeObjectRetain_n", true),
        ("swift_nonatomic_bridgeObjectRetain", false),
        ("swift_nonatomic_bridgeObjectRetain_n", true),
        ("objc_retain", false),
        ("objc_retainAutoreleasedReturnValue", false),
    ] {
        let st = state.clone();
        let prev = reg.registered_handler(name);
        reg.register(
            name,
            stub_handler(move |a, m, out| {
                retain(
                    &st,
                    m,
                    a.args[0],
                    if multiple { a.args[1] as u32 } else { 1 },
                    false,
                )
                .unwrap_or_else(|| previous(&prev, a, m, out, 0))
            }),
        );
    }
    for (name, multiple, return_pointer) in [
        ("swift_release", false, false),
        ("swift_release_n", true, true),
        ("swift_nonatomic_release", false, false),
        ("swift_nonatomic_release_n", true, false),
        ("swift_unknownObjectRelease", false, false),
        ("swift_unknownObjectRelease_n", true, false),
        ("swift_nonatomic_unknownObjectRelease", false, false),
        ("swift_nonatomic_unknownObjectRelease_n", true, false),
        ("swift_bridgeObjectRelease", false, false),
        ("swift_bridgeObjectRelease_n", true, false),
        ("swift_nonatomic_bridgeObjectRelease", false, false),
        ("swift_nonatomic_bridgeObjectRelease_n", true, false),
        ("objc_release", false, false),
    ] {
        let st = state.clone();
        let prev = reg.registered_handler(name);
        reg.register(
            name,
            stub_handler(move |a, m, out| {
                let result = if return_pointer { a.args[0] } else { 0 };
                release(
                    &st,
                    m,
                    a.args[0],
                    if multiple { a.args[1] as u32 } else { 1 },
                    result,
                )
                .unwrap_or_else(|| previous(&prev, a, m, out, 0))
            }),
        );
    }
    for n in 0..=28usize {
        for (prefix, releasing) in [("objc_retain_x", false), ("objc_release_x", true)] {
            let name = format!("{prefix}{n}");
            let st = state.clone();
            let prev = reg.registered_handler(&name);
            reg.register(
                &name,
                stub_handler(move |a, m, out| {
                    let obj = a.all_regs[n];
                    (if releasing {
                        release(&st, m, obj, 1, 0)
                    } else {
                        retain(&st, m, obj, 1, false)
                    })
                    .unwrap_or_else(|| previous(&prev, a, m, out, if releasing { 0 } else { obj }))
                }),
            );
        }
    }
    for (name, uninitialized) in [
        ("swift_deallocObject", false),
        ("swift_deallocClassInstance", false),
        ("swift_deallocUninitializedObject", true),
    ] {
        let st = state.clone();
        let prev = reg.registered_handler(name);
        reg.register(
            name,
            stub_handler(move |a, m, out| {
                dealloc(&st, m, a.args[0], a.args[1], a.args[2], uninitialized)
                    .unwrap_or_else(|| previous(&prev, a, m, out, 0))
            }),
        );
    }
    {
        let st = state.clone();
        let prev = reg.registered_handler("swift_tryRetain");
        reg.register(
            "swift_tryRetain",
            stub_handler(move |a, m, out| {
                retain(&st, m, a.args[0], 1, true).unwrap_or_else(|| previous(&prev, a, m, out, 0))
            }),
        );
    }
    for (name, unique) in [
        ("swift_retainCount", false),
        ("swift_isUniquelyReferenced_nonNull_native", true),
        ("swift_isUniquelyReferenced_nonNull", true),
    ] {
        let st = state.clone();
        let prev = reg.registered_handler(name);
        reg.register(
            name,
            stub_handler(move |a, m, out| {
                let tracked = st.lock().unwrap().objects.get(&a.args[0]).copied();
                match tracked {
                    Some(obj) if obj.phase == Phase::Live => match count(m, a.args[0], obj) {
                        Some(n) => StubOutcome::Return(if unique {
                            u64::from(n == 1)
                        } else {
                            u64::from(n)
                        }),
                        None => fail("count query"),
                    },
                    Some(_) => StubOutcome::Return(0),
                    None => previous(&prev, a, m, out, 0),
                }
            }),
        );
    }
    {
        let st = state.clone();
        let prev = reg.registered_handler("swift_isDeallocating");
        reg.register(
            "swift_isDeallocating",
            stub_handler(move |a, m, out| {
                let tracked = st.lock().unwrap().objects.get(&a.args[0]).copied();
                tracked.map_or_else(
                    || previous(&prev, a, m, out, 0),
                    |obj| StubOutcome::Return(u64::from(obj.phase != Phase::Live)),
                )
            }),
        );
    }
    // Until the separate algorithms for unowned references and ObjC
    // autorelease pools exist, do not pretend to retain certified tracked
    // objects through such operations: fail explicitly rather than release early.
    for name in [
        "swift_unownedRetain",
        "swift_unownedRetain_n",
        "swift_unownedRelease",
        "swift_unownedRelease_n",
        "swift_unownedRetainStrong",
        "swift_unownedRetainStrongAndRelease",
        "swift_setDeallocating",
        "objc_autorelease",
        "objc_autoreleaseReturnValue",
        "objc_retainAutorelease",
        "objc_retainAutoreleaseReturnValue",
    ] {
        let st = state.clone();
        let prev = reg.registered_handler(name);
        reg.register(
            name,
            stub_handler(move |a, m, out| {
                if st.lock().unwrap().objects.contains_key(&a.args[0]) {
                    fail("unsupported native ownership operation")
                } else {
                    previous(&prev, a, m, out, 0)
                }
            }),
        );
    }
    weak::install(reg, &state);
    // ObjC-specific weak storage is not the Swift native weak ABI.
    for name in ["objc_initWeak", "objc_storeWeak"] {
        let st = state.clone();
        let prev = reg.registered_handler(name);
        reg.register(
            name,
            stub_handler(move |a, m, out| {
                if st.lock().unwrap().objects.contains_key(&a.args[1]) {
                    fail("unsupported weak ownership operation")
                } else {
                    previous(&prev, a, m, out, 0)
                }
            }),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_loader_certified_native_metadata_is_accepted() {
        let mut m = GuestMemory::new();
        m.map_region(0x10000, 0x1000);
        m.map_region(0x20000, 0x1000);
        m.map_region(0x30000, 0x1000);
        m.map_region(0x40000, 0x1000);
        let meta = 0x10100;
        m.write_u64(meta - 16, 0x20000).unwrap();
        m.write_u64(meta - 8, 0x30000).unwrap();
        m.write_u64(meta + 8, 0x50000).unwrap();
        m.write_u64(meta + 32, 0x10002).unwrap();
        m.write_u32(meta + 48, 24).unwrap();
        m.write_bytes(meta + 52, &[7, 0]).unwrap();
        m.write_u64(meta + 64, 0x40000).unwrap();
        m.write_u32(0x40000, 0x10).unwrap();
        let a = StubArgs {
            name: "swift_allocObject",
            args: [meta, 24, 7, 0, 0, 0, 0, 0],
            fp: [0; 8],
            call_site: 0,
            guest_pc: 0,
            on_main_thread: true,
            sp: 0,
            all_regs: [0; 31],
            addr_names: Arc::new(HashMap::from([(
                0x50000,
                "_OBJC_CLASS_$__TtCs12_SwiftObject".into(),
            )])),
        };
        assert!(certify(&a, &m).is_none());
        m.mark_image_executable(0x20000, 0x1000);
        assert!(certify(&a, &m).is_none());
        m.mark_native_swift_vwt(0x30000);
        assert!(certify(&a, &m).is_some());
        m.write_u32(meta + 48, 0).unwrap();
        assert!(certify(&a, &m).is_none());
    }
    #[test]
    fn inline_counts_and_last_release_are_exact() {
        let mut m = GuestMemory::new();
        let st = Arc::new(Mutex::new(State::default()));
        let obj = Object {
            metadata: 0x10000,
            destroyer: 0x20000,
            size: 24,
            mask: 7,
            phase: Phase::Live,
            side: None,
        };
        let p = allocate(&mut st.lock().unwrap(), &mut m, obj).unwrap();
        assert_eq!(m.read_u64(p + 8).unwrap(), 3);
        assert!(matches!(retain(&st,&mut m,p,2,false),Some(StubOutcome::Return(v)) if v==p));
        assert_eq!(count(&m, p, st.lock().unwrap().objects[&p]), Some(3));
        assert_eq!(release(&st, &mut m, p, 2, 0), Some(StubOutcome::Return(0)));
        assert_eq!(count(&m, p, st.lock().unwrap().objects[&p]), Some(1));
        assert_eq!(release(&st, &mut m, p, 2, 0), Some(StubOutcome::Exit(134)));
        assert!(matches!(
            release(&st, &mut m, p, 1, 0),
            Some(StubOutcome::GuestCallback(_))
        ));
        assert_eq!(m.read_u64(p + 8).unwrap(), 3 | DEINITING);
        assert_eq!(
            retain(&st, &mut m, p, 1, true),
            Some(StubOutcome::Return(0))
        );
        assert_eq!(
            dealloc(&st, &mut m, p, 16, 7, false),
            Some(StubOutcome::Exit(134))
        );
        assert_eq!(
            dealloc(&st, &mut m, p, 24, 7, false),
            Some(StubOutcome::Return(0))
        );
        assert_eq!(release(&st, &mut m, p, 1, 0), Some(StubOutcome::Exit(134)));
        assert!(retain(&st, &mut m, 0xdead, 1, false).is_none());
    }
    #[test]
    fn uninitialized_dealloc_requires_single_owner() {
        let mut m = GuestMemory::new();
        let st = Arc::new(Mutex::new(State::default()));
        let obj = Object {
            metadata: 0x10000,
            destroyer: 0x20000,
            size: 24,
            mask: 7,
            phase: Phase::Live,
            side: None,
        };
        let p = allocate(&mut st.lock().unwrap(), &mut m, obj).unwrap();
        assert_eq!(
            dealloc(&st, &mut m, p, 24, 7, true),
            Some(StubOutcome::Return(0))
        );
        assert!(!m.is_mapped(p, 16));
        assert!(dealloc(&st, &mut m, p, 24, 7, true).is_none());
    }
}
