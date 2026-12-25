//! Guest-local, selector-based Foundation notifications. Never synthesizes OS events.
use super::{foundation_data, FrameworkState, GuestMemory, StubOutcome};
use std::collections::HashMap;
use std::sync::Arc;
use wineglass_objc::ObjcRuntime;
use wineglass_runtime::stubs::{GuestCallback, GuestCallbackResult, StubArgs};

const CENTER: &str = "NSNotificationCenter";
const NOTIFICATION: &str = "NSNotification";
// The runtime permits at most 64 callbacks in a native chain. Reject new
// registrations at that boundary rather than silently dropping matching ones.
const MAX_OBSERVERS: usize = 64;
const MAX_NOTIFICATIONS: usize = 16384;
const MAX_NAME: usize = 4096;

#[derive(Clone, Debug)]
struct Registration {
    center: u64,
    observer: u64,
    selector: u64,
    selector_name: String,
    name: Option<String>,
    object: u64,
}

#[derive(Clone, Debug)]
struct Notification {
    name: u64,
    name_text: String,
    object: u64,
    user_info: u64,
}

#[derive(Clone, Debug, Default)]
pub(super) struct State {
    default_center: Option<u64>,
    observers: Vec<Registration>,
    notifications: HashMap<u64, Notification>,
}

pub(super) fn register(objc: &mut ObjcRuntime) {
    objc.register_class(CENTER, Some("NSObject"), vec![]);
    objc.register_class(NOTIFICATION, Some("NSObject"), vec![]);
}

// Public SDK NSNotificationName constants imported by actual guest binaries.
// The exported symbol is a pointer to an NSString, not the name's C-string
// bytes or an Objective-C class. Leaving its data slot zero would turn an
// intended named subscription into a nil (all notifications) wildcard.
// This explicit allowlist only creates the name values; it never posts events.
const SDK_NAMES: &[&str] = &[
    "NSUserDefaultsDidChangeNotification",
    "UIApplicationDidBecomeActiveNotification",
    "UIApplicationDidChangeStatusBarFrameNotification",
    "UIApplicationDidChangeStatusBarOrientationNotification",
    "UIApplicationDidEnterBackgroundNotification",
    "UIApplicationDidFinishLaunchingNotification",
    "UIApplicationDidReceiveMemoryWarningNotification",
    "UIApplicationSignificantTimeChangeNotification",
    "UIApplicationUserDidTakeScreenshotNotification",
    "UIApplicationWillChangeStatusBarFrameNotification",
    "UIApplicationWillChangeStatusBarOrientationNotification",
    "UIApplicationWillEnterForegroundNotification",
    "UIApplicationWillResignActiveNotification",
    "UIApplicationWillTerminateNotification",
    "UIDeviceOrientationDidChangeNotification",
    "UIKeyboardDidChangeFrameNotification",
    "UIKeyboardDidHideNotification",
    "UIKeyboardDidShowNotification",
    "UIKeyboardWillHideNotification",
    "UIKeyboardWillShowNotification",
    "UISceneDidActivateNotification",
    "UISceneDidDisconnectNotification",
    "UISceneDidEnterBackgroundNotification",
    "UISceneWillConnectNotification",
    "UISceneWillDeactivateNotification",
    "UISceneWillEnterForegroundNotification",
    "UIScreenDidConnectNotification",
    "UIScreenDidDisconnectNotification",
    "UITextFieldTextDidEndEditingNotification",
    "UITextInputCurrentInputModeDidChangeNotification",
    "UITextViewTextDidEndEditingNotification",
    "UIWindowDidBecomeKeyNotification",
    "UIWindowDidResignKeyNotification",
];
pub(super) fn install_data(
    reg: &mut super::StubRegistry,
    state: &Arc<std::sync::Mutex<FrameworkState>>,
) {
    let mut g = state.lock().unwrap();
    for &name in SDK_NAMES {
        let object = g.ns_string(name.to_owned());
        if let Ok(word) = u32::try_from(object) {
            reg.register_data_word_u32(name, word);
        }
    }
}

