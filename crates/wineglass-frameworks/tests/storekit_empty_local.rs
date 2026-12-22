//! Local storefront tests: empty inventory, real input identifiers and no payment capability.
use std::sync::{Arc, Mutex};
use wineglass_frameworks::{install_framework_stubs, FrameworkState};
use wineglass_runtime::{stubs::StubOutcome, GuestMemory, StubRegistry};

#[test]
fn empty_local_store_is_opt_in_and_only_works_offline() {
    let state = Arc::new(Mutex::new(FrameworkState::new()));
    let mut reg = StubRegistry::new();
    install_framework_stubs(&mut reg, state.clone());
    let mut mem = GuestMemory::new();
    let (
        delegate,
        response_sel,
        finish_sel,
        fail_sel,
        ids,
        key,
        key2,
        req,
        online_req,
        queue_cls,
        json_cls,
    ) = {
        let mut s = state.lock().unwrap();
        s.offline = true;
        s.set_local_empty_storefront(true);
        let cls = s
            .objc
            .register_class("LocalStoreDelegate", Some("NSObject"), vec![]);
        let response_sel = s
            .objc
            .intern_selector("productsRequest:didReceiveResponse:");
        let finish_sel = s.objc.intern_selector("requestDidFinish:");
        let fail_sel = s.objc.intern_selector("request:didFailWithError:");
        assert!(s.objc.add_method(cls, response_sel, 0x2100));
        assert!(s.objc.add_method(cls, finish_sel, 0x2200));
        assert!(s.objc.add_method(cls, fail_sel, 0x2300));
        let key = s.objc.alloc_object("NSString");
        let key2 = s.objc.alloc_object("NSString");
        s.strings.insert(key, "example.local.one".into());
        s.strings.insert(key2, "example.local.two".into());
        (
            s.objc.alloc_object("LocalStoreDelegate"),
            response_sel,
            finish_sel,
            fail_sel,
            s.objc.alloc_object("NSMutableSet"),
            key,
            key2,
            s.objc.alloc_object("SKProductsRequest"),
            s.objc.alloc_object("SKProductsRequest"),
            s.objc
                .register_class("SKPaymentQueue", Some("NSObject"), vec![]),
            s.objc
                .register_class("NSJSONSerialization", Some("NSObject"), vec![]),
        )
    };
    let mut send = |o, name: &str, a, b, c| {
        let sel = state.lock().unwrap().objc.intern_selector(name);
        match reg.dispatch(
            "_objc_msgSend",
            [o, sel, a, b, c, 0, 0, 0],
            0,
            0,
            0,
            &mut mem,
        ) {
            Some(StubOutcome::Return(v)) => v,
            other => panic!("unexpected {other:?} for {name}"),
        }
    };
    assert_eq!(send(queue_cls, "canMakePayments", 0, 0, 0), 0);
    for k in [key, key2, key] {
        send(ids, "addObject:", k, 0, 0);
    }
    for r in [req, online_req] {
        assert_eq!(send(r, "initWithProductIdentifiers:", ids, 0, 0), r);
        send(r, "setDelegate:", delegate, 0, 0);
    }
    send(req, "start", 0, 0, 0);
    let work = state.lock().unwrap().take_storekit_work();
    assert_eq!(work.len(), 2);
    assert_eq!(work[0].0, 0x2100);
    assert_eq!(&work[0].1[..3], &[delegate, response_sel, req]);
    assert_eq!(work[1], (0x2200, [delegate, finish_sel, req, 0]));
    let response = work[0].1[3];
    let products = send(response, "products", 0, 0, 0);
    let unavailable = send(response, "invalidProductIdentifiers", 0, 0, 0);
    assert_ne!(products, 0);
    assert_eq!(send(products, "count", 0, 0, 0), 0);
    assert_eq!(send(unavailable, "count", 0, 0, 0), 2);
    let data = send(
        json_cls,
        "dataWithJSONObject:options:error:",
        products,
        0,
        0,
    );
    assert_eq!(state.lock().unwrap().data_blobs[&data], b"[]");
    let string = state.lock().unwrap().objc.alloc_object("NSString");
    assert_eq!(send(string, "initWithData:encoding:", data, 4, 0), string);
    assert_eq!(state.lock().unwrap().get_string(string), Some("[]"));
    let first = send(unavailable, "objectAtIndex:", 0, 0, 0);
    assert_eq!(
        state.lock().unwrap().get_string(first),
        Some("example.local.one")
    );
    state.lock().unwrap().offline = false;
    send(online_req, "start", 0, 0, 0);
    let work = state.lock().unwrap().take_storekit_work();
    assert_eq!(work.len(), 1);
    assert_eq!(work[0].0, 0x2300);
    assert_eq!(&work[0].1[..3], &[delegate, fail_sel, online_req]);
}
