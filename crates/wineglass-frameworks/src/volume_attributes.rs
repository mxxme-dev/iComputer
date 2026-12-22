//! NSFileManager capacity for the guest app's mounted Documents/Library/tmp.
use crate::{bundle_file_manager, FrameworkState, GuestMemory, StubOutcome, StubRegistry};
use std::collections::{HashMap, HashSet};
use std::io;
use std::sync::{Arc, Mutex};
use wineglass_runtime::stubs::StubArgs;

#[derive(Default, Debug, Clone)]
pub(super) struct State {
    keys: Option<(u64, u64)>,
    numbers: HashMap<u64, u64>,
    errors: HashSet<u64>,
}

pub(super) fn install(reg: &mut StubRegistry, shared: &Arc<Mutex<FrameworkState>>) {
    let mut g = shared.lock().unwrap();
    let (total, free) = match g.volume_attributes.keys {
        Some(keys) => keys,
        None => {
            let total = g.ns_string("NSFileSystemSize".into());
            let free = g.ns_string("NSFileSystemFreeSize".into());
            g.volume_attributes.keys = Some((total, free));
            (total, free)
        }
    };
    // These are Foundation NSString *const data imports, not function addresses.
    if let (Ok(x), Ok(y)) = (u32::try_from(total), u32::try_from(free)) {
        reg.register_data_word_u32("NSFileSystemSize", x);
        reg.register_data_word_u32("NSFileSystemFreeSize", y);
    }
}

fn number(g: &mut FrameworkState, n: u64) -> u64 {
    let id = g.objc.alloc_object("NSNumber");
    g.volume_attributes.numbers.insert(id, n);
    id
}

fn fail(g: &mut FrameworkState, m: &mut GuestMemory, out: u64, kind: io::ErrorKind) -> u64 {
    if out == 0 || !m.is_mapped(out, 8) {
        return 0;
    }
    let (code, desc) = match kind {
        io::ErrorKind::NotFound => (260, "The app directory does not exist."),
        io::ErrorKind::PermissionDenied => (257, "The app directory is not accessible."),
        io::ErrorKind::InvalidInput => (258, "The path is not a mounted app directory."),
        _ => (
            256,
            "The app directory's filesystem information could not be read.",
        ),
    };
    let err = g.objc.alloc_object("NSError");
    g.errors.insert(err, (code, desc.into()));
    g.volume_attributes.errors.insert(err);
    let _ = m.write_u64(out, err);
    0
}

