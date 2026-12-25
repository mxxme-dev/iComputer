//! objc_msgSendSuper2 carries the defining class (or defining metaclass),
//! unlike historical objc_msgSendSuper, which carries the superclass.
//! Resolve raw, indexed compiler class identities and validated ancestry.
//! Synthetic handles historically used by the modeled UIKit lane are left
//! to its compatibility dispatch; do not reinterpret an arbitrary pointer.
use super::{
    guest_objc_class_name, mask48, resolve_class_name_from_value, FrameworkState, GuestMemory,
};
use std::collections::HashMap;

pub(super) enum Resolution {
    NotRaw,
    Invalid,
    Raw {
        defining: String,
        parent: String,
        is_meta: bool,
    },
}
fn raw_ancestor(m: &GuestMemory, mut class: u64, ancestor: u64) -> bool {
    for _ in 0..64 {
        if class == ancestor {
            return true;
        }
        if class == 0 || class & 7 != 0 {
            return false;
        }
        let Some(next) = class
            .checked_add(8)
            .and_then(|p| m.read_u64(p).ok())
            .map(mask48)
        else {
            return false;
        };
        if next == class {
            return false;
        }
        class = next;
    }
    false
}
pub(super) fn resolve(
    g: &FrameworkState,
    m: &GuestMemory,
    imports: &HashMap<u64, String>,
    receiver: u64,
    value: u64,
) -> Resolution {
    let value = mask48(value);
    if value == 0 {
        return Resolution::NotRaw;
    }
    let mut found = g.guest_classes.iter().find_map(|(name, &class)| {
        if class == value {
            Some((name.clone(), class, false))
        } else if m.read_u64(class).ok().map(mask48) == Some(value) {
            Some((name.clone(), class, true))
        } else {
            None
        }
    });
    if found.is_none() {
        if let Some(name) = g.class_metadata.get(&value) {
            found = Some((name.clone(), value, false));
        }
    }
    let Some((defining, class, is_meta)) = found else {
        return Resolution::NotRaw;
    };
    if guest_objc_class_name(m, class).0 != defining {
        return Resolution::Invalid;
    }
    // Ensure the receiver's actual class ancestry contains the defining
    // class. Synthetic registered objects may use an opaque non-mapped ID;
    // their registered ancestry is also an explicitly known identity.
    let actual = if is_meta {
        g.indexed_class_target(m, receiver)
            .and_then(|(c, meta)| (!meta).then_some(c))
    } else {
        m.read_u64(receiver).ok().map(mask48)
    };
    let ancestor = actual.is_some_and(|c| raw_ancestor(m, c, class))
        || (!is_meta
            && g.objc
                .object_class(receiver)
                .is_some_and(|c| g.objc.is_subclass_of(c, &defining)));
    if !ancestor {
        return Resolution::Invalid;
    }
    let Some(parent) = class
        .checked_add(8)
        .and_then(|p| m.read_u64(p).ok())
        .map(mask48)
        .filter(|&p| p != 0 && p != class)
    else {
        return Resolution::Invalid;
    };
    let Some(parent_name) = resolve_class_name_from_value(&g.objc, m, imports, parent) else {
        return Resolution::Invalid;
    };
    if parent_name == defining {
        return Resolution::Invalid;
    }
    if is_meta {
        // A class-method super call starts in the parent metaclass table.
        // Confirm the defining metaclass's actual chain agrees with its
        // class's superclass, either by exact local ISA or bound class name.
        let Some(meta_parent) = value
            .checked_add(8)
            .and_then(|p| m.read_u64(p).ok())
            .map(mask48)
            .filter(|&p| p != 0 && p != value)
        else {
            return Resolution::Invalid;
        };
        if m.read_u64(parent).ok().map(mask48) != Some(meta_parent)
            && resolve_class_name_from_value(&g.objc, m, imports, meta_parent).as_deref()
                != Some(parent_name.as_str())
        {
            return Resolution::Invalid;
        }
    }
    Resolution::Raw {
        defining,
        parent: parent_name,
        is_meta,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn class(
        m: &mut GuestMemory,
        g: &mut FrameworkState,
        p: u64,
        isa: u64,
        parent: u64,
        ro: u64,
        name: &str,
    ) {
        m.write_u64(p, isa).unwrap();
        m.write_u64(p + 8, parent).unwrap();
        m.write_u64(p + 32, ro | 2).unwrap();
        m.write_u64(ro + 24, ro + 64).unwrap();
        m.write_bytes(ro + 64, format!("{name}\0").as_bytes())
            .unwrap();
        g.guest_classes.insert(name.into(), p);
    }
    #[test]
    fn actual_super_dispatch_never_reenters_child_initializer() {
        use crate::{install_framework_stubs, StubOutcome, StubRegistry};
        use std::sync::{Arc, Mutex};
        let state = Arc::new(Mutex::new(FrameworkState::new()));
        let mut reg = StubRegistry::with_builtins();
        install_framework_stubs(&mut reg, state.clone());
        let mut m = GuestMemory::new();
        m.map_region(0x10000, 0x5000);
        let (parent, meta_parent, child, meta_child, object, super_record) =
            (0x10100, 0x10200, 0x10300, 0x10400, 0x10500, 0x10600);
        let selector = {
            let mut g = state.lock().unwrap();
            class(
                &mut m,
                &mut g,
                parent,
                meta_parent,
                0x7000,
                0x11000,
                "Parent",
            );
            class(&mut m, &mut g, child, meta_child, parent, 0x11200, "Child");
            g.guest_method_replacements
                .insert((parent, "init".into()), 0x13000);
            g.guest_method_replacements
                .insert((child, "init".into()), 0x13010);
            g.objc.intern_selector("init")
        };
        m.write_u64(object, child).unwrap();
        m.write_u64(super_record, object).unwrap();
        m.write_u64(super_record + 8, child).unwrap();
        assert_eq!(
            reg.dispatch(
                "objc_msgSendSuper2",
                [super_record, selector, 0, 0, 0, 0, 0, 0],
                0,
                0,
                0,
                &mut m
            ),
            Some(StubOutcome::CallGuestWithArgs(
                0x13000,
                [object, selector, 0, 0, 0, 0, 0, 0]
            ))
        );
    }
    #[test]
    fn actual_unregistered_swift_class_uses_bound_raw_superclass() {
        let mut g = FrameworkState::new();
        let mut m = GuestMemory::new();
        m.map_region(0x10000, 0x5000);
        let (defining, meta, receiver, root) = (0x10100, 0x10300, 0x10800, 0x7000);
        class(
            &mut m,
            &mut g,
            defining,
            meta,
            root,
            0x10500,
            "_TtCExampleSession",
        );
        m.write_u64(receiver, defining).unwrap();
        let imports = HashMap::from([(root, "_OBJC_CLASS_$_NSObject".to_owned())]);
        assert!(!g.class_metadata.contains_key(&defining));
        assert!(
            matches!(resolve(&g,&m,&imports,receiver,defining),Resolution::Raw{parent,is_meta:false,..} if parent=="NSObject")
        );
        m.write_u64(receiver, 0x10900).unwrap();
        assert!(matches!(
            resolve(&g, &m, &imports, receiver, defining),
            Resolution::Invalid
        ));
        assert!(matches!(
            resolve(&g, &m, &imports, receiver, root),
            Resolution::NotRaw
        ));
    }
    #[test]
    fn raw_metaclass_super_uses_parent_class_method_namespace() {
        let mut g = FrameworkState::new();
        let mut m = GuestMemory::new();
        m.map_region(0x10000, 0x5000);
        let (parent, meta_parent, child, meta_child) = (0x10100, 0x10200, 0x10300, 0x10400);
        class(
            &mut m,
            &mut g,
            parent,
            meta_parent,
            0x7000,
            0x11000,
            "Parent",
        );
        class(&mut m, &mut g, child, meta_child, parent, 0x11200, "Child");
        m.write_u64(meta_child + 8, meta_parent).unwrap();
        assert!(
            matches!(resolve(&g,&m,&HashMap::new(),child,meta_child),Resolution::Raw{parent,is_meta:true,..} if parent=="Parent")
        );
        m.write_u64(meta_child + 8, 0x7000).unwrap();
        assert!(matches!(
            resolve(&g, &m, &HashMap::new(), child, meta_child),
            Resolution::Invalid
        ));
    }
}
