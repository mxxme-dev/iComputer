//! Backing layer class selection and geometry only. This does not create GPU drawables.
use super::{
    guest_objc_class_name, mask48, parse_guest_method_list, resolve_class_name_from_value,
    FrameworkState, GuestMemory, ObjcRuntime, StubOutcome,
};
use std::collections::HashMap;
use std::sync::{Arc, Mutex, Weak};
use wineglass_runtime::stubs::{GuestCallback, GuestCallbackResult, StubArgs};

#[derive(Debug, Default, Clone)]
pub(super) struct Layers {
    geometry: HashMap<u64, Geometry>,
    // Weak tokens allow retries even when guest code unwinds without a return.
    in_progress: HashMap<u64, Weak<()>>,
}

#[derive(Debug, Default, Clone)]
struct Geometry {
    device: Option<u64>,
    format: Option<u64>,
    framebuffer_only: Option<bool>,
    bounds: Option<[f64; 4]>,
    contents_scale: Option<f64>,
    drawable_size: Option<[f64; 2]>,
}

pub(super) fn register(objc: &mut ObjcRuntime) {
    objc.register_class("MTLCommandBufferDescriptor", Some("NSObject"), vec![]);
    for name in ["CAMetalLayer", "CAEAGLLayer"] {
        objc.register_class(name, Some("CALayer"), vec![]);
    }
}

fn existing(g: &FrameworkState, owner: u64) -> Option<u64> {
    g.layers
        .iter()
        .find_map(|(&layer, &view)| (view == owner).then_some(layer))
}

fn attach(g: &mut FrameworkState, owner: u64, class: &str) -> u64 {
    if let Some(layer) = existing(g, owner) {
        return layer;
    }
    let layer = g.objc.alloc_object(class);
    g.layers.insert(layer, owner);
    layer
}

/// Resolve +layerClass from the view's metaclass or an indexed ancestor.
/// Return the subclass as self even when the implementation is inherited.
fn layer_class_imp(g: &FrameworkState, mem: &GuestMemory, name: &str) -> Option<(u64, u64)> {
    let class = *g.guest_classes.get(name)?;
    let mut name = name;
    for _ in 0..16 {
        let ptr = *g.guest_classes.get(name)?;
        let meta = mask48(mem.read_u64(ptr).ok()?);
        if meta != 0 {
            let (_, ro) = guest_objc_class_name(mem, meta);
            if ro != 0 {
                if let Some((_, imp)) = parse_guest_method_list(mem, ro)
                    .into_iter()
                    .find(|(sel, _)| sel == "layerClass")
                {
                    return Some((class, imp));
                }
            }
        }
        name = g.objc.class_info(name)?.superclass.as_deref()?;
    }
    None
}

pub(super) fn class_message(
    g: &FrameworkState,
    mem: &GuestMemory,
    start: &str,
    receiver: u64,
    selector: u64,
) -> StubOutcome {
    if let Some((_, imp)) = layer_class_imp(g, mem, start) {
        return StubOutcome::CallGuestWithArgs(imp, [receiver, selector, 0, 0, 0, 0, 0, 0]);
    }
    StubOutcome::Return(g.objc.class_handle("CALayer").unwrap_or(0))
}

pub(super) fn backing_layer(
    g: &mut FrameworkState,
    shared: &Arc<Mutex<FrameworkState>>,
    a: &StubArgs<'_>,
    mem: &GuestMemory,
) -> StubOutcome {
    let owner = a.args[0];
    if let Some(layer) = existing(g, owner) {
        return StubOutcome::Return(layer);
    }
    let custom = g
        .objc
        .object_class(owner)
        .filter(|name| g.objc.is_subclass_of(name, "UIView"))
        .and_then(|name| layer_class_imp(g, mem, name));
    if let Some((class, imp)) = custom {
        if g.layer_geometry
            .in_progress
            .get(&owner)
            .and_then(Weak::upgrade)
            .is_some()
        {
            return StubOutcome::Return(0);
        }
        let guard = Arc::new(());
        g.layer_geometry
            .in_progress
            .insert(owner, Arc::downgrade(&guard));
        let selector = g.objc.intern_selector("layerClass");
        let shared = Arc::clone(shared);
        let names = Arc::clone(&a.addr_names);
        // The runtime's bounded continuation invokes the guest without holding the
        // framework lock. Only a recognized CALayer subclass may back this view.
        return StubOutcome::GuestCallback(GuestCallback::new(
            imp,
            [class, selector, 0, 0, 0, 0, 0, 0],
            move |ret, mem| {
                let mut g = shared.lock().unwrap();
                let _guard = &guard;
                g.layer_geometry.in_progress.remove(&owner);
                let class = resolve_class_name_from_value(&g.objc, mem, &names, ret.x[0]);
                // A custom guest layer may need real ivars and initialization. Until
                // supported, preserve the old ordinary backing layer for unknown types.
                let class = match class.as_deref() {
                    Some("CAMetalLayer") => "CAMetalLayer",
                    Some("CAEAGLLayer") => "CAEAGLLayer",
                    _ => "CALayer",
                };
                GuestCallbackResult::Return(attach(&mut g, owner, class))
            },
        ));
    }
    StubOutcome::Return(attach(g, owner, "CALayer"))
}