pub(super) fn message(
    g: &mut FrameworkState,
    obj: u64,
    sel: &str,
    a: &StubArgs,
    m: &mut GuestMemory,
) -> Option<StubOutcome> {
    if matches!(
        sel,
        "unsignedLongLongValue" | "unsignedIntegerValue" | "longLongValue" | "integerValue"
    ) {
        return g
            .volume_attributes
            .numbers
            .get(&obj)
            .copied()
            .map(StubOutcome::Return);
    }
    if sel == "domain" && g.volume_attributes.errors.contains(&obj) {
        return Some(StubOutcome::Return(
            g.ns_string("NSCocoaErrorDomain".into()),
        ));
    }
    if sel != "attributesOfFileSystemForPath:error:"
        || !g
            .objc
            .object_class(obj)
            .is_some_and(|c| c == "NSFileManager" || g.objc.is_subclass_of(c, "NSFileManager"))
    {
        return None;
    }
    let out = a.args[3];
    let values = (|| {
        let container = g.container.as_ref().ok_or(io::ErrorKind::NotFound)?;
        let guest = bundle_file_manager::path_string(g, a, m, a.args[2])
            .ok_or(io::ErrorKind::InvalidInput)?;
        wineglass_host::app_storage::volume_capacity(&container.root, guest.as_ref())
            .map_err(|e| e.kind())
    })();
    let (total, free) = match values {
        Ok(v) => v,
        Err(e) => return Some(StubOutcome::Return(fail(g, m, out, e))),
    };
    let (k_total, k_free) = g.volume_attributes.keys?;
    let total = number(g, total);
    let free = number(g, free);
    let dict = g.objc.alloc_object("NSDictionary");
    g.dictionaries
        .insert(dict, vec![(k_total, total), (k_free, free)]);
    if out != 0 && m.is_mapped(out, 8) {
        let _ = m.write_u64(out, 0);
    }
    Some(StubOutcome::Return(dict))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{install_framework_stubs, AppContainer};

    #[test]
    fn guest_volume_attributes_export_real_64_bit_numbers_and_nserror() {
        let root = std::env::temp_dir().join(format!(
            "wineglass-volume-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir(&root).unwrap();
        std::fs::create_dir(root.join("Documents")).unwrap();
        struct Fixture(std::path::PathBuf);
        impl Drop for Fixture {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir(self.0.join("Documents"));
                let _ = std::fs::remove_dir(&self.0);
            }
        }
        let fixture = Fixture(root);
        let mut g = FrameworkState::new();
        g.container = Some(AppContainer {
            id: "local.test".into(),
            root: fixture.0.clone(),
            files: Default::default(),
            landscape: false,
            hidden: false,
        });
        let mgr = g.objc.alloc_object("NSFileManager");
        let documents = g.ns_string("/home/Documents".into());
        let traversal = g.ns_string("/home/Documents/../other".into());
        let host_path = g.ns_string(fixture.0.display().to_string());
        let large = number(&mut g, 0x1_0000_0123);
        let shared = Arc::new(Mutex::new(g));
        let mut r = StubRegistry::with_builtins();
        install_framework_stubs(&mut r, shared.clone());
        let totalkey = u64::from(r.data_word_u32("_NSFileSystemSize").unwrap());
        let freekey = u64::from(r.data_word_u32("_NSFileSystemFreeSize").unwrap());
        let mut m = GuestMemory::new();
        m.map_region(0x1000, 0x1000);
        let mut msg = |m: &mut GuestMemory, obj, sel: &str, x, y| {
            let sel = shared.lock().unwrap().objc.intern_selector(sel);
            match r.dispatch("objc_msgSend", [obj, sel, x, y, 0, 0, 0, 0], 0, 0, 0, m) {
                Some(StubOutcome::Return(n)) => n,
                o => panic!("unexpected {o:?}"),
            }
        };
        let dict = msg(
            &mut m,
            mgr,
            "attributesOfFileSystemForPath:error:",
            documents,
            0x1000,
        );
        assert_ne!(dict, 0);
        assert_eq!(m.read_u64(0x1000).unwrap(), 0);
        let total = msg(&mut m, dict, "objectForKey:", totalkey, 0);
        let free = msg(&mut m, dict, "objectForKey:", freekey, 0);
        let total = msg(&mut m, total, "unsignedLongLongValue", 0, 0);
        let free = msg(&mut m, free, "unsignedLongLongValue", 0, 0);
        assert_eq!(
            total,
            wineglass_host::app_storage::volume_capacity(&fixture.0, "/home/Documents")
                .unwrap()
                .0
        );
        assert!(total > 0 && free <= total);
        assert_eq!(
            msg(&mut m, large, "unsignedLongLongValue", 0, 0),
            0x1_0000_0123
        );
        for bad in [traversal, host_path] {
            assert_eq!(
                msg(
                    &mut m,
                    mgr,
                    "attributesOfFileSystemForPath:error:",
                    bad,
                    0x1000
                ),
                0
            );
            let err = m.read_u64(0x1000).unwrap();
            assert_ne!(err, 0);
            assert_eq!(msg(&mut m, err, "code", 0, 0), 258);
            let domain = msg(&mut m, err, "domain", 0, 0);
            assert_eq!(
                shared.lock().unwrap().get_string(domain),
                Some("NSCocoaErrorDomain")
            );
        }
    }
}
