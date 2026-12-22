//! Exercise the actual StoreKit bridge with a synthetic guest request delegate.
use std::sync::{Arc, Mutex};
use wineglass_frameworks::{install_framework_stubs, FrameworkState};
use wineglass_runtime::{stubs::StubOutcome, GuestMemory, StubRegistry};

#[test]
fn unavailable_storekit_callback_is_async_and_never_fabricates_products() {
    let state = Arc::new(Mutex::new(FrameworkState::new()));
    let mut reg = StubRegistry::new();
    install_framework_stubs(&mut reg, state.clone());
    let mut mem = GuestMemory::new();
    let (delegate, selector, ids, request, cancelled) = {
        let mut s = state.lock().unwrap();
        let cls = s
            .objc
            .register_class("StoreTestDelegate", Some("NSObject"), vec![]);
        let selector = s.objc.intern_selector("request:didFailWithError:");
        assert!(s.objc.add_method(cls, selector, 0x2000));
        (
            s.objc.alloc_object("StoreTestDelegate"),
            selector,
            s.objc.alloc_object("NSMutableSet"),
            s.objc.alloc_object("SKProductsRequest"),
            s.objc.alloc_object("SKProductsRequest"),
        )
    };
    let mut send = |o, name: &str, arg| {
        let sel = state.lock().unwrap().objc.intern_selector(name);
        match reg.dispatch(
            "_objc_msgSend",
            [o, sel, arg, 0, 0, 0, 0, 0],
            0,
            0,
            0,
            &mut mem,
        ) {
            Some(StubOutcome::Return(v)) => v,
            other => panic!("unexpected {other:?} for {name}"),
        }
    };
    for r in [request, cancelled] {
        assert_eq!(send(r, "initWithProductIdentifiers:", ids), r);
        assert_eq!(send(r, "setDelegate:", delegate), 0);
        assert_eq!(send(r, "delegate", 0), delegate);
    }
    assert!(state.lock().unwrap().take_storekit_work().is_empty());
    assert_eq!(send(request, "start", 0), 0);
    assert_eq!(send(request, "start", 0), 0);
    assert_eq!(send(cancelled, "start", 0), 0);
    assert_eq!(send(cancelled, "cancel", 0), 0);
    let work = state.lock().unwrap().take_storekit_work();
    assert_eq!(work.len(), 1);
    let (imp, args) = work[0];
    assert_eq!(imp, 0x2000);
    assert_eq!(&args[..3], &[delegate, selector, request]);
    assert_eq!(
        state.lock().unwrap().objc.object_class(args[3]),
        Some("NSError")
    );
    let domain = send(args[3], "domain", 0);
    assert_eq!(
        state.lock().unwrap().get_string(domain),
        Some("SKErrorDomain")
    );
    assert_eq!(send(args[3], "code", 0), 0);
    let desc = send(args[3], "localizedDescription", 0);
    assert_eq!(
        state.lock().unwrap().get_string(desc),
        Some("StoreKit is unavailable in this runtime")
    );
    assert!(state.lock().unwrap().take_storekit_work().is_empty());
}
