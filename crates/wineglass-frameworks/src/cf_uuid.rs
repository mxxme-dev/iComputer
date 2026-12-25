//! The bounded CoreFoundation UUID subset. CFUUID and the existing NSUUID
//! object representation share real 16-byte RFC 4122 storage. A returned
//! string is a distinct, owned NSString snapshot of those bytes.
use super::{stub_handler, FrameworkState, StubOutcome, StubRegistry};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};

const MAX_UUIDS: usize = 4096;
const MAX_CF_HANDLES: usize = 4096;

#[derive(Clone, Copy)]
enum Kind {
    Uuid,
    String,
}
struct Owned {
    kind: Kind,
    refs: usize,
}

fn canonical_uuid(bytes: &[u8; 16]) -> String {
    use std::fmt::Write;
    let mut text = String::with_capacity(36);
    for (i, byte) in bytes.iter().enumerate() {
        if matches!(i, 4 | 6 | 8 | 10) {
            text.push('-');
        }
        write!(&mut text, "{byte:02X}").unwrap();
    }
    text
}

pub(super) fn install(reg: &mut StubRegistry, state: Arc<Mutex<FrameworkState>>) {
    // Only IDs created by this CF provider are owned by this table. It must
    // never claim unrelated NSUUID/NSString, CoreGraphics, or reachability IDs.
    let owned = Arc::new(Mutex::new(HashMap::<u64, Owned>::new()));
    {
        let st = state.clone();
        let owned = owned.clone();
        reg.register(
            "CFUUIDCreate",
            stub_handler(move |_, _, _| {
                let mut owners = owned.lock().unwrap();
                let mut g = st.lock().unwrap();
                if owners.len() >= MAX_CF_HANDLES || g.uuids.len() >= MAX_UUIDS {
                    return StubOutcome::Return(0);
                }
                let mut bytes = [0u8; 16];
                if getrandom::fill(&mut bytes).is_err() {
                    return StubOutcome::Return(0);
                }
                bytes[6] = (bytes[6] & 15) | 64;
                bytes[8] = (bytes[8] & 63) | 128;
                let id = g.objc.alloc_object("NSUUID");
                g.uuids.insert(id, bytes);
                owners.insert(
                    id,
                    Owned {
                        kind: Kind::Uuid,
                        refs: 1,
                    },
                );
                StubOutcome::Return(id)
            }),
        );
    }
    {
        let st = state.clone();
        reg.register(
            "CFUUIDGetUUIDBytes",
            stub_handler(move |a, _, _| {
                let g = st.lock().unwrap();
                if let Some(b) = g.uuids.get(&a.args[0]) {
                    StubOutcome::Return2(
                        u64::from_le_bytes(b[..8].try_into().unwrap()),
                        u64::from_le_bytes(b[8..].try_into().unwrap()),
                    )
                } else {
                    StubOutcome::Return2(0, 0)
                }
            }),
        );
    }
    {
        let st = state.clone();
        let owned = owned.clone();
        reg.register(
            "CFUUIDCreateString",
            stub_handler(move |a, _, _| {
                // arg0 is the allocator, arg1 is CFUUIDRef. The object storage,
                // as elsewhere in the framework, is owned by Wineglass itself.
                let mut owners = owned.lock().unwrap();
                let mut g = st.lock().unwrap();
                if owners.len() >= MAX_CF_HANDLES {
                    return StubOutcome::Return(0);
                }
                let Some(bytes) = g.uuids.get(&a.args[1]).copied() else {
                    return StubOutcome::Return(0);
                };
                let string = g.ns_string(canonical_uuid(&bytes));
                owners.insert(
                    string,
                    Owned {
                        kind: Kind::String,
                        refs: 1,
                    },
                );
                StubOutcome::Return(string)
            }),
        );
    }
    for op in ["CFRetain", "CFRelease"] {
        let st = state.clone();
        let owned = owned.clone();
        let prior = reg.registered_handler(op);
        reg.register(
            op,
            stub_handler(move |a, mem, out| {
                let id = a.args[0];
                let mut owners = owned.lock().unwrap();
                if let Some(entry) = owners.get_mut(&id) {
                    if op == "CFRetain" {
                        let Some(refs) = entry.refs.checked_add(1) else {
                            return StubOutcome::Return(0);
                        };
                        entry.refs = refs;
                        return StubOutcome::Return(id);
                    }
                    entry.refs -= 1;
                    if entry.refs == 0 {
                        let kind = entry.kind;
                        owners.remove(&id);
                        let mut g = st.lock().unwrap();
                        match kind {
                            Kind::Uuid => {
                                g.uuids.remove(&id);
                            }
                            Kind::String => {
                                g.strings.remove(&id);
                            }
                        }
                    }
                    return StubOutcome::Return(0);
                }
                drop(owners);
                if let Some(handler) = &prior {
                    return handler.lock().unwrap()(a, mem, out);
                }
                StubOutcome::Return(if op == "CFRetain" { id } else { 0 })
            }),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{install_framework_stubs, GuestMemory};
    fn call(r: &mut StubRegistry, m: &mut GuestMemory, sym: &str, a: [u64; 2]) -> u64 {
        let Some(StubOutcome::Return(v)) =
            r.dispatch(sym, [a[0], a[1], 0, 0, 0, 0, 0, 0], 0, 0, 0, m)
        else {
            panic!("expected ordinary object result")
        };
        v
    }
    #[test]
    fn cf_uuid_string_preserves_exact_real_uuid_and_cf_ownership() {
        let state = Arc::new(Mutex::new(FrameworkState::new()));
        let mut r = StubRegistry::with_builtins();
        install_framework_stubs(&mut r, state.clone());
        let mut m = GuestMemory::new();
        let uuid = call(&mut r, &mut m, "_CFUUIDCreate", [0, 0]);
        assert_ne!(uuid, 0);
        let bytes = state.lock().unwrap().uuids[&uuid];
        assert_eq!(bytes[6] & 0xf0, 0x40);
        assert_eq!(bytes[8] & 0xc0, 0x80);
        assert_eq!(
            r.dispatch(
                "_CFUUIDGetUUIDBytes",
                [uuid, 0, 0, 0, 0, 0, 0, 0],
                0,
                0,
                0,
                &mut m
            ),
            Some(StubOutcome::Return2(
                u64::from_le_bytes(bytes[..8].try_into().unwrap()),
                u64::from_le_bytes(bytes[8..].try_into().unwrap())
            ))
        );
        let a = call(&mut r, &mut m, "_CFUUIDCreateString", [0, uuid]);
        let b = call(&mut r, &mut m, "_CFUUIDCreateString", [0, uuid]);
        assert_ne!(a, 0);
        assert_ne!(a, b);
        assert_eq!(
            state.lock().unwrap().get_string(a),
            Some(canonical_uuid(&bytes).as_str())
        );
        assert_eq!(
            state.lock().unwrap().get_string(b),
            Some(canonical_uuid(&bytes).as_str())
        );
        assert_eq!(call(&mut r, &mut m, "_CFRetain", [uuid, 0]), uuid);
        call(&mut r, &mut m, "_CFRelease", [uuid, 0]);
        assert!(state.lock().unwrap().uuids.contains_key(&uuid));
        call(&mut r, &mut m, "_CFRelease", [uuid, 0]);
        assert!(!state.lock().unwrap().uuids.contains_key(&uuid));
        assert_eq!(call(&mut r, &mut m, "_CFUUIDCreateString", [0, uuid]), 0);
        // Releasing the UUID must never invalidate either owned string.
        assert_eq!(
            state.lock().unwrap().get_string(a),
            Some(canonical_uuid(&bytes).as_str())
        );
        assert_eq!(call(&mut r, &mut m, "_CFRetain", [a, 0]), a);
        call(&mut r, &mut m, "_CFRelease", [a, 0]);
        assert!(state.lock().unwrap().get_string(a).is_some());
        call(&mut r, &mut m, "_CFRelease", [a, 0]);
        assert!(state.lock().unwrap().get_string(a).is_none());
        assert!(state.lock().unwrap().get_string(b).is_some());
    }
    #[test]
    fn known_network_order_and_non_cf_objects_stay_intact() {
        let state = Arc::new(Mutex::new(FrameworkState::new()));
        let sample = [
            0x00, 0x11, 0x22, 0x33, 0x44, 0x55, 0x46, 0x77, 0x88, 0x99, 0xaa, 0xbb, 0xcc, 0xdd,
            0xee, 0xff,
        ];
        let (uuid, unrelated) = {
            let mut g = state.lock().unwrap();
            let uuid = g.objc.alloc_object("NSUUID");
            g.uuids.insert(uuid, sample);
            (uuid, g.ns_string("unrelated".into()))
        };
        let mut r = StubRegistry::with_builtins();
        install_framework_stubs(&mut r, state.clone());
        let mut m = GuestMemory::new();
        let string = call(&mut r, &mut m, "_CFUUIDCreateString", [0, uuid]);
        assert_eq!(
            state.lock().unwrap().get_string(string),
            Some("00112233-4455-4677-8899-AABBCCDDEEFF")
        );
        for invalid in [0, unrelated, 0xabad1dea] {
            assert_eq!(call(&mut r, &mut m, "_CFUUIDCreateString", [0, invalid]), 0);
        }
        call(&mut r, &mut m, "_CFRelease", [uuid, 0]);
        call(&mut r, &mut m, "_CFRelease", [unrelated, 0]);
        assert_eq!(state.lock().unwrap().uuids[&uuid], sample);
        assert_eq!(
            state.lock().unwrap().get_string(unrelated),
            Some("unrelated")
        );
    }
}
