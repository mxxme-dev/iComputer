//! Swift native weak references use a one-word, marked pointer to the actual
//! native side-table storage. Only certified ARC objects and nil are handled;
//! unknown Objective-C/non-native storage is left to the existing compatibility
//! handler. Mixed ownership operations fail explicitly.
use super::*;

pub(super) const SIDE_MARK: u64 = 0xc000000000000000;
const WEAK_MARK: u64 = 1;
const WEAK_MASK: u64 = 0x8000000000000001;
const SIDE_SIZE: u64 = 32;
const SIDE_REFCOUNTS: u64 = 16;
const SIDE_WEAK_COUNT: u64 = 24;
const MAX_SIDES: usize = 4096;

#[derive(Clone, Copy, Debug)]
pub(super) struct Side {
    pub(super) object: Option<u64>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Word {
    Nil,
    Native(u64),
    Unknown,
}
fn word(s: &State, raw: u64) -> Word {
    if raw == 0 {
        return Word::Nil;
    }
    if raw & WEAK_MASK == WEAK_MARK {
        let side = raw & !WEAK_MASK;
        if s.sides.contains_key(&side) {
            return Word::Native(side);
        }
    }
    Word::Unknown
}
fn read_word(s: &State, m: &GuestMemory, slot: u64) -> Option<Word> {
    valid_slot(s, m, slot).then(|| word(s, m.read_u64(slot).ok().unwrap_or(u64::MAX)))
}
fn raw(w: Word) -> Option<u64> {
    match w {
        Word::Nil => Some(0),
        Word::Native(side) => Some(side | WEAK_MARK),
        Word::Unknown => None,
    }
}
fn valid_slot(s: &State, m: &GuestMemory, slot: u64) -> bool {
    if slot == 0 || slot % 8 != 0 || !m.is_mapped(slot, 8) {
        return false;
    }
    let Some(end) = slot.checked_add(8) else {
        return false;
    };
    !s.objects.keys().any(|&p| slot < p + 16 && end > p)
        && !s.sides.keys().any(|&p| slot < p + SIDE_SIZE && end > p)
}
fn weak_count(s: &State, m: &GuestMemory, side: u64) -> Option<u32> {
    let v = s.sides.get(&side)?;
    if m.read_u64(side).ok()? != v.object.unwrap_or(0) {
        return None;
    }
    let n = m.read_u32(side + SIDE_WEAK_COUNT).ok()?;
    (n > 0).then_some(n)
}
fn increment(s: &State, m: &mut GuestMemory, side: u64) -> Option<()> {
    let n = weak_count(s, m, side)?.checked_add(1)?;
    m.write_u32(side + SIDE_WEAK_COUNT, n).ok()
}
fn decrement(s: &mut State, m: &mut GuestMemory, side: u64) -> Option<()> {
    let n = weak_count(s, m, side)?;
    // Weak count includes one implicit reference on behalf of the object's
    // unowned lifetime. Do not drop that implicit reference here.
    if n == 1 && s.sides.get(&side)?.object.is_some() {
        return None;
    }
    m.write_u32(side + SIDE_WEAK_COUNT, n - 1).ok()?;
    if n == 1 {
        s.sides.remove(&side);
        m.release_scratch(side);
    }
    Some(())
}
fn ensure_side(s: &mut State, m: &mut GuestMemory, p: u64) -> Option<u64> {
    let obj = *s.objects.get(&p)?;
    if obj.phase != Phase::Live {
        return None;
    }
    if let Some(side) = obj.side {
        return (s.sides.get(&side)?.object == Some(p) && refcount_addr(m, p, obj).is_some())
            .then_some(side);
    }
    if s.sides.len() >= MAX_SIDES {
        return None;
    }
    let inline = m.read_u64(refcount_addr(m, p, obj)?).ok()?;
    count(m, p, obj)?; // validate live inline word before moving it
    let side = m.allocate_scratch(SIDE_SIZE)?;
    // Darwin arm64 release layout from HeapObjectSideTableEntry and
    // alignas(2*sizeof(void*)) SideTableRefCountBits:
    // object +0, refcounts +16, weak u32 +24, total 32 bytes.
    if m.write_u64(side, p).is_err()
        || m.write_u64(side + SIDE_REFCOUNTS, inline).is_err()
        || m.write_u32(side + SIDE_WEAK_COUNT, 1).is_err()
        || m.write_u64(p + 8, SIDE_MARK | (side >> 3)).is_err()
    {
        m.release_scratch(side);
        return None;
    }
    s.sides.insert(side, Side { object: Some(p) });
    s.objects.get_mut(&p)?.side = Some(side);
    Some(side)
}

/// Final deallocation removes the implicit unowned/weak ownership, not the
/// actual weak slots. A side table outlives the object if weak slots remain.
pub(super) fn free_object(s: &mut State, m: &mut GuestMemory, p: u64, obj: Object) -> Option<()> {
    if let Some(side) = obj.side {
        if s.sides.get(&side)?.object != Some(p) || refcount_addr(m, p, obj).is_none() {
            return None;
        }
        let n = weak_count(s, m, side)?;
        m.write_u64(side + SIDE_REFCOUNTS, 1 | DEINITING).ok()?;
        m.write_u64(side, 0).ok()?;
        m.write_u32(side + SIDE_WEAK_COUNT, n - 1).ok()?;
        s.sides.get_mut(&side)?.object = None;
        if n == 1 {
            s.sides.remove(&side);
            m.release_scratch(side);
        }
    }
    s.objects.remove(&p)?;
    m.release_scratch(p);
    Some(())
}

/// Weak initialization/assignment. Nil and deinitializing objects produce a
/// nil slot; uncertified targets retain existing behavior unless mixed with
/// tracked native storage, which we reject explicitly.
fn store_weak(
    s: &mut State,
    m: &mut GuestMemory,
    slot: u64,
    target: u64,
    assign: bool,
) -> Option<StubOutcome> {
    let tracked = target == 0 || s.objects.contains_key(&target);
    let old = if assign {
        let Some(old) = read_word(s, m, slot) else {
            return if tracked {
                Some(fail("weak slot invalid"))
            } else {
                None
            };
        };
        old
    } else {
        Word::Nil
    };
    if !tracked {
        return if matches!(old, Word::Native(_)) {
            Some(fail("mixed native/foreign weak assignment"))
        } else {
            None
        };
    }
    if !valid_slot(s, m, slot) {
        return Some(fail("weak slot invalid"));
    }
    if old == Word::Unknown {
        return if target == 0 {
            None
        } else {
            Some(fail("mixed native/foreign weak assignment"))
        };
    }
    let new = if target == 0 || s.objects.get(&target)?.phase != Phase::Live {
        Word::Nil
    } else {
        let Some(side) = ensure_side(s, m, target) else {
            return Some(fail("weak side allocation"));
        };
        if increment(s, m, side).is_none() {
            return Some(fail("weak retain"));
        }
        Word::Native(side)
    };
    if m.write_u64(slot, raw(new)?).is_err() {
        return Some(fail("weak slot write"));
    }
    if let Word::Native(side) = old {
        if decrement(s, m, side).is_none() {
            return Some(fail("weak release"));
        }
    }
    Some(StubOutcome::Return(slot))
}

fn load_weak(s: &mut State, m: &mut GuestMemory, slot: u64, take: bool) -> Option<StubOutcome> {
    let Some(w) = read_word(s, m, slot) else {
        return None;
    };
    let side = match w {
        Word::Nil => return Some(StubOutcome::Return(0)),
        Word::Native(side) => side,
        Word::Unknown => return None,
    };
    if weak_count(s, m, side).is_none() {
        return Some(fail("weak table invalid"));
    }
    let p = match s.sides.get(&side)?.object {
        Some(p) => {
            let Some(obj) = s.objects.get(&p).copied() else {
                return Some(fail("weak target missing"));
            };
            if obj.phase != Phase::Live {
                0
            } else {
                let Some(next) = count(m, p, obj).and_then(|n| n.checked_add(1)) else {
                    return Some(fail("weak strong load count"));
                };
                if set_count(m, p, obj, next).is_none() {
                    return Some(fail("weak strong load retain"));
                }
                p
            }
        }
        None => 0,
    };
    if take {
        if m.write_u64(slot, 0).is_err() || decrement(s, m, side).is_none() {
            return Some(fail("weak take"));
        }
    }
    Some(StubOutcome::Return(p))
}

fn destroy_weak(s: &mut State, m: &mut GuestMemory, slot: u64) -> Option<StubOutcome> {
    let Some(w) = read_word(s, m, slot) else {
        return None;
    };
    match w {
        Word::Nil => Some(StubOutcome::Return(0)),
        Word::Native(side) => {
            if m.write_u64(slot, 0).is_err() || decrement(s, m, side).is_none() {
                return Some(fail("weak destroy"));
            }
            Some(StubOutcome::Return(0))
        }
        Word::Unknown => None,
    }
}

fn copy_weak(
    s: &mut State,
    m: &mut GuestMemory,
    dst: u64,
    src: u64,
    take: bool,
    assign: bool,
) -> Option<StubOutcome> {
    let Some(new) = read_word(s, m, src) else {
        return None;
    };
    if !valid_slot(s, m, dst) {
        return if matches!(new, Word::Native(_) | Word::Nil) {
            Some(fail("weak destination invalid"))
        } else {
            None
        };
    }
    if dst == src {
        return if new == Word::Unknown {
            None
        } else if assign {
            Some(StubOutcome::Return(dst))
        } else {
            Some(fail("weak overlapping initialization"))
        };
    }
    let old = if assign {
        read_word(s, m, dst)?
    } else {
        Word::Nil
    };
    if new == Word::Unknown || old == Word::Unknown {
        return if matches!(new, Word::Native(_)) || matches!(old, Word::Native(_)) {
            Some(fail("mixed native/foreign weak copy"))
        } else {
            None
        };
    }
    if let Word::Native(side) = new {
        if weak_count(s, m, side).is_none() {
            return Some(fail("weak source invalid"));
        }
        if !take && increment(s, m, side).is_none() {
            return Some(fail("weak copy retain"));
        }
    }
    if m.write_u64(dst, raw(new)?).is_err() {
        return Some(fail("weak copy write"));
    }
    if take && m.write_u64(src, 0).is_err() {
        return Some(fail("weak move clear"));
    }
    if let Word::Native(side) = old {
        if decrement(s, m, side).is_none() {
            return Some(fail("weak assignment release"));
        }
    }
    Some(StubOutcome::Return(dst))
}

pub(super) fn install(reg: &mut StubRegistry, state: &Arc<Mutex<State>>) {
    for prefix in ["swift_weak", "swift_unknownObjectWeak"] {
        for (suffix, assign) in [("Init", false), ("Assign", true)] {
            let name = format!("{prefix}{suffix}");
            let st = state.clone();
            let prev = reg.registered_handler(&name);
            reg.register(
                &name,
                stub_handler(move |a, m, out| {
                    let result =
                        store_weak(&mut st.lock().unwrap(), m, a.args[0], a.args[1], assign);
                    result.unwrap_or_else(|| previous(&prev, a, m, out, 0))
                }),
            );
        }
        for (suffix, take) in [("LoadStrong", false), ("TakeStrong", true)] {
            let name = format!("{prefix}{suffix}");
            let st = state.clone();
            let prev = reg.registered_handler(&name);
            reg.register(
                &name,
                stub_handler(move |a, m, out| {
                    let result = load_weak(&mut st.lock().unwrap(), m, a.args[0], take);
                    result.unwrap_or_else(|| previous(&prev, a, m, out, 0))
                }),
            );
        }
        for (suffix, take, assign) in [
            ("CopyInit", false, false),
            ("TakeInit", true, false),
            ("CopyAssign", false, true),
            ("TakeAssign", true, true),
        ] {
            let name = format!("{prefix}{suffix}");
            let st = state.clone();
            let prev = reg.registered_handler(&name);
            reg.register(
                &name,
                stub_handler(move |a, m, out| {
                    let result = copy_weak(
                        &mut st.lock().unwrap(),
                        m,
                        a.args[0],
                        a.args[1],
                        take,
                        assign,
                    );
                    result.unwrap_or_else(|| previous(&prev, a, m, out, 0))
                }),
            );
        }
        let name = format!("{prefix}Destroy");
        let st = state.clone();
        let prev = reg.registered_handler(&name);
        reg.register(
            &name,
            stub_handler(move |a, m, out| {
                let result = destroy_weak(&mut st.lock().unwrap(), m, a.args[0]);
                result.unwrap_or_else(|| previous(&prev, a, m, out, 0))
            }),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn object() -> Object {
        Object {
            metadata: 0x10000,
            destroyer: 0x20000,
            size: 24,
            mask: 7,
            phase: Phase::Live,
            side: None,
        }
    }
    #[test]
    fn native_weak_references_retain_only_live_objects_and_keep_side_table_alive() {
        let mut m = GuestMemory::new();
        m.map_region(0x10000, 0x1000);
        let state = Arc::new(Mutex::new(State::default()));
        let p = allocate(&mut state.lock().unwrap(), &mut m, object()).unwrap();
        let s1 = 0x10000;
        let s2 = s1 + 8;
        let s3 = s2 + 8;
        {
            let mut s = state.lock().unwrap();
            assert_eq!(
                store_weak(&mut s, &mut m, s1, p, false),
                Some(StubOutcome::Return(s1))
            );
            let side = s.objects[&p].side.unwrap();
            assert_eq!(m.read_u64(p + 8).unwrap(), SIDE_MARK | (side >> 3));
            assert_eq!(m.read_u64(s1).unwrap(), side | 1);
            assert_eq!(m.read_u32(side + 24).unwrap(), 2);
            assert_eq!(
                load_weak(&mut s, &mut m, s1, false),
                Some(StubOutcome::Return(p))
            );
            assert_eq!(count(&m, p, s.objects[&p]), Some(2));
            assert_eq!(
                copy_weak(&mut s, &mut m, s2, s1, false, false),
                Some(StubOutcome::Return(s2))
            );
            assert_eq!(m.read_u32(side + 24).unwrap(), 3);
            assert_eq!(
                copy_weak(&mut s, &mut m, s3, s2, true, false),
                Some(StubOutcome::Return(s3))
            );
            assert_eq!(m.read_u64(s2).unwrap(), 0);
            assert_eq!(m.read_u32(side + 24).unwrap(), 3);
        }
        assert_eq!(
            release(&state, &mut m, p, 1, 0),
            Some(StubOutcome::Return(0))
        );
        assert!(matches!(
            release(&state, &mut m, p, 1, 0),
            Some(StubOutcome::GuestCallback(_))
        ));
        let side = state.lock().unwrap().objects[&p].side.unwrap();
        {
            let mut s = state.lock().unwrap();
            assert_eq!(
                load_weak(&mut s, &mut m, s1, false),
                Some(StubOutcome::Return(0))
            );
            assert_eq!(
                store_weak(&mut s, &mut m, s2, p, false),
                Some(StubOutcome::Return(s2))
            );
            assert_eq!(m.read_u64(s2).unwrap(), 0);
        }
        assert_eq!(
            dealloc(&state, &mut m, p, 24, 7, false),
            Some(StubOutcome::Return(0))
        );
        {
            let mut s = state.lock().unwrap();
            let obj = s.objects[&p];
            free_object(&mut s, &mut m, p, obj).unwrap();
            assert!(!m.is_mapped(p, 16));
            assert_eq!(m.read_u64(side).unwrap(), 0);
            assert_eq!(m.read_u32(side + 24).unwrap(), 2);
            assert_eq!(
                load_weak(&mut s, &mut m, s1, true),
                Some(StubOutcome::Return(0))
            );
            assert_eq!(m.read_u32(side + 24).unwrap(), 1);
            assert_eq!(
                destroy_weak(&mut s, &mut m, s3),
                Some(StubOutcome::Return(0))
            );
            assert!(!m.is_mapped(side, 32));
        }
    }
    #[test]
    fn nil_and_foreign_weak_ownership_never_fake_a_native_target() {
        let mut m = GuestMemory::new();
        m.map_region(0x10000, 0x1000);
        let mut s = State::default();
        let p = allocate(&mut s, &mut m, object()).unwrap();
        assert_eq!(
            store_weak(&mut s, &mut m, 0x10000, 0, false),
            Some(StubOutcome::Return(0x10000))
        );
        assert_eq!(
            load_weak(&mut s, &mut m, 0x10000, false),
            Some(StubOutcome::Return(0))
        );
        assert_eq!(store_weak(&mut s, &mut m, 0x10008, 0xdead, false), None);
        m.write_u64(0x10008, 0xdead).unwrap();
        assert_eq!(
            store_weak(&mut s, &mut m, 0x10008, p, true),
            Some(StubOutcome::Exit(134))
        );
        assert_eq!(m.read_u64(0x10008).unwrap(), 0xdead);
        assert!(s.objects[&p].side.is_none());
        assert_eq!(
            store_weak(&mut s, &mut m, 0x10000, p, true),
            Some(StubOutcome::Return(0x10000))
        );
        assert_eq!(
            store_weak(&mut s, &mut m, 0x10000, 0xdead, true),
            Some(StubOutcome::Exit(134))
        );
        assert_eq!(
            copy_weak(&mut s, &mut m, 0x10000, 0x10008, false, true),
            Some(StubOutcome::Exit(134))
        );
        assert_eq!(
            store_weak(&mut s, &mut m, 0x10000, 0, true),
            Some(StubOutcome::Return(0x10000))
        );
        let side = s.objects[&p].side.unwrap();
        assert_eq!(m.read_u32(side + 24).unwrap(), 1);
    }
}
