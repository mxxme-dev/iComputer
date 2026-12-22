//! Standard Foundation object messages only, using synthetic JSON bytes.
use std::sync::{Arc, Mutex};
use wineglass_frameworks::{install_framework_stubs, FrameworkState};
use wineglass_runtime::{stubs::StubOutcome, GuestMemory, StubRegistry};

struct Guest {
    s: Arc<Mutex<FrameworkState>>,
    r: StubRegistry,
    m: GuestMemory,
}
impl Guest {
    fn new() -> Self {
        let s = Arc::new(Mutex::new(FrameworkState::new()));
        let mut r = StubRegistry::new();
        install_framework_stubs(&mut r, s.clone());
        let mut m = GuestMemory::new();
        m.map_region(0x1000, 0x1000);
        Self { s, r, m }
    }
    fn send(&mut self, o: u64, name: &str, a: u64, b: u64, c: u64) -> u64 {
        let sel = self.s.lock().unwrap().objc.intern_selector(name);
        match self.r.dispatch(
            "_objc_msgSend",
            [o, sel, a, b, c, 0, 0, 0],
            0,
            0,
            0,
            &mut self.m,
        ) {
            Some(StubOutcome::Return(x)) => x,
            other => panic!("unexpected {other:?} for {name}"),
        }
    }
    fn parse(&mut self, bytes: &[u8], options: u64, err: u64) -> u64 {
        let (c, o) = {
            let mut s = self.s.lock().unwrap();
            let c = s
                .objc
                .register_class("NSJSONSerialization", Some("NSObject"), vec![]);
            let o = s.objc.alloc_object("NSData");
            s.data_blobs.insert(o, bytes.to_owned());
            (c, o)
        };
        self.send(c, "JSONObjectWithData:options:error:", o, options, err)
    }
    fn obj(&mut self, class: &str) -> u64 {
        self.s.lock().unwrap().objc.alloc_object(class)
    }
    fn string(&mut self, x: &str) -> u64 {
        let mut s = self.s.lock().unwrap();
        let o = s.objc.alloc_object("NSString");
        s.strings.insert(o, x.into());
        o
    }
    fn val(&mut self, o: u64, k: &str) -> u64 {
        let k = self.string(k);
        self.send(o, "objectForKey:", k, 0, 0)
    }
}
#[test]
fn parses_local_utf8_to_enumerable_typed_objects_without_inventing_keys() {
    let mut g = Guest::new();
    let a = g.parse(
        br#"[{"name":"caf\u00e9","quantity":19,"ok":true,"none":null}]"#,
        0,
        0,
    );
    assert_ne!(a, 0);
    assert_eq!(g.send(a, "count", 0, 0, 0), 1);
    let returned = g.send(
        a,
        "countByEnumeratingWithState:objects:count:",
        0x1100,
        0x1200,
        16,
    );
    assert_eq!(returned, 1);
    let d = g.m.read_u64(0x1200).unwrap();
    let name = g.val(d, "name");
    assert_eq!(g.s.lock().unwrap().get_string(name), Some("caf\u{e9}"));
    let n = g.val(d, "quantity");
    assert_eq!(g.send(n, "intValue", 0, 0, 0), 19);
    let b = g.val(d, "ok");
    assert_eq!(g.send(b, "boolValue", 0, 0, 0), 1);
    let null = g.val(d, "none");
    assert_eq!(g.s.lock().unwrap().objc.object_class(null), Some("NSNull"));
    assert_eq!(g.val(d, "absent"), 0);
}
#[test]
fn rejects_broken_data_and_unrequested_scalar_or_mutable_modes() {
    let mut g = Guest::new();
    let out = 0x1500;
    let prior = 0x9999;
    g.m.write_u64(out, prior).unwrap();
    assert_ne!(g.parse(b"{}", 0, out), 0);
    assert_eq!(g.m.read_u64(out).unwrap(), prior);
    for (b, options) in [
        (&b"[{"[..], 0),
        (&b"true"[..], 0),
        (&b"[]"[..], 1),
        (&[0xff][..], 0),
    ] {
        assert_eq!(g.parse(b, options, out), 0);
        let e = g.m.read_u64(out).unwrap();
        assert_eq!(g.s.lock().unwrap().errors[&e].0, 3840);
    }
}
#[test]
fn mutable_array_appends_actual_objects_and_mutable_set_counts_unique_string_values() {
    let mut g = Guest::new();
    let a = g.obj("NSMutableArray");
    let set = g.obj("NSMutableSet");
    let one = g.string("one");
    let same = g.string("one");
    let two = g.string("two");
    assert_eq!(g.send(set, "count", 0, 0, 0), 0);
    for &o in &[one, same, two] {
        g.send(a, "addObject:", o, 0, 0);
        g.send(set, "addObject:", o, 0, 0);
    }
    assert_eq!(g.send(a, "count", 0, 0, 0), 3);
    assert_eq!(g.send(a, "objectAtIndex:", 1, 0, 0), same);
    assert_eq!(g.send(set, "count", 0, 0, 0), 2);
    g.send(set, "removeObject:", same, 0, 0);
    assert_eq!(g.send(set, "count", 0, 0, 0), 1);
    g.send(set, "removeAllObjects", 0, 0, 0);
    assert_eq!(g.send(set, "count", 0, 0, 0), 0);
}