fn notification_name(
    g: &FrameworkState,
    a: &StubArgs,
    mem: &GuestMemory,
    object: u64,
) -> Option<String> {
    let name = g
        .get_string(object)
        .map(str::to_owned)
        .or_else(|| foundation_data::constant_cfstring(a, mem, object))?;
    (name.len() <= MAX_NAME).then_some(name)
}

fn filter_name(
    g: &FrameworkState,
    a: &StubArgs,
    mem: &GuestMemory,
    object: u64,
) -> Option<Option<String>> {
    if object == 0 {
        Some(None)
    } else {
        notification_name(g, a, mem, object).map(Some)
    }
}

fn object_is(g: &FrameworkState, receiver: u64, class: &str) -> bool {
    g.objc
        .object_class(receiver)
        .is_some_and(|name| name == class || g.objc.is_subclass_of(name, class))
}

fn create(
    g: &mut FrameworkState,
    a: &StubArgs,
    mem: &GuestMemory,
    receiver: Option<u64>,
    with_info: bool,
) -> Option<u64> {
    let name = a.args[2];
    let name_text = notification_name(g, a, mem, name)?;
    let object = a.args[3];
    let user_info = if with_info { a.args[4] } else { 0 };
    if receiver.is_none_or(|id| !g.notification_center.notifications.contains_key(&id))
        && g.notification_center.notifications.len() >= MAX_NOTIFICATIONS
    {
        return None;
    }
    let id = receiver.unwrap_or_else(|| g.objc.alloc_object(NOTIFICATION));
    g.notification_center.notifications.insert(
        id,
        Notification {
            name,
            name_text,
            object,
            user_info,
        },
    );
    Some(id)
}

pub(super) fn class_message(
    g: &mut FrameworkState,
    class: &str,
    selector: &str,
    a: &StubArgs,
    mem: &GuestMemory,
) -> Option<StubOutcome> {
    match (class, selector) {
        (CENTER, "defaultCenter") => {
            let id = match g.notification_center.default_center {
                Some(id) => id,
                None => {
                    let id = g.objc.alloc_object(CENTER);
                    g.notification_center.default_center = Some(id);
                    id
                }
            };
            Some(StubOutcome::Return(id))
        }
        (
            NOTIFICATION,
            "notificationWithName:object:" | "notificationWithName:object:userInfo:",
        ) => Some(StubOutcome::Return(
            create(g, a, mem, None, selector.ends_with("userInfo:")).unwrap_or(0),
        )),
        _ => None,
    }
}

fn matches_post(reg: &Registration, center: u64, info: &Notification) -> bool {
    reg.center == center
        && reg.name.as_ref().is_none_or(|name| name == &info.name_text)
        && (reg.object == 0 || reg.object == info.object)
}

fn remove(state: &mut State, center: u64, observer: u64, name: Option<&str>, object: u64) {
    state.observers.retain(|reg| {
        !(reg.center == center
            && reg.observer == observer
            && name.is_none_or(|name| reg.name.as_deref() == Some(name))
            && (object == 0 || reg.object == object))
    });
}

#[derive(Clone, Debug)]
struct Invocation {
    imp: u64,
    observer: u64,
    selector: u64,
}

fn callback(calls: Arc<Vec<Invocation>>, index: usize, note: u64) -> GuestCallback {
    let invocation = &calls[index];
    GuestCallback::new(
        invocation.imp,
        [
            invocation.observer,
            invocation.selector,
            note,
            0,
            0,
            0,
            0,
            0,
        ],
        move |_, _| {
            if index + 1 == calls.len() {
                GuestCallbackResult::Return(0)
            } else {
                GuestCallbackResult::Call(callback(calls.clone(), index + 1, note))
            }
        },
    )
}

