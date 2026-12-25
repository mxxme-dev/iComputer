//! Guest-visible UIKit geometry with synthetic Objective-C metadata only.
use std::sync::{Arc, Mutex};
use wineglass_frameworks::{install_framework_stubs, FrameworkState};
use wineglass_runtime::{stubs::StubOutcome, GuestMemory, StubRegistry, HEAP_BASE};

struct Fixture {
    state: Arc<Mutex<FrameworkState>>,
    registry: StubRegistry,
    mem: GuestMemory,
}

impl Fixture {
    fn new() -> Self {
        let state = Arc::new(Mutex::new(FrameworkState::new()));
        state.lock().unwrap().auto_stub = true;
        let mut registry = StubRegistry::with_builtins();
        install_framework_stubs(&mut registry, state.clone());
        let mut mem = GuestMemory::new();
        mem.map_region(0x10000, 0x3000);
        mem.map_region(HEAP_BASE + 0x2000, 0x2000);
        Self {
            state,
            registry,
            mem,
        }
    }

    fn class(&self, name: &str) -> u64 {
        self.state.lock().unwrap().objc.class_handle(name).unwrap()
    }

    fn guest_class(&mut self, slot: u64, addr: u64, name: &str, parent: u64) {
        let ro = addr + 0x40;
        let chars = addr + 0x90;
        self.mem.write_u64(slot, addr).unwrap();
        self.mem.write_u64(addr + 8, parent).unwrap();
        self.mem.write_u64(addr + 32, ro).unwrap();
        self.mem.write_u64(ro + 24, chars).unwrap();
        self.mem.write_bytes(chars, name.as_bytes()).unwrap();
        self.mem
            .write_bytes(chars + name.len() as u64, &[0])
            .unwrap();
        self.state.lock().unwrap().index_classes(&self.mem, slot, 8);
    }

    fn send(&mut self, symbol: &str, recv: u64, name: &str, values: [f64; 4]) -> StubOutcome {
        let sel = self.state.lock().unwrap().objc.intern_selector(name);
        let mut fp = [0; 8];
        fp[..4].copy_from_slice(&values.map(f64::to_bits));
        self.registry
            .dispatch_fp(
                symbol,
                [recv, sel, 0, 0, 0, 0, 0, 0],
                fp,
                0,
                0,
                0,
                [0; 31],
                &mut self.mem,
            )
            .unwrap()
    }

    fn alloc(&mut self, class: u64) -> u64 {
        match self.send("objc_msgSend", class, "alloc", [0.0; 4]) {
            StubOutcome::Return(obj) if obj != 0 => obj,
            other => panic!("expected an allocated object, got {other:?}"),
        }
    }

    fn super_send(&mut self, obj: u64, class: u64, name: &str, values: [f64; 4]) -> StubOutcome {
        self.mem.write_u64(0x10100, obj).unwrap();
        self.mem.write_u64(0x10108, class).unwrap();
        self.send("objc_msgSendSuper2", 0x10100, name, values)
    }
}

#[test]
fn indirect_guest_view_keeps_its_own_frame_and_inherited_scale() {
    let mut f = Fixture::new();
    f.guest_class(0x10000, 0x11000, "SyntheticBaseView", f.class("UIView"));
    f.guest_class(0x10008, 0x11200, "SyntheticChildView", 0x11000);
    let obj = f.alloc(0x11200);
    assert_eq!(
        f.super_send(obj, 0x11200, "initWithFrame:", [4., 7., 155., 93.]),
        StubOutcome::Return(obj)
    );
    assert_eq!(
        f.send("objc_msgSend", obj, "bounds", [0.; 4]),
        StubOutcome::ReturnRect([0, 0, 155f64.to_bits(), 93f64.to_bits()])
    );
    assert_eq!(
        f.send("objc_msgSend", obj, "contentScaleFactor", [0.; 4]),
        StubOutcome::ReturnFloat(1f64.to_bits())
    );
}

