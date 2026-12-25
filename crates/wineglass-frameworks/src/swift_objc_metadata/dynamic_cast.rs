//! Scoped Swift class casts. Based on Swift Casting.cpp / SwiftObject.mm.
//! Only known class identity and actual superclass relationships are supported;
//! NSError bridging, custom ObjC isKindOfClass overrides, protocol existentials
//! and arbitrary value casts require separate runtime support.
use super::*;

#[derive(Clone, Copy)]
enum Cast {
    Native,
    ObjC,
    Unknown,
    Metatype,
}

// The actual guest class object's superclass pointer is authoritative. Never
// substitute the runtime's provisional NSObject fallback for a mapped class.
fn superclass(g: &FrameworkState, a: &StubArgs, m: &GuestMemory, class: u64) -> Option<u64> {
    let guest_class =
        native_class(a, m, class) || g.indexed_class_target(m, class) == Some((class, false));
    if guest_class {
        return class_identity(g, a, m, m.read_u64(class.checked_add(8)?).ok()?);
    }
    // Verified Clang literal class has NSString as its Foundation superclass.
    if is_constant_string_class(a, class) {
        return named_class(g, a, m, "NSString");
    }
    let name = class_import_name(a, class).or_else(|| g.objc.class_name_for_handle(class))?;
    let parent = g.objc.class_info(name)?.superclass.as_deref()?;
    named_class(g, a, m, parent)
}

fn subclass(g: &FrameworkState, a: &StubArgs, m: &GuestMemory, source: u64, target: u64) -> bool {
    let Some(mut class) = class_identity(g, a, m, source) else {
        return false;
    };
    let Some(target) = class_identity(g, a, m, target) else {
        return false;
    };
    let mut seen = [0; 64];
    for i in 0..seen.len() {
        if class == target {
            return true;
        }
        if seen[..i].contains(&class) {
            break;
        }
        seen[i] = class;
        let Some(next) = superclass(g, a, m, class) else {
            break;
        };
        class = next;
    }
    false
}

fn evaluate(
    g: &FrameworkState,
    a: &StubArgs,
    m: &GuestMemory,
    cast: Cast,
    src: u64,
    dst: u64,
) -> Option<u64> {
    match cast {
        Cast::Native => {
            if !native_class(a, m, dst) {
                return None;
            }
            let source = class_of_object(g, a, m, src)?;
            subclass(g, a, m, source, dst).then_some(src)
        }
        Cast::ObjC => {
            let target = class_identity(g, a, m, dst)?;
            let source = class_of_object(g, a, m, src)?;
            subclass(g, a, m, source, target).then_some(src)
        }
        Cast::Unknown => {
            let target = class_from_metadata(g, a, m, dst)?;
            let source = class_of_object(g, a, m, src)?;
            subclass(g, a, m, source, target).then_some(src)
        }
        Cast::Metatype => {
            let source = class_from_metadata(g, a, m, src)?;
            let target = class_from_metadata(g, a, m, dst)?;
            subclass(g, a, m, source, target).then_some(src)
        }
    }
}

