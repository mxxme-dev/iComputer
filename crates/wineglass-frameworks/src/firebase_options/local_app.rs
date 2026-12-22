//! Only the default, in-process configuration for an offline app. This is not
//! a backend, an installation identity, an authorization decision, or a token.

use super::{default_object, FrameworkState, FIELDS};
use crate::{bundle_file_manager, GuestMemory};
use std::collections::HashMap;
use wineglass_runtime::stubs::StubArgs;

type Values = [u64; FIELDS.len()];
const DEFAULT_NAME: &str = "__FIRAPP_DEFAULT";
const SET: [&str; FIELDS.len()] = [
    "setGoogleAppID:",
    "setAPIKey:",
    "setBundleID:",
    "setGCMSenderID:",
    "setDatabaseURL:",
    "setStorageBucket:",
    "setProjectID:",
    "setClientID:",
];
#[derive(Clone, Copy, Debug)]
struct Options {
    values: Values,
    editable: bool,
}
#[derive(Clone, Copy, Debug)]
struct App {
    id: u64,
    name: u64,
    values: Values,
}
#[derive(Default, Debug, Clone)]
pub(super) struct Registry {
    instances: HashMap<u64, Options>,
    app: Option<App>,
}

fn text(g: &FrameworkState, obj: u64, a: &StubArgs, m: &GuestMemory) -> Option<String> {
    if let Some(value) = bundle_file_manager::path_string(g, a, m, obj) {
        return Some(value.into_owned());
    }
    // The existing bounded bridge omits empty CFStrings because an empty
    // bundle path is never useful. The SDK initializes its builder with @"".
    if obj == 0 {
        return None;
    }
    let isa = crate::mask48(m.read_u64(obj).ok()?);
    if a.addr_names.get(&isa)?.trim_start_matches('_') == "CFConstantStringClassReference"
        && m.read_u64(obj.checked_add(24)?).ok()? == 0
    {
        return Some(String::new());
    }
    None
}

fn copy_string(g: &mut FrameworkState, obj: u64, a: &StubArgs, m: &GuestMemory) -> Option<u64> {
    if obj == 0 {
        return Some(0);
    }
    let value = text(g, obj, a, m)?;
    Some(g.ns_string(value))
}

fn known_options(g: &FrameworkState, obj: u64) -> Option<Values> {
    if obj == 0 {
        return None;
    }
    if g.firebase_options.object == Some(obj) {
        return Some(g.firebase_options.strings);
    }
    Some(g.firebase_options.local.instances.get(&obj)?.values)
}

fn matches_main_bundle(g: &FrameworkState, proposed: Values) -> bool {
    let val = |id| g.get_string(id).filter(|s| !s.is_empty());
    let bundled = g.firebase_options.strings;
    if [0, 1, 2, 3, 6]
        .into_iter()
        .any(|i| val(proposed[i]).is_none())
        || (0..FIELDS.len()).any(|i| val(proposed[i]) != val(bundled[i]))
        || val(proposed[2]) != g.container.as_ref().map(|c| c.id.as_str())
    {
        return false;
    }
    // Only the known iOS config format is modeled. Match the actual project
    // number and the exact options shipped with this app; never create IDs.
    let mut parts = val(proposed[0]).unwrap().split(':');
    let (Some("1"), Some(project), Some("ios"), Some(id), None) = (
        parts.next(),
        parts.next(),
        parts.next(),
        parts.next(),
        parts.next(),
    ) else {
        return false;
    };
    !project.is_empty()
        && project.bytes().all(|c| c.is_ascii_digit())
        && Some(project) == val(proposed[3])
        && !id.is_empty()
        && id.bytes().all(|c| c.is_ascii_hexdigit())
}

fn configure(g: &mut FrameworkState, obj: u64) {
    if default_object(g) == 0 {
        return;
    }
    let Some(values) = known_options(g, obj) else {
        return;
    };
    if !matches_main_bundle(g, values) {
        eprintln!("[wineglass:firebase] local configuration refused: not the main bundle's supported iOS options");
        return;
    }
    if g.firebase_options.local.app.is_some() {
        return;
    }
    let id = g.objc.alloc_object("FIRApp");
    let name = g.ns_string(DEFAULT_NAME.into());
    g.firebase_options.local.app = Some(App { id, name, values });
    eprintln!(
        "[wineglass:firebase] configured local default app (offline; no backend services started)"
    );
}

fn eligible(g: &FrameworkState) -> bool {
    g.offline
        && !g.guest_classes.contains_key("FIROptions")
        && !g.guest_classes.contains_key("FIRApp")
}

pub(crate) fn class_message(
    g: &mut FrameworkState,
    class: &str,
    sel: &str,
    a: &StubArgs,
    m: &GuestMemory,
) -> Option<u64> {
    if class != "FIRApp" || !eligible(g) {
        return None;
    }
    match sel {
        "defaultApp" => Some(g.firebase_options.local.app.map_or(0, |x| x.id)),
        "isDefaultAppConfigured" => Some(u64::from(g.firebase_options.local.app.is_some())),
        "appNamed:" => {
            let yes = text(g, a.args[2], a, m).as_deref() == Some(DEFAULT_NAME);
            Some(if yes {
                g.firebase_options.local.app.map_or(0, |x| x.id)
            } else {
                0
            })
        }
        "configureWithOptions:" => {
            configure(g, a.args[2]);
            Some(0)
        }
        _ => None,
    }
}

