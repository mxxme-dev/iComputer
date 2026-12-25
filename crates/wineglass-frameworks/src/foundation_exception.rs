//! Foundation NSException creation/raising without suppressing guest validation.
//! All supported raises enter the actual guest Objective-C unwind path.
use super::{
    foundation_data, foundation_format, FrameworkState, GuestMemory, StubOutcome, StubRegistry,
};
use std::sync::{Arc, Mutex};
use wineglass_runtime::stubs::StubArgs;

const INVALID_ARGUMENT: &str = "NSInvalidArgumentException";
const MAX_NAME: usize = 4096;

pub(super) fn install(reg: &mut StubRegistry, state: &Arc<Mutex<FrameworkState>>) {
    // The exported Foundation symbol is NSString *const, not a C string or an
    // integer exception code. The loader's data-word import slots are zeroed;
    // existing NSString object IDs fit the 32-bit data-word representation.
    let id = state.lock().unwrap().ns_string(INVALID_ARGUMENT.into());
    if let Ok(word) = u32::try_from(id) {
        reg.register_data_word_u32(INVALID_ARGUMENT, word);
    }
}
fn known_string(g: &FrameworkState, a: &StubArgs, mem: &GuestMemory, id: u64) -> bool {
    if let Some(text) = g.get_string(id) {
        return text.len() <= MAX_NAME;
    }
    if id == 0
        || mem
            .read_u64(id.checked_add(24).unwrap_or(0))
            .ok()
            .is_none_or(|n| n > MAX_NAME as u64)
    {
        return false;
    }
    foundation_data::constant_cfstring(a, mem, id).is_some()
}
fn unsupported(reason: &str) -> StubOutcome {
    eprintln!("[wineglass:exception] unsupported NSException raise: {reason}");
    StubOutcome::Exit(134)
}
pub(super) fn raise_with_format(
    g: &mut FrameworkState,
    a: &StubArgs,
    mem: &GuestMemory,
) -> StubOutcome {
    let (name, format) = (a.args[2], a.args[3]);
    if !known_string(g, a, mem, name) || !known_string(g, a, mem, format) {
        return unsupported("invalid name or reason format object");
    }
    let Some(reason) = foundation_format::format_at(g, a, mem, format) else {
        return unsupported("reason formatting unavailable");
    };
    // +raise:format: is a variadic convenience constructor; userInfo is nil.
    // The resulting object reaches the guest's real exception unwinder, never
    // returning normally to the instruction after the throwing call.
    let reason = g.ns_string(reason);
    let object = g.objc.alloc_object("NSException");
    g.exceptions.insert(object, (name, reason, 0));
    StubOutcome::ObjcThrow {
        object,
        class: "NSException".into(),
    }
}
pub(super) fn raise_existing(g: &FrameworkState, receiver: u64) -> StubOutcome {
    let Some(class) = g.objc.object_class(receiver) else {
        return unsupported("unknown exception object");
    };
    StubOutcome::ObjcThrow {
        object: receiver,
        class: class.into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::install_framework_stubs;
    #[test]
    fn formatted_exception_raises_actual_class_reason_and_existing_exception() {
        let state = Arc::new(Mutex::new(FrameworkState::new()));
        let mut reg = StubRegistry::new();
        install_framework_stubs(&mut reg, state.clone());
        let name = u64::from(reg.data_word_u32("_NSInvalidArgumentException").unwrap());
        assert_eq!(
            state.lock().unwrap().get_string(name),
            Some(INVALID_ARGUMENT)
        );
        let (cls, raise, reason_format, bad_format) = {
            let mut g = state.lock().unwrap();
            // Actual guest class identity, not an arbitrary mapped object.
            g.guest_classes.insert("FixtureComponent".into(), 0x1700);
            (
                g.objc
                    .register_class("NSException", Some("NSObject"), vec![]),
                g.objc.intern_selector("raise:format:"),
                g.ns_string("Class %@ failed validation: %lld".into()),
                g.ns_string("Unsupported %s".into()),
            )
        };
        let mut m = GuestMemory::new();
        m.map_region(0x1000, 0x1000);
        m.write_u64(0x1200, 0x1700).unwrap();
        m.write_u64(0x1208, (-17i64) as u64).unwrap();
        let result = reg
            .dispatch(
                "objc_msgSend",
                [cls, raise, name, reason_format, 0xaaaa, 0xbbbb, 0, 0],
                0,
                0,
                0x1200,
                &mut m,
            )
            .unwrap();
        let StubOutcome::ObjcThrow { object, class } = result else {
            panic!("raise did not throw: {result:?}");
        };
        assert_ne!(object, 0);
        assert_eq!(class, "NSException");
        let (name_sel, reason_sel, info_sel, raise_sel) = {
            let mut g = state.lock().unwrap();
            (
                g.objc.intern_selector("name"),
                g.objc.intern_selector("reason"),
                g.objc.intern_selector("userInfo"),
                g.objc.intern_selector("raise"),
            )
        };
        let mut send = |receiver, sel| {
            reg.dispatch(
                "objc_msgSend",
                [receiver, sel, 0, 0, 0, 0, 0, 0],
                0,
                0,
                0,
                &mut m,
            )
            .unwrap()
        };
        assert_eq!(send(object, name_sel), StubOutcome::Return(name));
        let StubOutcome::Return(reason) = send(object, reason_sel) else {
            panic!("exception reason");
        };
        assert_eq!(
            state.lock().unwrap().get_string(reason),
            Some("Class FixtureComponent failed validation: -17")
        );
        assert_eq!(send(object, info_sel), StubOutcome::Return(0));
        assert_eq!(
            send(object, raise_sel),
            StubOutcome::ObjcThrow {
                object,
                class: "NSException".into()
            }
        );
        drop(send);
        assert_eq!(
            reg.dispatch(
                "objc_msgSend",
                [cls, raise, name, bad_format, 0, 0, 0, 0],
                0,
                0,
                0x1200,
                &mut m
            ),
            Some(StubOutcome::Exit(134))
        );
        assert_eq!(
            reg.dispatch(
                "objc_msgSend",
                [cls, raise, 0, reason_format, 0, 0, 0, 0],
                0,
                0,
                0x1200,
                &mut m
            ),
            Some(StubOutcome::Exit(134))
        );
        assert_eq!(state.lock().unwrap().exceptions.len(), 1);
        // A guest override of +description is not silently replaced by the
        // default class-name formatter.
        m.write_u64(0x1700, 0x1780).unwrap();
        state
            .lock()
            .unwrap()
            .guest_method_replacements
            .insert((0x1780, "description".into()), 0x1800);
        assert_eq!(
            reg.dispatch(
                "objc_msgSend",
                [cls, raise, name, reason_format, 0, 0, 0, 0],
                0,
                0,
                0x1200,
                &mut m
            ),
            Some(StubOutcome::Exit(134))
        );
    }
}