#[test]
fn subclass_forwarding_scale_to_super_changes_its_own_view() {
    let mut f = Fixture::new();
    f.guest_class(0x10000, 0x11000, "ForwardingView", f.class("UIView"));
    let obj = f.alloc(0x11000);
    f.super_send(obj, 0x11000, "setContentScaleFactor:", [2., 0., 0., 0.]);
    assert_eq!(
        f.send("objc_msgSend", obj, "contentScaleFactor", [0.; 4]),
        StubOutcome::ReturnFloat(2f64.to_bits())
    );
}

#[test]
fn cyclic_guest_ancestry_stays_outside_uikit() {
    let mut f = Fixture::new();
    f.guest_class(0x10000, 0x11000, "SyntheticClassA", 0x11200);
    f.guest_class(0x10008, 0x11200, "SyntheticClassB", 0x11000);
    let obj = f.alloc(0x11200);
    assert_eq!(
        f.send("objc_msgSend", obj, "contentScaleFactor", [0.; 4]),
        StubOutcome::MissingMessage
    );
}
#[test]
fn screen_points_rotate_but_native_pixels_stay_portrait() {
    let mut f = Fixture::new();
    {
        let mut s = f.state.lock().unwrap();
        s.display_profile = wineglass_frameworks::DisplayProfile::PHONE_16_9;
        s.display_density = 2;
        s.landscape = true;
    }
    let StubOutcome::Return(screen) =
        f.send("objc_msgSend", f.class("UIScreen"), "mainScreen", [0.; 4])
    else {
        panic!("no screen")
    };
    assert_eq!(
        f.send("objc_msgSend", screen, "bounds", [0.; 4]),
        StubOutcome::ReturnRect([0, 0, 720f64.to_bits(), 405f64.to_bits()])
    );
    assert_eq!(
        f.send("objc_msgSend", screen, "nativeScale", [0.; 4]),
        StubOutcome::ReturnFloat(2f64.to_bits())
    );
    let StubOutcome::Return(mode) = f.send("objc_msgSend", screen, "currentMode", [0.; 4]) else {
        panic!("no mode")
    };
    assert_eq!(
        f.send("objc_msgSend", mode, "size", [0.; 4]),
        StubOutcome::ReturnRect([1440f64.to_bits(), 810f64.to_bits(), 0, 0])
    );
    assert_eq!(
        f.send("objc_msgSend", screen, "nativeBounds", [0.; 4]),
        StubOutcome::ReturnRect([0, 0, 810f64.to_bits(), 1440f64.to_bits()])
    );
}

fn install_test_layer_class(f: &mut Fixture, base: u64, result: u64) {
    const META: u64 = 0x11400;
    const METHODS: u64 = 0x11600;
    const IMP: u64 = 0x11800;
    f.mem.write_u64(base, META).unwrap();
    f.mem.write_u64(META + 32, META + 0x40).unwrap();
    f.mem.write_u64(META + 0x40 + 24, base + 0x90).unwrap();
    f.mem.write_u64(META + 0x40 + 32, METHODS).unwrap();
    f.mem.write_u32(METHODS, 24).unwrap();
    f.mem.write_u32(METHODS + 4, 1).unwrap();
    f.mem.write_u64(METHODS + 8, METHODS + 0x80).unwrap();
    f.mem.write_bytes(METHODS + 0x80, b"layerClass\0").unwrap();
    f.mem.write_u64(METHODS + 24, IMP).unwrap();
    f.mem.write_u32(IMP, 0x58000040).unwrap(); // ldr x0, literal at +8
    f.mem.write_u32(IMP + 4, 0xd65f03c0).unwrap(); // ret
    f.mem.write_u64(IMP + 8, result).unwrap();
}

