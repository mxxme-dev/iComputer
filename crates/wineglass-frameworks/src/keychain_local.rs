//! Opt-in offline, session-local generic-password key store.
//! Never reads the host keychain, creates entitlements, or synthesizes stored
//! values. Every returned byte was supplied by this same guest in this session.
use super::*;
use std::collections::BTreeMap;

const PARAM: i32 = -50;
const UNAVAILABLE: i32 = -25291;
const NOT_FOUND: i32 = -25300;
const DUPLICATE: i32 = -25299;
const MAX_ITEM: usize = 64 * 1024;
const MAX_ITEMS: usize = 256;

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
struct Key {
    service: String,
    account: String,
    group: String,
}
#[derive(Debug, Clone)]
struct Item {
    value: Vec<u8>,
    generic: Option<String>,
}
#[derive(Debug, Clone, Default)]
pub(super) struct State {
    items: BTreeMap<Key, Item>,
    yes: u64,
    no: u64,
}

fn rc(n: i32) -> StubOutcome {
    StubOutcome::Return(n as u32 as u64)
}
fn field(g: &FrameworkState, dict: u64, name: &str) -> Option<u64> {
    g.dictionaries
        .get(&dict)?
        .iter()
        .find(|(k, _)| g.get_string(*k) == Some(name))
        .map(|(_, v)| *v)
}
fn string(g: &FrameworkState, dict: u64, key: &str) -> Option<String> {
    g.get_string(field(g, dict, key)?)
        .filter(|v| v.len() <= 4096)
        .map(str::to_owned)
}
fn optional_string(g: &FrameworkState, dict: u64, name: &str) -> Option<String> {
    if field(g, dict, name).is_none() {
        Some(String::new())
    } else {
        string(g, dict, name)
    }
}
fn key(g: &FrameworkState, dict: u64) -> Option<Key> {
    if string(g, dict, "kSecClass").as_deref() != Some("kSecClassGenericPassword") {
        return None;
    }
    if field(g, dict, "kSecAttrSynchronizable").is_some_and(|v| v != g.keychain_local.no) {
        return None;
    }
    Some(Key {
        service: optional_string(g, dict, "kSecAttrService")?,
        account: string(g, dict, "kSecAttrAccount")?,
        group: optional_string(g, dict, "kSecAttrAccessGroup")?,
    })
}
fn generic(g: &FrameworkState, dict: u64) -> Option<Option<String>> {
    if field(g, dict, "kSecAttrGeneric").is_none() {
        Some(None)
    } else {
        Some(Some(string(g, dict, "kSecAttrGeneric")?))
    }
}
fn return_data_only(g: &FrameworkState, dict: u64) -> bool {
    [
        "kSecReturnAttributes",
        "kSecReturnPersistentRef",
        "kSecReturnRef",
    ]
    .into_iter()
    .all(|k| field(g, dict, k).is_none_or(|v| v == g.keychain_local.no))
        && field(g, dict, "kSecMatchLimit").is_none_or(|_| {
            string(g, dict, "kSecMatchLimit").as_deref() == Some("kSecMatchLimitOne")
        })
}
fn op(g: &mut FrameworkState, m: &mut GuestMemory, name: &str, dict: u64, arg: u64) -> StubOutcome {
    let output = matches!(name, "SecItemCopyMatching" | "SecItemAdd");
    if output && arg != 0 && m.write_u64(arg, 0).is_err() {
        return rc(PARAM);
    }
    if !g.offline {
        return rc(UNAVAILABLE);
    }
    if !return_data_only(g, dict) {
        return rc(UNAVAILABLE);
    }
    let Some(key) = key(g, dict) else {
        return rc(UNAVAILABLE);
    };
    let Some(filter) = generic(g, dict) else {
        return rc(PARAM);
    };
    let matches = g.keychain_local.items.get(&key).is_some_and(|v| {
        filter
            .as_ref()
            .is_none_or(|f| v.generic.as_ref() == Some(f))
    });
    match name {
        "SecItemCopyMatching" => {
            if !matches {
                return rc(NOT_FOUND);
            }
            if arg != 0 && field(g, dict, "kSecReturnData") == Some(g.keychain_local.yes) {
                let bytes = g.keychain_local.items[&key].value.clone();
                let id = g.objc.alloc_object("NSData");
                g.data_blobs.insert(id, bytes);
                if m.write_u64(arg, id).is_err() {
                    return rc(PARAM);
                }
            } else if arg != 0 {
                return rc(UNAVAILABLE);
            }
            rc(0)
        }
        "SecItemAdd" => {
            if arg != 0 {
                return rc(UNAVAILABLE);
            }
            if g.keychain_local.items.contains_key(&key) {
                return rc(DUPLICATE);
            }
            let Some(data) = field(g, dict, "kSecValueData")
                .and_then(|v| g.data_blobs.get(&v))
                .filter(|d| d.len() <= MAX_ITEM)
            else {
                return rc(PARAM);
            };
            if g.keychain_local.items.len() >= MAX_ITEMS {
                return rc(UNAVAILABLE);
            }
            g.keychain_local.items.insert(
                key,
                Item {
                    value: data.clone(),
                    generic: filter,
                },
            );
            eprintln!("[wineglass:keychain] stored guest-local item");
            rc(0)
        }
        "SecItemUpdate" => {
            if !matches {
                return rc(NOT_FOUND);
            }
            let Some(bytes) = field(g, arg, "kSecValueData")
                .and_then(|v| g.data_blobs.get(&v))
                .filter(|d| d.len() <= MAX_ITEM)
                .cloned()
            else {
                return rc(PARAM);
            };
            // Updating a data value is the supported subset; don't silently
            // discard caller requests to mutate identity or access controls.
            if g.dictionaries.get(&arg).is_none_or(|d| d.len() != 1) {
                return rc(UNAVAILABLE);
            }
            g.keychain_local.items.get_mut(&key).unwrap().value = bytes;
            rc(0)
        }
        "SecItemDelete" => {
            if !matches {
                return rc(NOT_FOUND);
            }
            g.keychain_local.items.remove(&key);
            rc(0)
        }
        _ => rc(UNAVAILABLE),
    }
}
pub(super) fn install(reg: &mut StubRegistry, state: &Arc<Mutex<FrameworkState>>) {
    if std::env::var_os("WINEGLASS_LOCAL_KEYCHAIN").as_deref() != Some(std::ffi::OsStr::new("1")) {
        return;
    }
    {
        let mut g = state.lock().unwrap();
        for name in [
            "kSecClass",
            "kSecClassGenericPassword",
            "kSecClassKey",
            "kSecAttrService",
            "kSecAttrAccount",
            "kSecAttrAccessGroup",
            "kSecAttrGeneric",
            "kSecAttrAccessible",
            "kSecAttrAccessibleAfterFirstUnlock",
            "kSecAttrAccessibleAfterFirstUnlockThisDeviceOnly",
            "kSecAttrAccessibleAlwaysThisDeviceOnly",
            "kSecAttrSynchronizable",
            "kSecReturnData",
            "kSecReturnAttributes",
            "kSecReturnPersistentRef",
            "kSecReturnRef",
            "kSecMatchLimit",
            "kSecMatchLimitOne",
            "kSecValueData",
        ] {
            let id = g.ns_string(name.into());
            if let Ok(id) = u32::try_from(id) {
                reg.register_data_word_u32(name, id)
            }
        }
        for (name, value) in [("kCFBooleanTrue", true), ("kCFBooleanFalse", false)] {
            let id = foundation_json::object(&mut g, serde_json::Value::Bool(value));
            if value {
                g.keychain_local.yes = id
            } else {
                g.keychain_local.no = id
            }
            if let Ok(id) = u32::try_from(id) {
                reg.register_data_word_u32(name, id)
            }
        }
    }
    for name in [
        "SecItemCopyMatching",
        "SecItemAdd",
        "SecItemUpdate",
        "SecItemDelete",
    ] {
        let st = state.clone();
        reg.register(
            name,
            stub_handler(move |a, mem, _| {
                op(&mut st.lock().unwrap(), mem, name, a.args[0], a.args[1])
            }),
        );
    }
    eprintln!("[wineglass:keychain] enabled offline session-only guest store");
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn guest_keychain_round_trip_does_not_fabricate_items() {
        let mut g = FrameworkState::new();
        g.offline = true;
        g.keychain_local.yes = 0x100;
        let mut m = GuestMemory::new();
        m.map_region(0x1000, 4096);
        let dict = g.objc.alloc_object("NSMutableDictionary");
        let value = g.objc.alloc_object("NSData");
        g.data_blobs.insert(value, vec![1, 2, 3]);
        let mut pairs = Vec::new();
        for (k, v) in [
            ("kSecClass", "kSecClassGenericPassword"),
            ("kSecAttrService", "test"),
            ("kSecAttrAccount", "a"),
        ] {
            pairs.push((g.ns_string(k.into()), g.ns_string(v.into())))
        }
        pairs.push((g.ns_string("kSecReturnData".into()), 0x100));
        pairs.push((g.ns_string("kSecValueData".into()), value));
        g.dictionaries.insert(dict, pairs);
        assert_eq!(
            op(&mut g, &mut m, "SecItemCopyMatching", dict, 0x1000),
            rc(NOT_FOUND)
        );
        assert_eq!(m.read_u64(0x1000).unwrap(), 0);
        assert_eq!(op(&mut g, &mut m, "SecItemAdd", dict, 0), rc(0));
        assert_eq!(op(&mut g, &mut m, "SecItemAdd", dict, 0), rc(DUPLICATE));
        assert_eq!(
            op(&mut g, &mut m, "SecItemCopyMatching", dict, 0x1000),
            rc(0)
        );
        assert_eq!(g.data_blobs[&m.read_u64(0x1000).unwrap()], vec![1, 2, 3]);
        assert_eq!(op(&mut g, &mut m, "SecItemDelete", dict, 0), rc(0));
        assert_eq!(
            op(&mut g, &mut m, "SecItemCopyMatching", dict, 0x1000),
            rc(NOT_FOUND)
        );
        g.offline = false;
        assert_eq!(op(&mut g, &mut m, "SecItemAdd", dict, 0), rc(UNAVAILABLE));
    }
}
