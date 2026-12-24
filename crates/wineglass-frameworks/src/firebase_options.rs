//! Offline options lookup and in-process default configuration for Firebase C++.
//! No backend services, network transport, analytics, login, or tokens.
mod local_app;
pub(super) use local_app::{auth_message, class_message, instance_message, remote_message};

use super::FrameworkState;
use std::io::Cursor;

const FILE: &str = "GoogleService-Info.plist";
const FIELDS: [(&str, &str); 8] = [
    ("googleAppID", "GOOGLE_APP_ID"),
    ("APIKey", "API_KEY"),
    ("bundleID", "BUNDLE_ID"),
    ("GCMSenderID", "GCM_SENDER_ID"),
    ("databaseURL", "DATABASE_URL"),
    ("storageBucket", "STORAGE_BUCKET"),
    ("projectID", "PROJECT_ID"),
    ("clientID", "CLIENT_ID"),
];

#[derive(Default, Debug, Clone)]
pub(super) struct State {
    object: Option<u64>,
    strings: [u64; FIELDS.len()],
    local: local_app::Registry,
}

impl State {
    // Limit this to the actual object we synthesized; never intercept another
    // object's APIKey or any messages sent to a linked SDK.
    pub(super) fn property(&self, receiver: u64, selector: &str) -> Option<u64> {
        if receiver == 0 || self.object != Some(receiver) {
            return None;
        }
        let i = FIELDS.iter().position(|&(name, _)| name == selector)?;
        Some(self.strings[i])
    }
}

pub(super) fn default_object(g: &mut FrameworkState) -> u64 {
    if let Some(id) = g.firebase_options.object {
        return id;
    }
    let Some(container) = &g.container else {
        return 0;
    };
    // Read only the main app's bundled resource, never the host filesystem or
    // configuration from another app. Do not write property values to the log.
    let parsed = container.files.get(FILE).and_then(|bytes| {
        if bytes.len() > 256 * 1024 {
            return None;
        }
        plist::Value::from_reader(Cursor::new(bytes.as_slice())).ok()
    });
    let Some(dict) = parsed.as_ref().and_then(plist::Value::as_dictionary) else {
        g.firebase_options.object = Some(0);
        return 0;
    };
    let mut strings = [0; FIELDS.len()];
    for (i, &(_, key)) in FIELDS.iter().enumerate() {
        if let Some(value) = dict.get(key).and_then(plist::Value::as_string) {
            strings[i] = g.ns_string(value.into());
        }
    }
    let id = g.objc.alloc_object("FIROptions");
    g.firebase_options.object = Some(id);
    g.firebase_options.strings = strings;
    id
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{install_framework_stubs, AppContainer, GuestMemory, StubOutcome, StubRegistry};
    use std::sync::{Arc, Mutex};

    fn framework(file: Option<(&str, Vec<u8>)>) -> FrameworkState {
        let mut g = FrameworkState::new();
        g.offline = true;
        g.container = Some(AppContainer {
            id: "local.test".into(),
            root: Default::default(),
            files: file
                .into_iter()
                .map(|(name, bytes)| (name.to_owned(), Arc::new(bytes)))
                .collect(),
            hidden: false,
            landscape: false,
        });
        g
    }

    #[test]
    fn offline_firebase_options_round_trip_guest_messages() {
        let mut d = plist::Dictionary::new();
        for &(_, key) in &FIELDS {
            if key != "DATABASE_URL" && key != "GCM_SENDER_ID" {
                d.insert(key.into(), plist::Value::String(format!("test-{key}")));
            }
        }
        d.insert("GCM_SENDER_ID".into(), plist::Value::Boolean(false));
        let mut bytes = vec![];
        plist::Value::Dictionary(d)
            .to_writer_binary(&mut bytes)
            .unwrap();
        let state = Arc::new(Mutex::new(framework(Some((FILE, bytes)))));
        let mut reg = StubRegistry::with_builtins();
        install_framework_stubs(&mut reg, state.clone());
        let mut mem = GuestMemory::new();
        let cls = state
            .lock()
            .unwrap()
            .objc
            .register_class("FIROptions", Some("NSObject"), vec![]);
        let mut send = |obj, sel: &str| {
            let sel = state.lock().unwrap().objc.intern_selector(sel);
            let ret = reg.dispatch(
                "objc_msgSend",
                [obj, sel, 0, 0, 0, 0, 0, 0],
                0,
                0,
                0,
                &mut mem,
            );
            match ret {
                Some(StubOutcome::Return(n)) => n,
                x => panic!("unexpected objc_msgSend result: {x:?}"),
            }
        };
        let obj = send(cls, "defaultOptions");
        assert_ne!(obj, 0);
        assert_eq!(obj, send(cls, "defaultOptions"));
        for &(sel, key) in &FIELDS {
            let id = send(obj, sel);
            if key == "DATABASE_URL" || key == "GCM_SENDER_ID" {
                assert_eq!(id, 0, "{sel}: missing or not a string");
            } else {
                let expected = format!("test-{key}");
                assert_eq!(
                    state.lock().unwrap().get_string(id),
                    Some(expected.as_str())
                );
            }
        }
        let g = state.lock().unwrap();
        assert_eq!(g.firebase_options.property(cls, "APIKey"), None);
        assert_eq!(g.firebase_options.property(obj, "otherProperty"), None);
    }

    #[test]
    fn offline_firebase_options_reject_wrong_location_and_invalid_plists() {
        let bad = b"not a plist".to_vec();
        let mut array = vec![];
        plist::Value::Array(vec![])
            .to_writer_xml(&mut array)
            .unwrap();
        for file in [
            None,
            Some((FILE, bad)),
            Some((FILE, array)),
            Some((
                "Frameworks/Other.framework/GoogleService-Info.plist",
                b"<plist><dict/></plist>".to_vec(),
            )),
        ] {
            let mut g = framework(file);
            assert_eq!(default_object(&mut g), 0);
            assert_eq!(g.firebase_options.property(0, "APIKey"), None);
        }
    }
}