pub(crate) fn instance_message(
    g: &mut FrameworkState,
    obj: u64,
    sel: &str,
    a: &StubArgs,
    m: &GuestMemory,
) -> Option<u64> {
    if !matches!(g.objc.object_class(obj), Some("FIROptions" | "FIRApp")) || !eligible(g) {
        return None;
    }
    if let Some(app) = g.firebase_options.local.app.filter(|x| x.id == obj) {
        return match sel {
            "name" => Some(app.name),
            "isDefaultApp" => Some(1),
            "options" => {
                let copy = g.objc.alloc_object("FIROptions");
                g.firebase_options.local.instances.insert(
                    copy,
                    Options {
                        values: app.values,
                        editable: false,
                    },
                );
                Some(copy)
            }
            _ => None,
        };
    }
    if g.objc.object_class(obj) != Some("FIROptions") {
        return None;
    }
    if sel == "initWithGoogleAppID:GCMSenderID:" {
        if g.firebase_options.object == Some(obj)
            || g.firebase_options.local.instances.contains_key(&obj)
        {
            return None;
        }
        let mut values = [0; FIELDS.len()];
        values[0] = copy_string(g, a.args[2], a, m)?;
        values[3] = copy_string(g, a.args[3], a, m)?;
        if let Some(id) = g.container.as_ref().map(|c| c.id.clone()) {
            values[2] = g.ns_string(id);
        }
        g.firebase_options.local.instances.insert(
            obj,
            Options {
                values,
                editable: true,
            },
        );
        return Some(obj);
    }
    let options = *g.firebase_options.local.instances.get(&obj)?;
    if let Some(i) = FIELDS.iter().position(|&(getter, _)| getter == sel) {
        return Some(options.values[i]);
    }
    let i = SET.iter().position(|&setter| setter == sel)?;
    if !options.editable {
        return None;
    }
    let copied = copy_string(g, a.args[2], a, m)?;
    g.firebase_options.local.instances.get_mut(&obj)?.values[i] = copied;
    Some(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{install_framework_stubs, AppContainer, StubOutcome, StubRegistry};
    use std::sync::{Arc, Mutex};

    #[test]
    fn offline_firebase_local_app_uses_valid_bundle_and_snapshots_options() {
        let mut d = plist::Dictionary::new();
        for (i, key) in [
            (0, "1:7:ios:ab"),
            (1, "test-only-key"),
            (2, "local.test"),
            (3, "7"),
            (6, "test-project"),
        ] {
            d.insert(FIELDS[i].1.into(), plist::Value::String(key.into()));
        }
        let mut bytes = vec![];
        plist::Value::Dictionary(d)
            .to_writer_binary(&mut bytes)
            .unwrap();
        let mut g = FrameworkState::new();
        g.offline = true;
        g.container = Some(AppContainer {
            id: "local.test".into(),
            root: Default::default(),
            files: [(super::super::FILE.into(), Arc::new(bytes))]
                .into_iter()
                .collect(),
            hidden: false,
            landscape: false,
        });
        let cls = g.objc.register_class("FIRApp", Some("NSObject"), vec![]);
        let opt = g
            .objc
            .register_class("FIROptions", Some("NSObject"), vec![]);
        let builder = g.objc.alloc_object("FIROptions");
        let empty = g.ns_string(String::new());
        let wrong = g.ns_string("different-project".into());
        let s = Arc::new(Mutex::new(g));
        let mut reg = StubRegistry::with_builtins();
        install_framework_stubs(&mut reg, s.clone());
        let mut m = GuestMemory::new();
        let mut msg = |obj, sel: &str, x, y| {
            let sel = s.lock().unwrap().objc.intern_selector(sel);
            match reg.dispatch(
                "objc_msgSend",
                [obj, sel, x, y, 0, 0, 0, 0],
                0,
                0,
                0,
                &mut m,
            ) {
                Some(StubOutcome::Return(n)) => n,
                other => panic!("unexpected {other:?}"),
            }
        };
        assert_eq!(msg(cls, "defaultApp", 0, 0), 0);
        let source = msg(opt, "defaultOptions", 0, 0);
        assert_eq!(
            msg(builder, "initWithGoogleAppID:GCMSenderID:", empty, empty),
            builder
        );
        let bid = msg(builder, "bundleID", 0, 0);
        assert_eq!(s.lock().unwrap().get_string(bid), Some("local.test"));
        msg(cls, "configureWithOptions:", builder, 0);
        assert_eq!(msg(cls, "defaultApp", 0, 0), 0);
        for (i, &(get, _)) in FIELDS.iter().enumerate() {
            let value = msg(source, get, 0, 0);
            if value != 0 {
                msg(builder, SET[i], value, 0);
            }
        }
        msg(builder, "setProjectID:", wrong, 0);
        msg(cls, "configureWithOptions:", builder, 0);
        assert_eq!(msg(cls, "defaultApp", 0, 0), 0);
        let project = msg(source, "projectID", 0, 0);
        msg(builder, "setProjectID:", project, 0);
        msg(cls, "configureWithOptions:", builder, 0);
        let app = msg(cls, "defaultApp", 0, 0);
        assert_ne!(app, 0);
        assert_eq!(msg(cls, "isDefaultAppConfigured", 0, 0), 1);
        assert_eq!(msg(app, "isDefaultApp", 0, 0), 1);
        let name = msg(app, "name", 0, 0);
        assert_eq!(msg(cls, "appNamed:", name, 0), app);
        assert_eq!(msg(cls, "appNamed:", wrong, 0), 0);
        msg(builder, "setProjectID:", wrong, 0);
        let copy = msg(app, "options", 0, 0);
        let old = msg(copy, "projectID", 0, 0);
        assert_eq!(s.lock().unwrap().get_string(old), Some("test-project"));
        assert_ne!(copy, builder);
        s.lock().unwrap().offline = false;
        assert_eq!(msg(cls, "defaultApp", 0, 0), 0);
    }
}