#[test]
fn guest_metaclass_identity_and_dynamic_layer_class_replacement() {
    const BASE: u64 = 0x11000;
    const CHILD: u64 = 0x11200;
    const BASE_META: u64 = 0x11400;
    const CHILD_META: u64 = 0x11500;
    const OLD: u64 = 0x11800;
    const REPLACEMENT: u64 = 0x11900;
    const CHILD_REPLACEMENT: u64 = 0x11910;
    let mut f = Fixture::new();
    f.guest_class(0x10000, BASE, "DynamicLayerParent", f.class("UIView"));
    f.guest_class(0x10008, CHILD, "DynamicLayerChild", BASE);
    let metal_class = f.class("CAMetalLayer");
    install_test_layer_class(&mut f, BASE, metal_class);
    f.mem.write_u64(CHILD, CHILD_META).unwrap();
    f.mem.write_u64(CHILD_META, BASE_META).unwrap();
    f.mem.write_u64(CHILD_META + 8, BASE_META).unwrap();
    f.mem.write_u64(CHILD_META + 32, CHILD_META + 0x40).unwrap();
    f.mem
        .write_u64(CHILD_META + 0x40 + 24, CHILD + 0x90)
        .unwrap();
    for imp in [REPLACEMENT, CHILD_REPLACEMENT] {
        f.mem.write_u32(imp, 0xd65f03c0).unwrap();
    }
    let instance = f.alloc(CHILD);
    let native = f.alloc(f.class("UIView"));
    let native_class = f.class("UIView");
    let selector = f.state.lock().unwrap().objc.intern_selector("layerClass");
    f.mem.write_bytes(0x11a00, b"layerClass\0").unwrap();
    fn invoke(f: &mut Fixture, symbol: &str, args: [u64; 8]) -> StubOutcome {
        f.registry
            .dispatch(symbol, args, 0, 0, 0, &mut f.mem)
            .unwrap()
    }
    for (receiver, expected) in [
        (0, 0),
        (BASE, BASE_META),
        (CHILD, CHILD_META),
        (CHILD_META, BASE_META),
        (instance, CHILD),
        (native, native_class),
    ] {
        assert_eq!(
            invoke(&mut f, "object_getClass", [receiver, 0, 0, 0, 0, 0, 0, 0]),
            StubOutcome::Return(expected)
        );
    }
    assert_eq!(
        invoke(
            &mut f,
            "class_replaceMethod",
            [BASE_META, selector, REPLACEMENT, 0, 0, 0, 0, 0]
        ),
        StubOutcome::Return(OLD)
    );
    assert_eq!(
        f.send("objc_msgSend", CHILD, "layerClass", [0.; 4]),
        StubOutcome::CallGuest(REPLACEMENT)
    );
    assert_eq!(
        invoke(
            &mut f,
            "class_replaceMethod",
            [CHILD_META, 0x11a00, CHILD_REPLACEMENT, 0, 0, 0, 0, 0]
        ),
        StubOutcome::Return(0)
    );
    assert_eq!(
        f.send("objc_msgSend", CHILD, "layerClass", [0.; 4]),
        StubOutcome::CallGuest(CHILD_REPLACEMENT)
    );
    assert_eq!(
        f.send("objc_msgSend", BASE, "layerClass", [0.; 4]),
        StubOutcome::CallGuest(REPLACEMENT)
    );
    assert_eq!(
        invoke(
            &mut f,
            "class_replaceMethod",
            [CHILD_META, selector, 0, 0, 0, 0, 0, 0]
        ),
        StubOutcome::Return(0)
    );
    assert_eq!(
        invoke(
            &mut f,
            "class_replaceMethod",
            [CHILD_META, selector, REPLACEMENT, 0, 0, 0, 0, 0]
        ),
        StubOutcome::Return(CHILD_REPLACEMENT)
    );
}