pub(super) fn message(
    g: &mut FrameworkState,
    receiver: u64,
    selector: &str,
    a: &StubArgs<'_>,
) -> Option<StubOutcome> {
    if !matches!(
        selector,
        "bounds"
            | "nextDrawable"
            | "setBounds:"
            | "contentsScale"
            | "setContentsScale:"
            | "drawableSize"
            | "setDrawableSize:"
            | "device"
            | "setDevice:"
            | "pixelFormat"
            | "setPixelFormat:"
            | "framebufferOnly"
            | "setFramebufferOnly:"
    ) {
        return None;
    }
    let class = g.objc.object_class(receiver)?;
    // A view whose guest layer class was unavailable can still bind the
    // emulated Metal device explicitly. Leave ordinary CALayers alone.
    if class == "CALayer"
        && g.layers.contains_key(&receiver)
        && selector == "setDevice:"
        && Some(a.args[2]) == g.metal.device
    {
        g.layer_geometry
            .geometry
            .entry(receiver)
            .or_default()
            .device = g.metal.device;
    }
    if !g.objc.is_subclass_of(class, "CAMetalLayer")
        && !g
            .layer_geometry
            .geometry
            .get(&receiver)
            .is_some_and(|v| v.device.is_some())
    {
        return None;
    }
    let owner = g.layers.get(&receiver).copied();
    let owner_bounds = owner.and_then(|id| g.views.get(&id)).map(|view| {
        [
            0.0,
            0.0,
            f64::from(view.frame.width),
            f64::from(view.frame.height),
        ]
    });
    let owner_scale = owner.map(|id| {
        g.view_scales
            .get(&id)
            .copied()
            .unwrap_or_else(|| g.display_scale())
    });
    let geometry = g.layer_geometry.geometry.entry(receiver).or_default();
    let bounds = geometry.bounds.or(owner_bounds).unwrap_or([0.0; 4]);
    let scale = geometry.contents_scale.or(owner_scale).unwrap_or(1.0);
    Some(match selector {
        "device" => StubOutcome::Return(geometry.device.unwrap_or(0)),
        "setDevice:" => {
            if a.args[2] == 0 || Some(a.args[2]) == g.metal.device {
                geometry.device = g.metal.device.filter(|_| a.args[2] != 0);
            }
            StubOutcome::Return(0)
        }
        "pixelFormat" => StubOutcome::Return(geometry.format.unwrap_or(80)),
        "setPixelFormat:" => {
            geometry.format = Some(a.args[2]);
            StubOutcome::Return(0)
        }
        "framebufferOnly" => StubOutcome::Return(geometry.framebuffer_only.unwrap_or(true) as u64),
        "setFramebufferOnly:" => {
            geometry.framebuffer_only = Some(a.args[2] != 0);
            StubOutcome::Return(0)
        }
        "bounds" => StubOutcome::ReturnRect(bounds.map(f64::to_bits)),
        "setBounds:" => {
            let v = [a.fp[0], a.fp[1], a.fp[2], a.fp[3]].map(f64::from_bits);
            if v.iter().all(|n| n.is_finite()) && v[2] >= 0.0 && v[3] >= 0.0 {
                geometry.bounds = Some(v);
            }
            StubOutcome::Return(0)
        }
        "contentsScale" => StubOutcome::ReturnFloat(scale.to_bits()),
        "setContentsScale:" => {
            let v = f64::from_bits(a.fp[0]);
            if v.is_finite() && v > 0.0 {
                geometry.contents_scale = Some(v);
            }
            StubOutcome::Return(0)
        }
        "nextDrawable" => {
            let [w, h] = geometry
                .drawable_size
                .unwrap_or([bounds[2] * scale, bounds[3] * scale]);
            let format = geometry.format.unwrap_or(80);
            geometry.device?;
            StubOutcome::Return(super::metal::render::drawable(
                g, receiver, w as u64, h as u64, format,
            ))
        }
        "drawableSize" => {
            let [w, h] = geometry
                .drawable_size
                .unwrap_or([bounds[2] * scale, bounds[3] * scale]);
            StubOutcome::ReturnRect([w.to_bits(), h.to_bits(), 0, 0])
        }
        "setDrawableSize:" => {
            let size = [a.fp[0], a.fp[1]].map(f64::from_bits);
            if size.iter().all(|&n| n.is_finite() && n >= 0.0) {
                geometry.drawable_size = Some(size);
            }
            StubOutcome::Return(0)
        }
        _ => return None,
    })
}