fn post(g: &mut FrameworkState, center: u64, note: u64, mem: &GuestMemory) -> StubOutcome {
    let Some(info) = g.notification_center.notifications.get(&note) else {
        return StubOutcome::MissingMessage;
    };
    // Snapshot the matching registrations, like a synchronous enumeration.
    // No FrameworkState lock is held while a guest callback actually runs.
    let mut calls = Vec::new();
    for reg in g
        .notification_center
        .observers
        .iter()
        .filter(|reg| matches_post(reg, center, info))
    {
        let Some(class) = g.objc.object_class(reg.observer) else {
            continue;
        };
        let imp = g
            .indexed_guest_method_imp(mem, class, &reg.selector_name, false)
            .or_else(|| g.objc.lookup_guest_imp(class, &reg.selector_name));
        if let Some(imp) = imp.filter(|imp| mem.is_mapped(*imp, 4)) {
            calls.push(Invocation {
                imp,
                observer: reg.observer,
                selector: reg.selector,
            });
        }
    }
    if calls.is_empty() {
        StubOutcome::Return(0)
    } else {
        StubOutcome::GuestCallback(callback(Arc::new(calls), 0, note))
    }
}

pub(super) fn message(
    g: &mut FrameworkState,
    receiver: u64,
    selector: &str,
    a: &StubArgs,
    mem: &GuestMemory,
) -> Option<StubOutcome> {
    if object_is(g, receiver, NOTIFICATION) {
        return match selector {
            "initWithName:object:userInfo:" => Some(StubOutcome::Return(
                create(g, a, mem, Some(receiver), true).unwrap_or(0),
            )),
            "name" | "object" | "userInfo" => g
                .notification_center
                .notifications
                .get(&receiver)
                .map(|note| {
                    StubOutcome::Return(match selector {
                        "name" => note.name,
                        "object" => note.object,
                        _ => note.user_info,
                    })
                }),
            _ => None,
        };
    }
    if !object_is(g, receiver, CENTER) {
        return None;
    }
    match selector {
        "addObserver:selector:name:object:" => {
            let observer = a.args[2];
            let selector = a.args[3];
            let selector_name = g
                .objc
                .selector_name(selector)
                .map(str::to_owned)
                .or_else(|| mem.read_cstring(selector, 256).ok());
            let name = filter_name(g, a, mem, a.args[4]);
            let (Some(selector_name), Some(name)) = (selector_name, name) else {
                return Some(StubOutcome::MissingMessage);
            };
            if observer == 0
                || !selector_name.ends_with(':')
                || selector_name.matches(':').count() != 1
                || g.notification_center.observers.len() >= MAX_OBSERVERS
            {
                return Some(StubOutcome::MissingMessage);
            }
            g.notification_center.observers.push(Registration {
                center: receiver,
                observer,
                selector,
                selector_name,
                name,
                object: a.args[5],
            });
            Some(StubOutcome::Return(0))
        }
        "removeObserver:" => {
            remove(&mut g.notification_center, receiver, a.args[2], None, 0);
            Some(StubOutcome::Return(0))
        }
        "removeObserver:name:object:" => {
            let Some(name) = filter_name(g, a, mem, a.args[3]) else {
                return Some(StubOutcome::MissingMessage);
            };
            remove(
                &mut g.notification_center,
                receiver,
                a.args[2],
                name.as_deref(),
                a.args[4],
            );
            Some(StubOutcome::Return(0))
        }
        "postNotification:" => Some(post(g, receiver, a.args[2], mem)),
        "postNotificationName:object:" | "postNotificationName:object:userInfo:" => {
            let Some(name_text) = notification_name(g, a, mem, a.args[2]) else {
                return Some(StubOutcome::MissingMessage);
            };
            let info = Notification {
                name: a.args[2],
                name_text,
                object: a.args[3],
                user_info: if selector.ends_with("userInfo:") {
                    a.args[4]
                } else {
                    0
                },
            };
            if !g
                .notification_center
                .observers
                .iter()
                .any(|reg| matches_post(reg, receiver, &info))
            {
                return Some(StubOutcome::Return(0));
            }
            if g.notification_center.notifications.len() >= MAX_NOTIFICATIONS {
                return Some(StubOutcome::MissingMessage);
            }
            let note = g.objc.alloc_object(NOTIFICATION);
            g.notification_center.notifications.insert(note, info);
            Some(post(g, receiver, note, mem))
        }
        // Block and asynchronous observer APIs need block ownership and
        // queue integration. Leave these unsupported rather than fake success.
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn args(values: [u64; 8]) -> StubArgs<'static> {
        StubArgs {
            name: "objc_msgSend",
            args: values,
            fp: [0; 8],
            call_site: 0,
            guest_pc: 0,
            on_main_thread: true,
            sp: 0,
            all_regs: [0; 31],
            addr_names: Arc::new(HashMap::new()),
        }
    }

    fn result(value: Option<StubOutcome>) -> u64 {
        match value {
            Some(StubOutcome::Return(id)) => id,
            other => panic!("expected return, got {other:?}"),
        }
    }

    #[test]
    fn sdk_notification_data_words_keep_named_filters_distinct_from_nil_wildcard() {
        use crate::{install_framework_stubs, StubRegistry};
        let state = Arc::new(std::sync::Mutex::new(FrameworkState::new()));
        let mut reg = StubRegistry::with_builtins();
        install_framework_stubs(&mut reg, state.clone());
        let mut g = state.lock().unwrap();
        let mut mem = GuestMemory::new();
        mem.map_region(0x1000, 0x1000);
        let empty = args([0; 8]);
        let center = result(class_message(&mut g, CENTER, "defaultCenter", &empty, &mem));
        let class = g
            .objc
            .register_class("TestObserver", Some("NSObject"), vec![]);
        let observer = g.objc.alloc_object("TestObserver");
        let sel = g.objc.intern_selector("receive:");
        assert!(g.objc.add_method(class, sel, 0x1000));
        let mut ids = Vec::new();
        for (i, &name) in SDK_NAMES.iter().enumerate() {
            let id = u64::from(
                reg.data_word_u32(&format!("_{name}"))
                    .expect("bound notification pointer"),
            );
            assert_ne!(id, 0);
            assert_eq!(g.get_string(id), Some(name));
            assert!(!ids.contains(&id));
            ids.push(id);
            mem.write_u64(0x1100 + 8 * i as u64, id).unwrap();
        }
        let imported = |name: &str| {
            let i = SDK_NAMES.iter().position(|&n| n == name).unwrap();
            mem.read_u64(0x1100 + 8 * i as u64).unwrap()
        };
        let connect = imported("UIScreenDidConnectNotification");
        let disconnect = imported("UIScreenDidDisconnectNotification");
        let active = imported("UIApplicationDidBecomeActiveNotification");
        for name in [connect, disconnect] {
            let add = args([center, 0, observer, sel, name, 0, 0, 0]);
            assert_eq!(
                result(message(
                    &mut g,
                    center,
                    "addObserver:selector:name:object:",
                    &add,
                    &mem
                )),
                0
            );
        }
        let foreign_object = g.objc.alloc_object("FIRApp");
        let note = args([center, 0, active, foreign_object, 0, 0, 0, 0]);
        assert_eq!(
            result(message(
                &mut g,
                center,
                "postNotificationName:object:",
                &note,
                &mem
            )),
            0
        );
        assert!(g
            .notification_center
            .observers
            .iter()
            .all(|r| r.name.is_some()));
        let screen = g.objc.alloc_object("UIScreen");
        let note = args([center, 0, connect, screen, 0, 0, 0, 0]);
        assert!(matches!(
            message(&mut g, center, "postNotificationName:object:", &note, &mem),
            Some(StubOutcome::GuestCallback(_))
        ));
        // Explicit nil remains an intentional wildcard.
        let add = args([center, 0, observer, sel, 0, 0, 0, 0]);
        assert_eq!(
            result(message(
                &mut g,
                center,
                "addObserver:selector:name:object:",
                &add,
                &mem
            )),
            0
        );
        let note = args([center, 0, active, foreign_object, 0, 0, 0, 0]);
        assert!(matches!(
            message(&mut g, center, "postNotificationName:object:", &note, &mem),
            Some(StubOutcome::GuestCallback(_))
        ));
        assert_eq!(g.notification_center.observers.last().unwrap().name, None);
    }

    #[test]
    fn default_center_and_notification_payload() {
        let mut g = FrameworkState::new();
        let mem = GuestMemory::new();
        let empty = args([0; 8]);
        let center = result(class_message(&mut g, CENTER, "defaultCenter", &empty, &mem));
        assert_ne!(center, 0);
        assert_eq!(
            center,
            result(class_message(&mut g, CENTER, "defaultCenter", &empty, &mem))
        );
        let name = g.ns_string("Example".into());
        let object = g.objc.alloc_object("NSObject");
        let info = g.objc.alloc_object("NSDictionary");
        let payload = args([0, 0, name, object, info, 0, 0, 0]);
        let note = result(class_message(
            &mut g,
            NOTIFICATION,
            "notificationWithName:object:userInfo:",
            &payload,
            &mem,
        ));
        assert_eq!(result(message(&mut g, note, "name", &empty, &mem)), name);
        assert_eq!(
            result(message(&mut g, note, "object", &empty, &mem)),
            object
        );
        assert_eq!(
            result(message(&mut g, note, "userInfo", &empty, &mem)),
            info
        );
    }

    #[test]
    fn selector_registration_filters_and_removal() {
        let mut g = FrameworkState::new();
        let mut mem = GuestMemory::new();
        mem.map_region(0x1000, 0x1000);
        let empty = args([0; 8]);
        let center = result(class_message(&mut g, CENTER, "defaultCenter", &empty, &mem));
        let class = g
            .objc
            .register_class("ExampleObserver", Some("NSObject"), vec![]);
        let observer = g.objc.alloc_object("ExampleObserver");
        let sel = g.objc.intern_selector("receive:");
        assert!(g.objc.add_method(class, sel, 0x1000));
        let name = g.ns_string("example".into());
        let equal_name = g.ns_string("example".into());
        let other_name = g.ns_string("other".into());
        let object = g.objc.alloc_object("NSObject");
        let add = args([center, 0, observer, sel, name, object, 0, 0]);
        assert_eq!(
            result(message(
                &mut g,
                center,
                "addObserver:selector:name:object:",
                &add,
                &mem
            )),
            0
        );
        let post = |name, object| args([center, 0, name, object, 0, 0, 0, 0]);
        assert_eq!(
            result(message(
                &mut g,
                center,
                "postNotificationName:object:",
                &post(other_name, object),
                &mem
            )),
            0
        );
        assert_eq!(
            result(message(
                &mut g,
                center,
                "postNotificationName:object:",
                &post(equal_name, 0),
                &mem
            )),
            0
        );
        assert!(matches!(
            message(
                &mut g,
                center,
                "postNotificationName:object:",
                &post(equal_name, object),
                &mem
            ),
            Some(StubOutcome::GuestCallback(_))
        ));
        let remove = args([center, 0, observer, equal_name, object, 0, 0, 0]);
        assert_eq!(
            result(message(
                &mut g,
                center,
                "removeObserver:name:object:",
                &remove,
                &mem
            )),
            0
        );
        assert_eq!(
            result(message(
                &mut g,
                center,
                "postNotificationName:object:",
                &post(name, object),
                &mem
            )),
            0
        );
        assert!(g.notification_center.observers.is_empty());
    }
}