#[test]
fn view_honors_inherited_layer_class_and_metal_drawable_units() {
    use wineglass_runtime::{CpuState, Machine, ResolvedImport};
    const SEND: u64 = 0x20000;
    const METAL_CLASS: u64 = 0x20100;
    const BASE: u64 = 0x11000;
    const CHILD: u64 = 0x11200;
    let mut f = Fixture::new();
    f.guest_class(0x10000, BASE, "LayerHost", f.class("UIView"));
    f.guest_class(0x10008, CHILD, "ChildLayerHost", BASE);
    install_test_layer_class(&mut f, BASE, METAL_CLASS);
    let imports = [
        (SEND, "_objc_msgSend"),
        (METAL_CLASS, "_OBJC_CLASS_$_CAMetalLayer"),
    ]
    .map(|(stub_addr, name)| ResolvedImport {
        name: name.into(),
        stub_addr,
        library: None,
        known: true,
    });
    f.registry.set_resolved_imports(&imports);

    let view = f.alloc(CHILD);
    let plain = f.alloc(f.class("UIView"));
    f.send("objc_msgSend", view, "initWithFrame:", [8., 9., 155., 93.]);
    f.send(
        "objc_msgSend",
        view,
        "setContentScaleFactor:",
        [2., 0., 0., 0.],
    );
    let state = f.state;
    let mut machine = Machine::new(
        CpuState::new(SEND, 0x12f00),
        f.mem,
        f.registry,
        imports.into(),
    );
    let selector = |s: &str| state.lock().unwrap().objc.intern_selector(s);
    let mut layer = |recv| {
        machine
            .call_guest_callback(SEND, &[recv, selector("layer")], &[], 64)
            .unwrap() as u64
    };
    let metal = layer(view);
    assert_ne!(metal, 0);
    assert_eq!(layer(view), metal);
    let ordinary = layer(plain);
    assert_ne!(ordinary, metal);
    assert_eq!(
        state.lock().unwrap().objc.object_class(ordinary),
        Some("CALayer")
    );
    assert_eq!(
        state.lock().unwrap().objc.object_class(metal),
        Some("CAMetalLayer")
    );
    let mut message = |id, name: &str, values: [f64; 4]| {
        let mut fp = [0; 8];
        fp[..4].copy_from_slice(&values.map(f64::to_bits));
        machine
            .stubs
            .dispatch_fp(
                "objc_msgSend",
                [id, selector(name), 0, 0, 0, 0, 0, 0],
                fp,
                0,
                0,
                0,
                [0; 31],
                &mut machine.memory,
            )
            .unwrap()
    };
    let size = |w: f64, h: f64| StubOutcome::ReturnRect([w.to_bits(), h.to_bits(), 0, 0]);
    assert_eq!(
        message(ordinary, "drawableSize", [0.; 4]),
        StubOutcome::MissingMessage
    );
    assert_eq!(message(metal, "drawableSize", [0.; 4]), size(310., 186.));
    message(view, "setFrame:", [8., 9., 61., 34.]);
    assert_eq!(message(metal, "drawableSize", [0.; 4]), size(122., 68.));
    message(metal, "setContentsScale:", [1.5, 0., 0., 0.]);
    assert_eq!(message(metal, "drawableSize", [0.; 4]), size(91.5, 51.));
    message(metal, "setDrawableSize:", [256., 128., 0., 0.]);
    message(view, "setFrame:", [0., 0., 100., 100.]);
    assert_eq!(message(metal, "drawableSize", [0.; 4]), size(256., 128.));
}

#[test]
fn standalone_metal_layer_does_not_invent_full_screen_size() {
    let mut f = Fixture::new();
    let layer = f.state.lock().unwrap().objc.alloc_object("CAMetalLayer");
    assert_eq!(
        f.send("objc_msgSend", layer, "drawableSize", [0.; 4]),
        StubOutcome::ReturnRect([0; 4])
    );
    f.send("objc_msgSend", layer, "setBounds:", [0., 0., 25., 15.]);
    f.send("objc_msgSend", layer, "setContentsScale:", [2., 0., 0., 0.]);
    assert_eq!(
        f.send("objc_msgSend", layer, "drawableSize", [0.; 4]),
        StubOutcome::ReturnRect([50f64.to_bits(), 30f64.to_bits(), 0, 0])
    );
    f.send("objc_msgSend", layer, "setDrawableSize:", [0.; 4]);
    assert_eq!(
        f.send("objc_msgSend", layer, "drawableSize", [0.; 4]),
        StubOutcome::ReturnRect([0; 4])
    );
    assert_eq!(
        f.send("objc_msgSend", layer, "nextDrawable", [0.; 4]),
        StubOutcome::MissingMessage
    );
}