// Swift ABI DynamicCastFlags: TakeOnSuccess=2, DestroyOnFailure=4.
// A Foundation-to-native String is a copy of the real text, so if taking
// its source, destroy the actual opaque existential through its VWT exactly
// once (the real dynamic ObjC reference destroy witness releases the object).
fn cast_any_string(
    g: &mut FrameworkState,
    a: &StubArgs,
    m: &mut GuestMemory,
) -> Option<StubOutcome> {
    use crate::{GuestCallback, GuestCallbackResult};
    let [dst, src, any, target, flags, ..] = a.args;
    // Only the actual loader-created opaque Any and native String layouts.
    if !a
        .addr_names
        .get(&target)
        .is_some_and(|s| s.trim_start_matches('_') == "$sSSN")
        || !any
            .checked_sub(8)
            .and_then(|p| a.addr_names.get(&p))
            .is_some_and(|s| s.trim_start_matches('_') == "$sypN")
    {
        return None;
    }
    let reject = || {
        eprintln!("[Swift] unsupported or invalid Any-to-String cast layout");
        StubOutcome::Exit(134)
    };
    let valid_target = target
        .checked_sub(8)
        .and_then(|p| m.read_u64(p).ok())
        .is_some_and(|w| {
            m.read_u64(target).ok() == Some(0x200)
                && m.read_u64(w + 64).ok() == Some(16)
                && m.read_u64(w + 72).ok() == Some(16)
                && m.read_u32(w + 80).ok() == Some(0x10007)
        });
    if flags & !6 != 0
        || !valid_target
        || !wineglass_runtime::swift_existential::is_certified_inline_opaque(m, any)
        || m.read_u32(any + 8).ok() != Some(0x80000000)
        || m.read_u32(any + 12).ok() != Some(0)
        || !m.is_mapped(src, 32)
        || !m.is_mapped(dst, 16)
        || src % 8 != 0
        || dst % 8 != 0
        || src < dst.saturating_add(16) && dst < src.saturating_add(32)
    {
        return Some(reject());
    }
    let Some(dynamic) = m.read_u64(src + 24).ok() else {
        return Some(reject());
    };
    let Some(obj) = m.read_u64(src).ok() else {
        return Some(reject());
    };
    // Real inline ObjC class wrappers only. Require the exact cached wrapper
    // and actual registered object class, never interpret arbitrary bytes as
    // NSString or coerce NSNumber to textual digits.
    let Some(class) = class_from_metadata(g, a, m, dynamic) else {
        return Some(reject());
    };
    if m.read_u64(dynamic).ok() != Some(CLASS_WRAPPER)
        || obj == 0
        || class_of_object(g, a, m, obj) != Some(class)
    {
        return Some(reject());
    }
    let literal = constant_string_class(a, m, obj)
        .and_then(|_| super::super::foundation_data::constant_cfstring(a, m, obj));
    let matching = g
        .objc
        .object_class(obj)
        .is_some_and(|obj_class| g.objc.is_subclass_of(obj_class, "NSString"))
        || literal.is_some();
    if g.objc.object_class(obj).is_none() && literal.is_none() {
        return Some(reject());
    }
    if matching {
        // Obtain actual registered NSString text or verified immutable literal
        // bytes, not an arbitrary object's description or guessed content.
        let Some(text) = g.get_string(obj).map(str::to_owned).or(literal) else {
            return Some(reject());
        };
        let Some((lo, hi)) = g.swift_string_cache.encode(m, &text) else {
            return Some(reject());
        };
        if m.write_u64(dst, lo).is_err() || m.write_u64(dst + 8, hi).is_err() {
            return Some(reject());
        }
    }
    let consume = if matching {
        flags & 2 != 0
    } else {
        flags & 4 != 0
    };
    if !consume {
        return Some(StubOutcome::Return(u64::from(matching)));
    }
    let Some(destroy) = any
        .checked_sub(8)
        .and_then(|p| m.read_u64(p).ok())
        .and_then(|w| m.read_u64(w + 8).ok())
    else {
        return Some(reject());
    };
    Some(StubOutcome::GuestCallback(GuestCallback::new(
        destroy,
        [src, any, 0, 0, 0, 0, 0, 0],
        move |_, _m| GuestCallbackResult::Return(u64::from(matching)),
    )))
}
pub(super) fn install(reg: &mut StubRegistry, state: Arc<Mutex<FrameworkState>>) {
    let prior = reg.registered_handler("swift_dynamicCast");
    let st = state.clone();
    reg.register(
        "swift_dynamicCast",
        stub_handler(move |a, m, o| {
            if let Some(result) = cast_any_string(&mut st.lock().unwrap(), a, m) {
                return result;
            }
            if let Some(h) = &prior {
                return (h.lock().unwrap())(a, m, o);
            }
            eprintln!(
                "[Swift] unsupported dynamicCast source=0x{:x} target=0x{:x} flags={}",
                a.args[2], a.args[3], a.args[4]
            );
            StubOutcome::Exit(134)
        }),
    );
    for (name, cast, unconditional) in [
        ("swift_dynamicCastClass", Cast::Native, false),
        ("swift_dynamicCastClassUnconditional", Cast::Native, true),
        ("swift_dynamicCastObjCClass", Cast::ObjC, false),
        ("swift_dynamicCastObjCClassUnconditional", Cast::ObjC, true),
        ("swift_dynamicCastUnknownClass", Cast::Unknown, false),
        (
            "swift_dynamicCastUnknownClassUnconditional",
            Cast::Unknown,
            true,
        ),
        ("swift_dynamicCastMetatype", Cast::Metatype, false),
        (
            "swift_dynamicCastMetatypeUnconditional",
            Cast::Metatype,
            true,
        ),
    ] {
        let st = state.clone();
        reg.register(
            name,
            stub_handler(move |a, m, _| {
                let src = a.args[0];
                let dst = a.args[1];
                let g = st.lock().unwrap();
                // The upstream ObjC unconditional cast intentionally returns nil
                // for a nil source. UnknownClass dispatch through an ObjC wrapper
                // inherits this behavior. Native unconditional casts do not.
                if src == 0
                    && (matches!(cast, Cast::ObjC)
                        || matches!(cast, Cast::Unknown)
                            && class_from_metadata(&g, a, m, dst)
                                .is_some_and(|class| !native_class(a, m, class)))
                {
                    return StubOutcome::Return(0);
                }
                if let Some(value) = evaluate(&g, a, m, cast, src, dst) {
                    return StubOutcome::Return(value);
                }
                if unconditional || matches!(cast, Cast::Metatype) && (src == 0 || dst == 0) {
                    eprintln!(
                        "[wineglass:swift] {} failed for 0x{:x} -> 0x{:x}",
                        name, src, dst
                    );
                    StubOutcome::Exit(134)
                } else {
                    StubOutcome::Return(0)
                }
            }),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::{args, table};
    use super::*;

    #[test]
    fn real_any_nsstring_cast_preserves_text_and_uses_ownership_witness() {
        let mut g = FrameworkState::new();
        let mut m = GuestMemory::new();
        table(&mut m);
        m.map_region(0x10000, 0x1000);
        let mut a = args(0);
        let any = wineglass_runtime::swift_existential::bind_inline_opaque(&mut m, None).unwrap();
        let target = 0x10100;
        let w = 0x10200;
        m.write_u64(target - 8, w).unwrap();
        m.write_u64(target, 0x200).unwrap();
        m.write_u64(w + 64, 16).unwrap();
        m.write_u64(w + 72, 16).unwrap();
        m.write_u32(w + 80, 0x10007).unwrap();
        Arc::make_mut(&mut a.addr_names).insert(any - 8, "_$sypN".into());
        Arc::make_mut(&mut a.addr_names).insert(target, "_$sSSN".into());
        let string = g.ns_string("real bundle version".into());
        let number = g.objc.alloc_object("NSNumber");
        let text_meta = metadata_for_foundation_object(&mut g, &a, &mut m, string).unwrap();
        let num_meta = metadata_for_foundation_object(&mut g, &a, &mut m, number).unwrap();
        let src = 0x10300;
        let dst = 0x10400;
        a.args = [dst, src, any, target, 6, 0, 0, 0];
        m.write_u64(src, string).unwrap();
        m.write_u64(src + 24, text_meta).unwrap();
        assert!(matches!(
            cast_any_string(&mut g, &a, &mut m),
            Some(StubOutcome::GuestCallback(_))
        ));
        assert_eq!(
            crate::swift_url::string_pair(
                &m,
                m.read_u64(dst).unwrap(),
                m.read_u64(dst + 8).unwrap()
            )
            .as_deref(),
            Some("real bundle version")
        );
        // A non-NSString does not initialize destination or invent textual
        // digits; DestroyOnFailure invokes the same real Any destroy witness.
        m.write_u64(dst, 0xdeadbeef).unwrap();
        m.write_u64(src, number).unwrap();
        m.write_u64(src + 24, num_meta).unwrap();
        assert!(matches!(
            cast_any_string(&mut g, &a, &mut m),
            Some(StubOutcome::GuestCallback(_))
        ));
        assert_eq!(m.read_u64(dst).unwrap(), 0xdeadbeef);
        a.args[4] = 0;
        assert_eq!(
            cast_any_string(&mut g, &a, &mut m),
            Some(StubOutcome::Return(0))
        );
        m.write_u64(src + 24, text_meta).unwrap(); // object/metadata mismatch
        assert_eq!(
            cast_any_string(&mut g, &a, &mut m),
            Some(StubOutcome::Exit(134))
        );
    }
    #[test]
    fn registered_objc_parent_and_unrelated_class_casts() {
        let mut g = FrameworkState::new();
        let mut m = GuestMemory::new();
        table(&mut m);
        let a = args(0);
        let base = g.objc.register_class("CastBase", Some("NSObject"), vec![]);
        let child = g.objc.register_class("CastChild", Some("CastBase"), vec![]);
        let other = g.objc.register_class("CastOther", Some("NSObject"), vec![]);
        let obj = g.objc.alloc_object("CastChild");
        assert_eq!(evaluate(&g, &a, &m, Cast::ObjC, obj, child), Some(obj));
        assert_eq!(evaluate(&g, &a, &m, Cast::ObjC, obj, base), Some(obj));
        assert_eq!(evaluate(&g, &a, &m, Cast::ObjC, obj, other), None);
        assert_eq!(evaluate(&g, &a, &m, Cast::ObjC, 0xdead, base), None);
        assert_eq!(evaluate(&g, &a, &m, Cast::Native, obj, base), None);
        let parent_meta = metadata_for_class(&mut g, &a, &mut m, base).unwrap();
        let child_meta = metadata_for_class(&mut g, &a, &mut m, child).unwrap();
        assert_eq!(
            evaluate(&g, &a, &m, Cast::Unknown, obj, parent_meta),
            Some(obj)
        );
        assert_eq!(
            evaluate(&g, &a, &m, Cast::Metatype, child_meta, parent_meta),
            Some(child_meta)
        );
        assert_eq!(
            evaluate(&g, &a, &m, Cast::Metatype, parent_meta, child_meta),
            None
        );
        assert_eq!(evaluate(&g, &a, &m, Cast::Metatype, 0xdead, 0xdead), None);
    }

    #[test]
    fn conditional_nil_and_unconditional_failure_use_abi() {
        let state = Arc::new(Mutex::new(FrameworkState::new()));
        let mut m = GuestMemory::new();
        let (obj, target) = {
            let mut g = state.lock().unwrap();
            let target = g
                .objc
                .register_class("CastUnrelated", Some("NSObject"), vec![]);
            (g.objc.alloc_object("NSObject"), target)
        };
        let mut reg = StubRegistry::new();
        install(&mut reg, state);
        let args = [obj, target, 0, 0, 0, 0, 0, 0];
        assert_eq!(
            reg.dispatch("swift_dynamicCastObjCClass", args, 0, 0, 0, &mut m),
            Some(StubOutcome::Return(0))
        );
        assert_eq!(
            reg.dispatch(
                "swift_dynamicCastObjCClassUnconditional",
                args,
                0,
                0,
                0,
                &mut m
            ),
            Some(StubOutcome::Exit(134))
        );
        assert_eq!(
            reg.dispatch(
                "swift_dynamicCastObjCClassUnconditional",
                [0, target, 0, 0, 0, 0, 0, 0],
                0,
                0,
                0,
                &mut m
            ),
            Some(StubOutcome::Return(0))
        );
        assert_eq!(
            reg.dispatch(
                "swift_dynamicCastClassUnconditional",
                [0, target, 0, 0, 0, 0, 0, 0],
                0,
                0,
                0,
                &mut m
            ),
            Some(StubOutcome::Exit(134))
        );
    }
}