#[test]
fn metadata_lookup_before_allocation_does_not_orphan_a_uikit_parent() {
    let mut f = Fixture::new();
    f.guest_class(0x10000, 0x11000, "ProvisionalView", f.class("UIView"));
    f.guest_class(0x10008, 0x11200, "EarlyLookupChild", 0x11000);
    // The metadata call can occur before the image's guest class list is indexed.
    f.state.lock().unwrap().guest_classes.clear();
    let result = f.registry.dispatch(
        "swift_getObjCClassFromMetadata",
        [0x11200, 0, 0, 0, 0, 0, 0, 0],
        0,
        0,
        0,
        &mut f.mem,
    );
    assert!(matches!(result, Some(StubOutcome::Return(id)) if id != 0));
    let handle = f.class("ProvisionalView");
    {
        let mut s = f.state.lock().unwrap();
        let marker = s.objc.intern_selector("stableTestMethod");
        assert!(s.objc.add_method(handle, marker, 0x11900));
        s.index_classes(&f.mem, 0x10000, 16);
    }
    let obj = f.alloc(0x11200);
    f.super_send(obj, 0x11200, "initWithFrame:", [0., 0., 94., 55.]);
    assert_eq!(
        f.send("objc_msgSend", obj, "bounds", [0.; 4]),
        StubOutcome::ReturnRect([0, 0, 94f64.to_bits(), 55f64.to_bits()])
    );
    assert_eq!(f.class("ProvisionalView"), handle);
    assert_eq!(
        f.state
            .lock()
            .unwrap()
            .objc
            .lookup_guest_imp("EarlyLookupChild", "stableTestMethod"),
        Some(0x11900)
    );
}

#[test]
fn an_existing_non_provisional_class_is_not_reparented_as_a_view() {
    let mut f = Fixture::new();
    f.state
        .lock()
        .unwrap()
        .objc
        .register_class("ExistingClass", Some("NSObject"), vec![]);
    f.guest_class(0x10000, 0x11000, "ExistingClass", f.class("UIView"));
    f.guest_class(0x10008, 0x11200, "AmbiguousChild", 0x11000);
    let obj = f.alloc(0x11200);
    assert_eq!(
        f.send("objc_msgSend", obj, "contentScaleFactor", [0.; 4]),
        StubOutcome::MissingMessage
    );
}

#[test]
fn window_subclass_gets_scene_geometry_before_first_layout() {
    let mut f = Fixture::new();
    let scene = {
        let mut s = f.state.lock().unwrap();
        s.display_profile = wineglass_frameworks::DisplayProfile::PHONE_16_9;
        s.landscape = true;
        s.objc.alloc_object("UIWindowScene")
    };
    f.guest_class(
        0x10000,
        0x11000,
        "SyntheticSceneWindow",
        f.class("UIWindow"),
    );
    let window = f.alloc(0x11000);
    let sel = f
        .state
        .lock()
        .unwrap()
        .objc
        .intern_selector("initWithWindowScene:");
    assert_eq!(
        f.registry.dispatch(
            "objc_msgSend",
            [window, sel, scene, 0, 0, 0, 0, 0],
            0,
            0,
            0,
            &mut f.mem
        ),
        Some(StubOutcome::Return(window))
    );
    assert_eq!(
        f.send("objc_msgSend", window, "frame", [0.; 4]),
        StubOutcome::ReturnRect([0, 0, 720f64.to_bits(), 405f64.to_bits()])
    );
    let main = f.send("objc_msgSend", f.class("UIScreen"), "mainScreen", [0.; 4]);
    assert_eq!(f.send("objc_msgSend", window, "screen", [0.; 4]), main);
    assert_eq!(f.send("objc_msgSend", scene, "screen", [0.; 4]), main);
    f.send("objc_msgSend", window, "setFrame:", [1., 2., 80., 40.]);
    assert_eq!(
        f.send("objc_msgSend", window, "frame", [0.; 4]),
        StubOutcome::ReturnRect([
            1f64.to_bits(),
            2f64.to_bits(),
            80f64.to_bits(),
            40f64.to_bits()
        ])
    );
}

#[test]
fn layer_class_can_delegate_to_the_default_uiview_class_method() {
    let mut f = Fixture::new();
    f.guest_class(0x10000, 0x11000, "DelegatingView", f.class("UIView"));
    // Class-method objc_msgSendSuper2 carries the defining metaclass, not
    // the class record. The modeled UIKit superclass is an opaque handle.
    let meta = 0x11100;
    f.mem.write_u64(0x11000, meta).unwrap();
    f.mem.write_u64(meta + 8, f.class("UIView")).unwrap();
    let _ = f.alloc(0x11000);
    let default = StubOutcome::Return(f.class("CALayer"));
    assert_eq!(
        f.send("objc_msgSend", f.class("UIView"), "layerClass", [0.; 4]),
        default
    );
    assert_eq!(f.super_send(0x11000, meta, "layerClass", [0.; 4]), default);
    assert_eq!(
        f.super_send(0x11000, 0x11000, "layerClass", [0.; 4]),
        StubOutcome::MissingMessage
    );
}

#[test]
fn reentrant_layer_lookup_does_not_schedule_a_second_callback() {
    let mut f = Fixture::new();
    f.guest_class(0x10000, 0x11000, "RecursiveLayerHost", f.class("UIView"));
    let class = f.class("CAMetalLayer");
    install_test_layer_class(&mut f, 0x11000, class);
    let view = f.alloc(0x11000);
    let pending = f.send("objc_msgSend", view, "layer", [0.; 4]);
    assert!(matches!(pending, StubOutcome::GuestCallback(_)));
    assert_eq!(
        f.send("objc_msgSend", view, "layer", [0.; 4]),
        StubOutcome::Return(0)
    );
    // Dropping an uncompleted callback (e.g. guest unwind) permits a clean retry.
    drop(pending);
    assert!(matches!(
        f.send("objc_msgSend", view, "layer", [0.; 4]),
        StubOutcome::GuestCallback(_)
    ));
}

#[test]
fn unsupported_layer_class_falls_back_to_one_ordinary_layer() {
    use wineglass_runtime::{CpuState, Machine, ResolvedImport};
    let mut f = Fixture::new();
    f.guest_class(0x10000, 0x11000, "UnsupportedLayerHost", f.class("UIView"));
    install_test_layer_class(&mut f, 0x11000, 0);
    let view = f.alloc(0x11000);
    let sel = f.state.lock().unwrap().objc.intern_selector("layer");
    let send = 0x20000;
    let imports = vec![ResolvedImport {
        name: "_objc_msgSend".into(),
        stub_addr: send,
        library: None,
        known: true,
    }];
    let mut m = Machine::new(CpuState::new(send, 0x12f00), f.mem, f.registry, imports);
    let first = m.call_guest_callback(send, &[view, sel], &[], 64).unwrap() as u64;
    assert_ne!(first, 0);
    assert_eq!(
        m.call_guest_callback(send, &[view, sel], &[], 64).unwrap() as u64,
        first
    );
    assert_eq!(
        f.state.lock().unwrap().objc.object_class(first),
        Some("CALayer")
    );
}
