//! Foundation / UIKit / CoreAnimation / Darwin Objective-C runtime bridge.
//!
//! Guest ARM64 binaries allocate real `UIWindow`, `UIView`, `UILabel`,
//! `UIButton`, `UIColor`, `UIFont`, `CALayer`, and `NSString` instances via
//! `objc_msgSend`, register custom subclasses via `objc_allocateClassPair` +
//! `class_addMethod`, attach target-action callbacks (`addTarget:action:
//! forControlEvents:`), and call `UIApplicationMain`.
//!
//! `FrameworkState::to_scene()` compiles the live UIKit view hierarchy into a
//! retained `wineglass_graphics::SceneNode` tree that the Vulkan shell renders
//! directly â€” and button taps invoke the guest's REAL ARM64 `IMP` callback!

mod application_lifecycle;
mod availability_trace;
mod bootstrap_trace;
mod connection_offline;
mod guest_cache;
mod json_input_trace;
mod keychain_local;
mod record_sort;
mod session_offline;
mod storyboard;
mod swift_any_hashable;
mod swift_arc;
mod swift_contiguous_array;
mod swift_dictionary_storage;
mod swift_foundation_values;
mod swift_hasher;
mod swift_immutable_strings;
mod swift_json_codec;
mod swift_managed_buffer;
mod swift_network_offline;
mod swift_objc_metadata;
mod swift_optional_any;
mod swift_os_logger;
mod swift_string_replace;
mod swift_subscriber_set;
mod swift_url;
mod swift_weak_optional;
mod swift_witness;
pub use application_lifecycle::{UIKitActivationCall, UIKitApplicationState, UIKitLaunchReturn};
pub use record_sort::install as install_record_sort;
mod audio_bridge;
mod audio_file_api;
mod audio_file_mp3;
mod audio_queue;
mod audio_queue_api;
mod audio_session;
mod audio_unit;
pub use audio_bridge::AudioBridge;
mod bitmap;
mod bundle_file_manager;
mod c_strings;
mod cf_uuid;
mod common_crypto;
mod dispatch_main;
mod dispatch_swift;
mod display_link;
mod display_profile;
pub use display_profile::DisplayProfile;
mod assets;
mod astc_memo;
pub use astc_memo::install as install_astc_memo;
mod warmup_scan;
pub use warmup_scan::install as install_warmup_scan;
mod constant_array;
mod constant_dictionary;
mod firebase_options;
mod foundation_data;
mod foundation_exception;
mod foundation_format;
mod foundation_http;
mod foundation_json;
mod foundation_lock;
mod foundation_plist;
mod foundation_set;
mod foundation_text;
mod gles;
mod layer_geometry;
mod metal;
mod notification_center;
mod objc_protocols;
mod objc_super;
pub use assets::accelerate_assets;
mod nsdata_storage;
mod objc_property;
mod posix_bundle_io;
mod resource_phase_profile;
mod security_random;
mod storekit_offline;
mod streams;
mod system_reachability;
mod touch;
mod user_defaults;
mod volume_attributes;
mod xml_api;
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
pub use touch::{GuestTouch, GuestTouchCall, GuestTouchPhase};
use wineglass_graphics::{ColorRgba, Rect, SceneNode, TextAlign};
use wineglass_objc::ObjcRuntime;
use wineglass_runtime::memory::GuestMemory;
use wineglass_runtime::stubs::{
    stub_handler, GuestCallback, GuestCallbackResult, StubOutcome, StubRegistry,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ViewKind {
    Window,
    View,
    StackView,
    Label,
    Button,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LayoutAnchorAttr {
    Leading,
    Trailing,
    Top,
    Bottom,
    Width,
    Height,
}

#[derive(Debug, Clone, Copy)]
pub struct LayoutAnchorInfo {
    pub owner_id: u64,
    pub is_safe_area: bool,
    pub attr: LayoutAnchorAttr,
}

#[derive(Debug, Clone, Copy)]
pub struct LayoutConstraintInfo {
    pub first: LayoutAnchorInfo,
    pub second: Option<LayoutAnchorInfo>,
    pub constant: f32,
    pub multiplier: f32,
    pub active: bool,
}

#[derive(Debug, Clone)]
pub struct ViewState {
    pub id: u64,
    pub kind: ViewKind,
    pub frame: Rect,
    pub background: ColorRgba,
    pub tint_color: ColorRgba,
    pub corner_radius: f32,
    pub clips_to_bounds: bool,
    pub translates_autoresizing: bool,
    pub text: String,
    pub image_name: Option<String>,
    pub font_size: f32,
    pub text_color: ColorRgba,
    pub align: TextAlign,
    pub adjusts_font_size: bool,
    pub minimum_scale_factor: f32,
    pub tag: i64,
    pub subviews: Vec<u64>,
    pub arranged_subviews: Vec<u64>,
    /// UIStackView axis: 0 = horizontal, 1 = vertical.
    pub stack_axis: u64,
    pub stack_spacing: f32,
    pub target: u64,
    pub action_sel: u64,
    pub action_imp: u64,
    pub ui_action: Option<u64>,
}

impl ViewState {
    fn new(id: u64, kind: ViewKind) -> Self {
        Self {
            id,
            kind,
            frame: Rect {
                x: 0.0,
                y: 0.0,
                width: if matches!(kind, ViewKind::Window) {
                    390.0
                } else {
                    0.0
                },
                height: if matches!(kind, ViewKind::Window) {
                    844.0
                } else {
                    0.0
                },
            },
            background: if matches!(kind, ViewKind::Window) {
                ColorRgba(0.0, 0.0, 0.0, 1.0)
            } else {
                ColorRgba(0.0, 0.0, 0.0, 0.0)
            },
            tint_color: ColorRgba(1.0, 1.0, 1.0, 1.0),
            corner_radius: 0.0,
            clips_to_bounds: false,
            translates_autoresizing: true,
            text: String::new(),
            image_name: None,
            font_size: 17.0,
            text_color: ColorRgba(1.0, 1.0, 1.0, 1.0),
            align: if matches!(kind, ViewKind::Button) {
                TextAlign::Center
            } else {
                TextAlign::Left
            },
            adjusts_font_size: false,
            minimum_scale_factor: 1.0,
            tag: 0,
            subviews: Vec::new(),
            arranged_subviews: Vec::new(),
            stack_axis: 0,
            stack_spacing: 0.0,
            target: 0,
            action_sel: 0,
            action_imp: 0,
            ui_action: None,
        }
    }
}

/// Real guest ARM64 callback bound to a `UIButton` via `addTarget:action:forControlEvents:`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ButtonAction {
    pub sender: u64,
    pub target: u64,
    pub selector: u64,
    pub imp: u64,
}

#[derive(Debug, Clone)]
pub struct AppContainer {
    pub landscape: bool,
    pub hidden: bool,
    pub id: String,
    pub root: std::path::PathBuf,
    pub files: std::collections::BTreeMap<String, Arc<Vec<u8>>>,
}

impl AppContainer {
    // Guest paths never supply the host root or an arbitrary parent directory.
    pub fn file(&self, path: &str) -> Option<std::path::PathBuf> {
        let (dir, leaf) = path.strip_prefix("/home/")?.rsplit_once('/')?;
        if !matches!(dir, "Documents" | "Library" | "Library/Preferences" | "tmp")
            || leaf.is_empty()
            || leaf.ends_with(['.', ' '])
            || leaf.contains(['\\', ':', '\0'])
        {
            return None;
        }
        let parent = self.root.join(dir);
        let target = parent.join(leaf);
        if !parent
            .canonicalize()
            .ok()?
            .starts_with(self.root.canonicalize().ok()?)
            || target.is_symlink()
        {
            return None;
        }
        Some(target)
    }
}

#[derive(Debug, Default, Clone)]
pub struct FrameworkState {
    pub landscape: bool,
    pub display_profile: DisplayProfile,
    pub display_density: u8,
    eagl_layers: std::collections::HashSet<u64>,
    pub container: Option<AppContainer>,
    guest_cache: guest_cache::Cache,
    pub main_executable_path: Option<String>,
    bundle_file_manager: bundle_file_manager::BundleFileManager,
    firebase_options: firebase_options::State,
    swift_objc_metadata: swift_objc_metadata::State,
    user_defaults: user_defaults::Defaults,
    foundation_json: foundation_json::JsonState,
    storekit_offline: storekit_offline::State,
    trace_objc_allocations: bool,
    objc_allocation_counts: HashMap<u64, u8>,
    pub objc: ObjcRuntime,
    pub log: Vec<String>,
    pub app_launched: bool,
    application_lifecycle: application_lifecycle::ApplicationLifecycle,
    uikit_launch_return_scratch: Option<u64>,
    pub launched_with_args: Vec<u64>,
    pub last_nslog: Option<String>,
    pub strings: HashMap<u64, String>,
    exceptions: HashMap<u64, (u64, u64, u64)>,
    uuids: HashMap<u64, [u8; 16]>,
    pub colors: HashMap<u64, ColorRgba>,
    pub fonts: HashMap<u64, f32>,
    /// `UIImage` object id -> SF Symbol name or fallback glyph string.
    pub images: HashMap<u64, String>,
    /// `CALayer` object id -> owning `UIView` object id.
    pub layers: HashMap<u64, u64>,
    /// `UILayoutGuide` (safeAreaLayoutGuide) id -> owning `UIView` id.
    pub layout_guides: HashMap<u64, u64>,
    /// `NSLayoutAnchor` id -> descriptor.
    pub anchors: HashMap<u64, LayoutAnchorInfo>,
    /// `NSLayoutConstraint` id -> descriptor.
    pub constraints: HashMap<u64, LayoutConstraintInfo>,
    /// `UIButton` titleLabel object id -> owning button id.
    pub title_labels: HashMap<u64, u64>,
    /// `UIAction` object id -> handler pointer (block/closure).
    pub ui_actions: HashMap<u64, u64>,
    /// `UIAction` object id -> block invoke function address.
    pub ui_action_invokes: HashMap<u64, u64>,
    /// Block capture pointer from block + 0x20 used by Swift invoke thunks (x20).
    pub ui_action_contexts: HashMap<u64, u64>,
    /// `NSDecimalNumber` object id -> string representation.
    pub decimals: HashMap<u64, String>,
    /// `NSDate` object id -> Unix timestamp seconds (f64).
    pub dates: HashMap<u64, f64>,
    /// `NSURL` object id -> raw URL string.
    pub urls: HashMap<u64, String>,
    /// `NSURLRequest`/`NSMutableURLRequest` object id -> HttpRequest.
    pub requests: HashMap<u64, wineglass_host::HttpRequest>,
    /// `NSURLSessionDataTask` object id -> (request, response_id, data_id, error_id, cancelled).
    pub tasks: HashMap<u64, (wineglass_host::HttpRequest, u64, u64, u64, bool)>,
    /// `NSHTTPURLResponse` object id -> (status_code, headers).
    pub responses: HashMap<u64, (u16, HashMap<String, String>)>,
    /// `NSData` object id -> raw bytes.
    pub data_blobs: HashMap<u64, Vec<u8>>,
    data_byte_views: foundation_data::ByteViews,
    /// `NSError` object id -> (code, description).
    pub errors: HashMap<u64, (i64, String)>,
    error_details: HashMap<u64, (u64, u64)>,
    pub battery_monitoring_enabled: bool,
    pub network_policy: wineglass_host::NetworkPolicy,
    foundation_http: foundation_http::Http,
    pub offline: bool,
    audio_session: audio_session::AudioSession,
    pub views: HashMap<u64, ViewState>,
    view_scales: HashMap<u64, f64>,
    pub auto_stub: bool,
    missing_selectors: HashMap<(String, String), u64>,
    pending_texture: Option<String>,
    pending_sound: Option<String>,
    scene_list: Option<u64>,
    scene_windows: HashMap<u64, u64>,
    storyboards: storyboard::State,
    connection_offline: connection_offline::State,
    session_offline: session_offline::State,
    swift_network: swift_network_offline::State,
    block_copies: objc_property::BlockCopies,
    keychain_local: keychain_local::State,
    pub storyboard_init: Option<ButtonAction>,
    pub storyboard_load: Option<ButtonAction>,
    pub key_window: Option<u64>,
    pub root_view_controller: Option<u64>,
    main_screen: Option<u64>,
    pub vc_views: HashMap<u64, u64>,
    pub pending_alloc_class: HashMap<u64, String>,
    /// `NSArray` object id -> element object ids (from Array bridging).
    pub arrays: HashMap<u64, Vec<u64>>,
    character_sets: foundation_text::Sets,
    foundation_locks: foundation_lock::State,
    notification_center: notification_center::State,
    /// Guest Swift/ObjC class metadata address -> class name (from
    /// `swift_getObjCClassFromMetadata` reading the guest class_ro).
    pub class_metadata: HashMap<u64, String>,
    /// Last class name resolved via metadata / NSStringFromClass.
    pub last_class_name: Option<String>,
    /// Guest-memory instance bump allocator for Swift-class instances
    /// (0 = uninitialized; starts at HEAP_BASE+0x2000).
    pub guest_instance_bump: u64,
    swift_string_cache: swift_immutable_strings::Cache,
    /// `swift_initStaticObject` cache: metadata -> stable singleton addr.
    pub static_objects: HashMap<u64, u64>,
    volume_attributes: volume_attributes::State,
    /// Metadata + class_ro of the app delegate (for lifecycle dispatch).
    pub delegate_metadata: Option<u64>,
    pub delegate_ro: Option<u64>,
    /// The current runtime executes guest code on a single thread.
    pub eagl_contexts: HashMap<u64, u64>,
    pub current_context: u64,
    pub dictionaries: HashMap<u64, Vec<(u64, u64)>>,
    pub decoded: HashMap<u64, Arc<image::RgbaImage>>,
    pub bitmaps: HashMap<u64, bitmap::Bitmap>,
    metal: metal::State,
    layer_geometry: layer_geometry::Layers,
    pub gl: HashMap<u64, gles::Context>,
    pub destructors: Vec<(u64, u64, u64)>,
    pub guest_classes: HashMap<String, u64>,
    guest_method_replacements: HashMap<(u64, String), u64>,
    /// Only provisional guest metadata entries created by the Swift bridge.
    provisional_class_ptrs: HashMap<u64, u64>,
    pub loaded_bundles: HashMap<String, u64>,
    framework_bundles: HashMap<u64, String>,
    display_links: HashMap<u64, display_link::Link>,
    pending_main: std::collections::VecDeque<(std::time::Instant, ButtonAction, Option<Vec<u8>>)>,
    resource_phase_profile: resource_phase_profile::Profiler,
    main_run_loop: Option<u64>,
    reachability: system_reachability::Reachability,
    touch: touch::TouchState,
    c_strings: c_strings::CStringPool,
}

impl FrameworkState {
    pub fn new() -> Self {
        Self {
            storekit_offline: storekit_offline::State::from_env(),
            trace_objc_allocations: std::env::var_os("WINEGLASS_TRACE_OBJC_ALLOC").as_deref()
                == Some(std::ffi::OsStr::new("1")),
            objc: {
                let mut objc = ObjcRuntime::new();
                objc.register_class("NSArray", Some("NSObject"), vec![]);
                objc.register_class("NSMutableArray", Some("NSArray"), vec![]);
                objc.register_class("NSCharacterSet", Some("NSObject"), vec![]);
                objc.register_class("NSScanner", Some("NSObject"), vec![]);
                objc.register_class("NSLock", Some("NSObject"), vec![]);
                objc.register_class("NSMutableCharacterSet", Some("NSCharacterSet"), vec![]);
                objc.register_class("NSDictionary", Some("NSObject"), vec![]);
                objc.register_class("NSMutableDictionary", Some("NSDictionary"), vec![]);
                for name in ["CADisplayLink", "NSRunLoop", "NSUserDefaults"] {
                    objc.register_class(name, Some("NSObject"), vec![]);
                }
                objc.register_class(
                    "NSFileManager",
                    Some("NSObject"),
                    vec![
                        "defaultManager".into(),
                        "URLsForDirectory:inDomains:".into(),
                        "fileExistsAtPath:".into(),
                        "fileExistsAtPath:isDirectory:".into(),
                        "isReadableFileAtPath:".into(),
                        "attributesOfFileSystemForPath:error:".into(),
                    ],
                );
                audio_session::register_class(&mut objc);
                layer_geometry::register(&mut objc);
                notification_center::register(&mut objc);
                objc
            },
            ..Default::default()
        }
    }

    pub fn index_classes(&mut self, mem: &GuestMemory, addr: u64, size: u64) {
        for i in 0..(size / 8).min(65536) {
            let Ok(ptr) = mem.read_u64(addr.wrapping_add(i * 8)) else {
                break;
            };
            let (name, ro) = guest_objc_class_name(mem, mask48(ptr));
            if !name.is_empty() && ro != 0 {
                self.guest_classes.insert(name, mask48(ptr));
            }
        }
    }

    /// Only registered guest class metadata can be used as an Objective-C class target.
    fn indexed_class_target(&self, mem: &GuestMemory, value: u64) -> Option<(u64, bool)> {
        let value = mask48(value);
        for &class in self.guest_classes.values() {
            if class == value {
                return Some((class, false));
            }
            if value != 0 && mem.read_u64(class).is_ok_and(|isa| mask48(isa) == value) {
                return Some((class, true));
            }
        }
        let name = self.objc.class_name_for_handle(value)?;
        self.guest_classes
            .get(name)
            .copied()
            .map(|class| (class, false))
    }

    fn guest_own_method_imp(&self, mem: &GuestMemory, target: u64, selector: &str) -> Option<u64> {
        if let Some(&imp) = self
            .guest_method_replacements
            .get(&(target, selector.to_owned()))
        {
            return Some(imp);
        }
        let (_, ro) = guest_objc_class_name(mem, target);
        parse_guest_method_list(mem, ro)
            .into_iter()
            .find_map(|(name, imp)| (name == selector).then_some(imp))
    }

    /// The class method namespace is its metaclass, not the instance method table.
    fn indexed_guest_method_imp(
        &self,
        mem: &GuestMemory,
        class_name: &str,
        selector: &str,
        is_meta: bool,
    ) -> Option<u64> {
        let mut class = *self.guest_classes.get(class_name)?;
        for _ in 0..64 {
            let target = if is_meta {
                mask48(mem.read_u64(class).ok()?)
            } else {
                class
            };
            if target != 0 {
                if let Some(imp) = self.guest_own_method_imp(mem, target, selector) {
                    return Some(imp);
                }
            }
            let parent = mask48(mem.read_u64(class + 8).ok()?);
            if parent == class || !self.guest_classes.values().any(|&p| p == parent) {
                return None;
            }
            class = parent;
        }
        None
    }

    fn plist_object(&mut self, v: &plist::Value) -> u64 {
        foundation_plist::object(self, v)
    }

    fn ns_string(&mut self, text: String) -> u64 {
        let id = self.objc.alloc_object("NSString");
        self.strings.insert(id, text);
        id
    }

    pub fn get_string(&self, id: u64) -> Option<&str> {
        self.strings.get(&id).map(|s| s.as_str())
    }

    pub fn ensure_view(&mut self, id: u64) -> Option<&mut ViewState> {
        if self.views.contains_key(&id) {
            return self.views.get_mut(&id);
        }
        let cls = self.objc.object_class(id)?.to_string();
        let kind = if self.objc.is_subclass_of(&cls, "UIWindow") {
            ViewKind::Window
        } else if self.objc.is_subclass_of(&cls, "UIStackView") {
            ViewKind::StackView
        } else if self.objc.is_subclass_of(&cls, "UILabel") {
            ViewKind::Label
        } else if self.objc.is_subclass_of(&cls, "UIButton") {
            ViewKind::Button
        } else if self.objc.is_subclass_of(&cls, "UIView") {
            ViewKind::View
        } else {
            return None;
        };
        self.views.insert(id, ViewState::new(id, kind));
        self.views.get_mut(&id)
    }

    /// Compile the live UIKit view hierarchy into a retained `SceneNode` tree
    /// plus a map of button action IDs to real guest ARM64 callbacks.
    fn set_view_frame_from_fp(&mut self, receiver: u64, fp: [u64; 8]) {
        let rect = Rect {
            x: f64::from_bits(fp[0]) as f32,
            y: f64::from_bits(fp[1]) as f32,
            width: f64::from_bits(fp[2]) as f32,
            height: f64::from_bits(fp[3]) as f32,
        };
        if let Some(view) = self.ensure_view(receiver) {
            view.frame = rect;
        }
    }

    fn view_scale_message(&mut self, id: u64, selector: &str, fp0: u64) -> Option<StubOutcome> {
        if !matches!(selector, "contentScaleFactor" | "setContentScaleFactor:") {
            return None;
        }
        self.ensure_view(id)?;
        if selector == "contentScaleFactor" {
            let scale = self
                .view_scales
                .get(&id)
                .copied()
                .unwrap_or_else(|| self.display_scale());
            if touch::trace_is_active(self) {
                eprintln!("[wineglass:touch-probe] view={id:#x} contentScaleFactor={scale}");
            }
            return Some(StubOutcome::ReturnFloat(scale.to_bits()));
        }
        let scale = f64::from_bits(fp0);
        if scale.is_finite() && scale >= 0.0 {
            let effective = if scale == 0.0 {
                self.display_scale()
            } else {
                scale
            };
            self.view_scales.insert(id, effective);
        }
        Some(StubOutcome::Return(0))
    }

    fn main_screen_object(&mut self) -> u64 {
        if let Some(screen) = self.main_screen {
            return screen;
        }
        let screen = self.objc.alloc_object("UIScreen");
        self.main_screen = Some(screen);
        screen
    }

    pub fn screen(&self) -> (f32, f32) {
        self.display_profile.dimensions(self.landscape)
    }
    pub fn display_scale(&self) -> f64 {
        if self.display_density == 2 {
            2.0
        } else {
            1.0
        }
    }

    pub(crate) fn window_drawable_metrics(&self) -> Option<([f32; 2], f64)> {
        let view = *self.vc_views.get(&storyboard::active_controller(
            self,
            self.root_view_controller?,
        ))?;
        if self.key_window.is_none()
            || !self
                .layers
                .iter()
                .any(|(layer, owner)| *owner == view && self.eagl_layers.contains(layer))
        {
            return None;
        }
        let rect = self.views.get(&view)?.frame;
        let scale = self
            .view_scales
            .get(&view)
            .copied()
            .unwrap_or_else(|| self.display_scale());
        Some(([rect.width, rect.height], scale))
    }

    pub fn prepare_scene_layout(&mut self) {
        let (width, height) = self.screen();
        let root = self
            .root_view_controller
            .and_then(|id| self.vc_views.get(&id).copied());
        for id in [self.key_window, root].into_iter().flatten() {
            if let Some(view) = self.views.get_mut(&id) {
                view.frame.width = width;
                view.frame.height = height;
            }
        }
        self.solve_layout();
    }

    pub fn to_scene_and_actions(&self) -> Option<(SceneNode, HashMap<String, ButtonAction>)> {
        if let Some(surface) = self.metal.render.front.clone() {
            return Some((surface, HashMap::new()));
        }
        let win_id = self.key_window?;
        let mut actions = HashMap::new();
        if let Some(surface) = self
            .gl
            .get(&self.current_context)
            .and_then(|gl| gl.front.clone())
        {
            return Some((surface, actions));
        }
        let root = self.build_node(win_id, &mut actions)?;
        Some((root, actions))
    }

    /// Apply active `NSLayoutConstraint` entries (constant and anchor-relative)
    /// and distribute `UIStackView` arranged subviews so real frames are computed.
    pub fn solve_layout(&mut self) {
        let safe_top = if self.landscape { 0. } else { 47. };
        const SAFE_BOTTOM: f32 = 34.0;

        let mut active: Vec<LayoutConstraintInfo> = self
            .constraints
            .values()
            .copied()
            .filter(|c| c.active)
            .collect();

        // Resolve dimensions and starting edges before trailing/bottom anchors.
        use LayoutAnchorAttr::*;
        active.sort_by_key(|c| match c.first.attr {
            Width | Height => 0,
            Leading | Top => 1,
            Trailing | Bottom => 2,
        });
        let has = |id, attr| {
            active
                .iter()
                .any(|c| c.first.owner_id == id && c.first.attr == attr)
        };

        // Two passes handle simple anchor chains (e.g. expression above display).
        for _ in 0..2 {
            for c in &active {
                let Some(target_v) = self.views.get(&c.first.owner_id).map(|v| v.frame) else {
                    continue;
                };
                let rhs = match c.second {
                    None => c.constant,
                    Some(sec) => {
                        let Some(sv) = self.views.get(&sec.owner_id).map(|v| v.frame) else {
                            continue;
                        };
                        let inset_top = if sec.is_safe_area { safe_top } else { 0.0 };
                        let inset_bot = if sec.is_safe_area { SAFE_BOTTOM } else { 0.0 };
                        let base = match sec.attr {
                            LayoutAnchorAttr::Leading => sv.x,
                            LayoutAnchorAttr::Trailing => sv.x + sv.width,
                            LayoutAnchorAttr::Top => sv.y + inset_top,
                            LayoutAnchorAttr::Bottom => sv.y + sv.height - inset_bot,
                            LayoutAnchorAttr::Width => sv.width,
                            LayoutAnchorAttr::Height => sv.height - inset_top - inset_bot,
                        };
                        base * c.multiplier + c.constant
                    }
                };
                let mut f = target_v;
                match c.first.attr {
                    LayoutAnchorAttr::Leading => f.x = rhs,
                    LayoutAnchorAttr::Trailing => {
                        if has(c.first.owner_id, Width) && !has(c.first.owner_id, Leading) {
                            f.x = rhs - f.width;
                        } else if rhs > f.x {
                            f.width = rhs - f.x;
                        }
                    }
                    LayoutAnchorAttr::Top => f.y = rhs,
                    LayoutAnchorAttr::Bottom => {
                        if f.height > 0.0 && !has(c.first.owner_id, Top) {
                            f.y = rhs - f.height;
                        } else if rhs > f.y {
                            f.height = rhs - f.y;
                        }
                    }
                    LayoutAnchorAttr::Width => f.width = rhs.max(0.0),
                    LayoutAnchorAttr::Height => f.height = rhs.max(0.0),
                }
                if let Some(v) = self.views.get_mut(&c.first.owner_id) {
                    v.frame = f;
                }
            }
        }

        // Layout UIStackView arranged subviews (equal fill along axis).
        let stack_ids: Vec<u64> = self
            .views
            .values()
            .filter(|v| v.kind == ViewKind::StackView && !v.arranged_subviews.is_empty())
            .map(|v| v.id)
            .collect();
        // Each row needs its parent stack's final frame before sizing its buttons.
        let nested: std::collections::HashSet<_> = stack_ids
            .iter()
            .flat_map(|id| self.views[id].arranged_subviews.iter().copied())
            .collect();
        let mut pending: Vec<_> = stack_ids
            .into_iter()
            .filter(|id| !nested.contains(id))
            .collect();
        let mut visited = std::collections::HashSet::new();
        while let Some(sid) = pending.pop() {
            if !visited.insert(sid) {
                continue;
            }
            let (frame, axis, spacing, children) = {
                let sv = &self.views[&sid];
                (
                    sv.frame,
                    sv.stack_axis,
                    sv.stack_spacing,
                    sv.arranged_subviews.clone(),
                )
            };
            pending.extend(children.iter().copied().filter(|id| {
                self.views.get(id).is_some_and(|v| {
                    v.kind == ViewKind::StackView && !v.arranged_subviews.is_empty()
                })
            }));
            let n = children.len() as f32;
            let total_gap = spacing * (n - 1.0).max(0.0);
            if axis == 0 {
                let item_w = ((frame.width - total_gap) / n).max(0.0);
                for (i, cid) in children.into_iter().enumerate() {
                    if let Some(cv) = self.views.get_mut(&cid) {
                        cv.frame = Rect {
                            x: (i as f32) * (item_w + spacing),
                            y: 0.0,
                            width: item_w,
                            height: frame.height,
                        };
                    }
                }
            } else {
                let item_h = ((frame.height - total_gap) / n).max(0.0);
                for (i, cid) in children.into_iter().enumerate() {
                    if let Some(cv) = self.views.get_mut(&cid) {
                        cv.frame = Rect {
                            x: 0.0,
                            y: (i as f32) * (item_h + spacing),
                            width: frame.width,
                            height: item_h,
                        };
                    }
                }
            }
        }
    }

    fn build_node(
        &self,
        id: u64,
        actions: &mut HashMap<String, ButtonAction>,
    ) -> Option<SceneNode> {
        let v = self.views.get(&id)?;
        match v.kind {
            ViewKind::Window | ViewKind::View | ViewKind::StackView => {
                let mut children = Vec::with_capacity(v.subviews.len());
                for &child_id in &v.subviews {
                    if let Some(node) = self.build_node(child_id, actions) {
                        children.push(node);
                    }
                }
                Some(SceneNode::View {
                    frame: v.frame,
                    background: v.background,
                    corner_radius: v.corner_radius,
                    children,
                })
            }
            ViewKind::Label => Some(SceneNode::Label {
                frame: v.frame,
                text: v.text.clone(),
                font_size: v.font_size,
                color: v.text_color,
                align: v.align,
            }),
            ViewKind::Button => {
                let action_id = format!("btn:0x{:x}", v.id);
                if v.action_imp != 0 {
                    actions.insert(
                        action_id.clone(),
                        ButtonAction {
                            sender: v.id,
                            target: v.target,
                            selector: v.action_sel,
                            imp: v.action_imp,
                        },
                    );
                } else if let Some(act_id) = v.ui_action {
                    if let (Some(&block_ptr), Some(&invoke)) = (
                        self.ui_actions.get(&act_id),
                        self.ui_action_invokes.get(&act_id),
                    ) {
                        if invoke != 0 {
                            actions.insert(
                                action_id.clone(),
                                ButtonAction {
                                    sender: v.id,
                                    target: self
                                        .ui_action_contexts
                                        .get(&act_id)
                                        .copied()
                                        .unwrap_or(block_ptr),
                                    selector: 0,
                                    imp: invoke,
                                },
                            );
                        }
                    }
                }
                // iOS Calculator '0' pill is wider than tall and left-aligned
                // inside its left circle.
                let align_left_circle =
                    v.frame.width > v.frame.height * 1.4 && v.align == TextAlign::Left;
                let title = if !v.text.is_empty() {
                    v.text.clone()
                } else if let Some(img) = &v.image_name {
                    sf_symbol_fallback_glyph(img).to_string()
                } else {
                    String::new()
                };
                Some(SceneNode::Button {
                    frame: v.frame,
                    title,
                    font_size: v.font_size,
                    corner_radius: v.corner_radius,
                    background: v.background,
                    text_color: v.text_color,
                    align_left_circle,
                    action: action_id,
                })
            }
        }
    }

    fn alloc_color(&mut self, c: ColorRgba) -> u64 {
        let id = self.objc.alloc_object("UIColor");
        self.colors.insert(id, c);
        id
    }

    fn resolve_string_arg(
        &self,
        ptr_or_nsstring: u64,
        mem: &wineglass_runtime::GuestMemory,
    ) -> String {
        if let Some(s) = self.strings.get(&ptr_or_nsstring) {
            return s.clone();
        }
        mem.read_cstring(ptr_or_nsstring, 4096).unwrap_or_default()
    }
}

/// Realize an indirect UIKit superclass before an instance is classified. Only
/// indexed guest classes in a complete chain to a known UIKit base qualify.
fn register_uikit_ancestors(
    g: &mut FrameworkState,
    mem: &GuestMemory,
    addr_names: &HashMap<u64, String>,
    class: u64,
) {
    let mut pending = Vec::new();
    let mut child = class;
    let mut base = loop {
        let Some(ptr) = child
            .checked_add(8)
            .and_then(|a| mem.read_u64(a).ok())
            .map(mask48)
        else {
            return;
        };
        let Some(name) = resolve_class_name_from_value(&g.objc, mem, addr_names, ptr) else {
            return;
        };
        if g.objc.is_subclass_of(&name, "UIView")
            || g.objc.is_subclass_of(&name, "UIViewController")
        {
            break name;
        }
        // Never reinterpret a framework class, an unrelated hierarchy, or a cycle.
        let registered_elsewhere = g.objc.class_handle(&name).is_some_and(|handle| {
            g.provisional_class_ptrs.get(&handle) != Some(&ptr)
                && g.class_metadata.get(&ptr) != Some(&name)
        });
        if registered_elsewhere
            || g.guest_classes.get(&name) != Some(&ptr)
            || ptr == class
            || pending.len() >= 14
            || pending.iter().any(|(p, _, _)| *p == ptr)
        {
            return;
        }
        let (_, ro) = guest_objc_class_name(mem, ptr);
        if ro == 0 {
            return;
        }
        pending.push((ptr, name, ro));
        child = ptr;
    };
    for (ptr, name, ro) in pending.into_iter().rev() {
        let handle = g.objc.register_class(&name, Some(&base), vec![]);
        resolve_uikit_placeholder(g, handle, ptr, &base);
        if g.objc
            .class_info(&name)
            .and_then(|c| c.superclass.as_deref())
            != Some(base.as_str())
        {
            return;
        }
        g.class_metadata.insert(ptr, name.clone());
        for (selector, imp) in parse_guest_method_list(mem, ro) {
            let sid = g.objc.intern_selector(&selector);
            g.objc.add_method(handle, sid, imp);
        }
        base = name;
    }
}

fn resolve_uikit_placeholder(g: &mut FrameworkState, handle: u64, ptr: u64, base: &str) {
    if g.provisional_class_ptrs.get(&handle) == Some(&ptr)
        && (g.objc.is_subclass_of(base, "UIView")
            || g.objc.is_subclass_of(base, "UIViewController"))
        && g.objc.resolve_placeholder_parent(handle, base)
    {
        g.provisional_class_ptrs.remove(&handle);
    }
}

// Guest Objective-C classes require mapped ivar storage and their real isa.
fn allocate_objc_instance(
    g: &mut FrameworkState,
    mem: &mut GuestMemory,
    addr_names: &std::collections::HashMap<u64, String>,
    cls_name: &str,
) -> Option<u64> {
    let class = g.guest_classes.get(cls_name).copied();
    let mut size = 512usize;
    if let Some(ptr) = class.filter(|_| !cls_name.starts_with("_TtC")) {
        register_uikit_ancestors(g, mem, addr_names, ptr);
        let (_, ro) = guest_objc_class_name(mem, ptr);
        let parent = ptr
            .checked_add(8)
            .and_then(|addr| mem.read_u64(addr).ok())
            .and_then(|v| resolve_class_name_from_value(&g.objc, mem, addr_names, mask48(v)));
        let handle = g.objc.register_class(cls_name, parent.as_deref(), vec![]);
        if let Some(base) = parent.as_deref() {
            resolve_uikit_placeholder(g, handle, ptr, base);
        }
        g.class_metadata.insert(ptr, cls_name.to_owned());
        for (sel, imp) in parse_guest_method_list(mem, ro) {
            let sid = g.objc.intern_selector(&sel);
            g.objc.add_method(handle, sid, imp);
        }
        size = size.max(mem.read_u32(ro.checked_add(8)?).unwrap_or(0) as usize);
    }
    let obj = if class.is_some() || cls_name.starts_with("_TtC") {
        if g.guest_instance_bump == 0 {
            g.guest_instance_bump = wineglass_runtime::HEAP_BASE + 0x2000;
        }
        let addr = g.guest_instance_bump;
        if size > 1024 * 1024 {
            return None;
        }
        let next = addr.checked_add((size as u64 + 15) & !15)?;
        mem.write_bytes(addr, &vec![0; size]).ok()?;
        if let Some(ptr) = class {
            mem.write_u64(addr, ptr).ok()?;
        }
        g.guest_instance_bump = next;
        g.objc.alloc_object_at(addr, cls_name);
        addr
    } else {
        g.objc.alloc_object(cls_name)
    };
    if class.is_none() && matches!(cls_name, "NSArray" | "NSMutableArray" | "NSMutableSet") {
        g.arrays.entry(obj).or_default();
    }
    if class.is_none() && cls_name == "NSLock" {
        foundation_lock::initialize(&mut g.foundation_locks, obj, mem)?;
    }
    let _ = g.ensure_view(obj);
    if g.objc.is_subclass_of(cls_name, "UIViewController") {
        let view = g.objc.alloc_object("UIView");
        if let Some(vs) = g.ensure_view(view) {
            vs.frame = Rect {
                x: 0.0,
                y: 0.0,
                width: 390.0,
                height: 844.0,
            };
            vs.background = ColorRgba(0.0, 0.0, 0.0, 1.0);
        }
        g.vc_views.insert(obj, view);
    }
    Some(obj)
}

fn class_from_ns_string(
    g: &FrameworkState,
    mem: &GuestMemory,
    object: u64,
) -> Option<(String, u64)> {
    if object == 0 {
        return None;
    }
    let name = if let Some(value) = g.get_string(object) {
        value.to_owned()
    } else {
        // Constant CFString/NSString layout: guest byte pointer at +16 and byte length at +24.
        let ptr = mask48(mem.read_u64(object.checked_add(16)?).ok()?);
        let len = mem.read_u64(object.checked_add(24)?).ok()?;
        if ptr == 0 || !(1..=256).contains(&len) {
            return None;
        }
        String::from_utf8(mem.read_bytes(ptr, len as usize).ok()?).ok()?
    };
    if name.is_empty()
        || name.len() > 256
        || !name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'$'))
    {
        return None;
    }
    let class = g
        .guest_classes
        .get(&name)
        .copied()
        .or_else(|| g.objc.class_handle(&name))
        .unwrap_or(0);
    Some((name, class))
}

pub fn install_guest_audio(
    registry: &mut StubRegistry,
    state: &Arc<Mutex<FrameworkState>>,
    bridge: AudioBridge,
) {
    state
        .lock()
        .unwrap()
        .audio_session
        .set_available(bridge.enabled());
    if bridge.enabled() {
        audio_queue_api::install(registry);
        audio_bridge::install(registry, bridge);
        audio_file_api::install(registry);
    }
}

impl FrameworkState {
    fn missing_message(&mut self, class: String, selector: &str, caller: u64) -> StubOutcome {
        let key = (class, selector.to_string());
        if self.missing_selectors.len() < 4096 || self.missing_selectors.contains_key(&key) {
            let count = self.missing_selectors.entry(key.clone()).or_default();
            *count = count.saturating_add(1);
            if count.is_power_of_two() {
                eprintln!(
                    "[auto-stub] objc {:?} {:?} caller={caller:#x} calls={count} result=nil",
                    key.0, selector
                );
            }
        }
        StubOutcome::MissingMessage
    }

    pub fn is_glk_controller(&self, obj: u64) -> bool {
        storyboard::is_glk_controller(self, obj)
    }
    pub fn is_glk_draw(&self, selector: u64) -> bool {
        self.objc.selector_name(selector) == Some("glkView:drawInRect:")
    }
    pub fn present_glk_view(&mut self) {
        let screen = self.screen();
        if let Some(ctx) = self.gl.get_mut(&self.current_context) {
            ctx.present(screen);
        }
    }

    // The single-scene Main storyboard binds GLKView.delegate to ViewController.
    fn install_glk_scene(
        &mut self,
        mem: &mut GuestMemory,
        names: &HashMap<u64, String>,
    ) -> Option<()> {
        self.guest_classes.get("ViewController")?;
        self.objc
            .register_class("GLKViewController", Some("UIViewController"), vec![]);
        self.objc.register_class("GLKView", Some("UIView"), vec![]);
        let vc = allocate_objc_instance(self, mem, names, "ViewController")?;
        let imp = self
            .objc
            .lookup_guest_imp("ViewController", "viewDidLoad")?;
        let window = self.objc.alloc_object("UIWindow");
        let view = allocate_objc_instance(self, mem, names, "View")?;
        self.storyboard_init = Some(ButtonAction {
            target: view,
            selector: self.objc.intern_selector("initWithCoder:"),
            sender: 0,
            imp: self.objc.lookup_guest_imp("View", "initWithCoder:")?,
        });
        self.ensure_view(view)?;
        let layer = self.objc.alloc_object("CAEAGLLayer");
        self.layers.insert(layer, view);
        self.eagl_layers.insert(layer);
        self.ensure_view(window)?.subviews.push(view);
        self.vc_views.insert(vc, view);
        self.key_window = Some(window);
        self.root_view_controller = Some(vc);
        self.prepare_scene_layout();
        self.storyboard_load = Some(ButtonAction {
            target: vc,
            selector: self.objc.intern_selector("viewDidLoad"),
            sender: 0,
            imp,
        });
        if self
            .objc
            .lookup_guest_imp("ViewController", "glkView:drawInRect:")
            .is_some()
        {
            self.display_links.insert(
                view,
                display_link::Link {
                    target: vc,
                    selector: "glkView:drawInRect:".into(),
                    run_loop: Some(window),
                    mode: 0,
                    paused: false,
                    fps: 60,
                    due: None,
                    timestamp: 0.0,
                },
            );
        }
        Some(())
    }

    fn uikit_launch_delegate_entry(
        &mut self,
        mem: &mut GuestMemory,
        application: u64,
        delegate: u64,
        style: UIKitLaunchReturn,
        imp: u64,
    ) -> u64 {
        // UIApplicationMain's existing tail-call convention cannot report an
        // IMP's return to the host. A scratch bridge stores x0 only after the
        // real IMP returns, then passes x0 unchanged to the original caller.
        // ARM64 x16/x17 are volatile; x29/x30 and 16-byte SP alignment are
        // preserved. The last three words are IMP, returned x0 and marker.
        const WORDS: [u32; 10] = [
            0xa9bf_7bfd, // stp x29, x30, [sp, #-16]!
            0x9100_03fd, // mov x29, sp
            0x5800_0110, // ldr x16, [pc + 32] (IMP literal)
            0xd63f_0200, // blr x16
            0x1000_0110, // adr x16, pc + 32 (return slot)
            0xf900_0200, // str x0, [x16]
            0x5280_0031, // mov w17, #1
            0xb900_0a11, // str w17, [x16, #8]
            0xa8c1_7bfd, // ldp x29, x30, [sp], #16
            0xd65f_03c0, // ret
        ];
        if self.uikit_launch_return_scratch.is_some() {
            return imp;
        }
        let Some(scratch) = mem.allocate_scratch(64) else {
            eprintln!("[wineglass:uikit] no scratch for launch completion; activation not armed");
            return imp;
        };
        let mut code = [0u8; 64];
        for (index, word) in WORDS.into_iter().enumerate() {
            code[index * 4..index * 4 + 4].copy_from_slice(&word.to_le_bytes());
        }
        code[40..48].copy_from_slice(&imp.to_le_bytes());
        if mem.write_bytes(scratch, &code).is_err()
            || !self.record_uikit_launch(application, delegate, style)
        {
            mem.release_scratch(scratch);
            return imp;
        }
        self.uikit_launch_return_scratch = Some(scratch);
        scratch
    }

    /// Call only after the machine has stopped running startup instructions.
    /// No marked delegate return means there is no evidence for activation.
    pub fn observe_uikit_launch_return(&mut self, mem: &mut GuestMemory) -> bool {
        let Some(scratch) = self.uikit_launch_return_scratch.take() else {
            return false;
        };
        let observed = if mem.read_u32(scratch + 56) == Ok(1) {
            mem.read_u64(scratch + 48).ok()
        } else {
            None
        };
        mem.release_scratch(scratch);
        observed.is_some_and(|returned| self.complete_uikit_launch(returned))
    }
}

pub fn install_json_input_trace(machine: &mut wineglass_runtime::Machine) {
    json_input_trace::install(machine);
}

pub fn install_bootstrap_trace(machine: &mut wineglass_runtime::Machine) {
    bootstrap_trace::install(machine);
}

pub fn install_framework_stubs(registry: &mut StubRegistry, state: Arc<Mutex<FrameworkState>>) {
    // dyld reports one main image. Its name must remain readable for the
    // process lifetime and match the path returned by the main NSBundle.
    if let Some(path) = state.lock().unwrap().main_executable_path.clone() {
        let st = state.clone();
        registry.register(
            "_dyld_get_image_name",
            stub_handler(move |a, mem, _| {
                if a.args[0] as u32 != 0 {
                    return StubOutcome::Return(0);
                }
                let mut g = st.lock().unwrap();
                StubOutcome::Return(g.c_strings.get(&path, mem).unwrap_or(0))
            }),
        );
    }

    {
        let st = state.clone();
        registry.register(
            "NSClassFromString",
            stub_handler(move |a, mem, _| {
                let g = st.lock().unwrap();
                let Some((name, class)) = class_from_ns_string(&g, mem, a.args[0]) else {
                    return StubOutcome::Return(0);
                };
                eprintln!("[wineglass:framework] NSClassFromString({name:?}) -> {class:#x}");
                StubOutcome::Return(class)
            }),
        );
    }

    streams::install(registry, state.clone());
    xml_api::install(registry, state.clone());
    common_crypto::install(registry);
    {
        let st = state.clone();
        registry.register(
            "objc_exception_throw",
            stub_handler(move |a, _, _| {
                let g = st.lock().unwrap();
                let object = a.args[0];
                let class = g.objc.object_class(object).unwrap_or("").to_owned();
                StubOutcome::ObjcThrow { object, class }
            }),
        );
    }

    let prior = registry.registered_handler("close");
    let file_descriptors = posix_bundle_io::install(registry, state.clone());
    let close = file_descriptors.wrap_close(prior);
    registry.register("close", close.clone());
    registry.register("close$NOCANCEL", close);
    posix_bundle_io::temporary::install(registry);
    posix_bundle_io::persistent_home::install(registry, state.clone());
    guest_cache::install(registry, state.clone());
    bitmap::install(registry, state.clone());
    system_reachability::install(registry, state.clone());
    swift_network_offline::install(registry, state.clone());
    swift_url::install(registry, state.clone());
    foundation_json::install_swift_int_bridge(registry, &state);
    foundation_exception::install(registry, &state);
    notification_center::install_data(registry, &state);
    swift_string_replace::install(registry);
    swift_foundation_values::install(registry);
    swift_os_logger::install(registry, state.clone());
    swift_hasher::install(registry);
    swift_json_codec::install(registry);
    volume_attributes::install(registry, &state);
    gles::install(registry, state.clone());
    security_random::install(registry);
    keychain_local::install(registry, &state);
    registry.register(
        "arc4random_buf",
        stub_handler(|a, mem, _| {
            let [base, len, ..] = a.args;
            if len != 0 && !mem.is_mapped(base, len) {
                return StubOutcome::Exit(134);
            }
            let mut bytes = [0; 4096];
            for offset in (0..len).step_by(bytes.len()) {
                let n = (len - offset).min(bytes.len() as u64) as usize;
                if getrandom::fill(&mut bytes[..n]).is_err()
                    || mem.write_bytes(base + offset, &bytes[..n]).is_err()
                {
                    return StubOutcome::Exit(134);
                }
            }
            StubOutcome::Return(0)
        }),
    );
    metal::install(registry, state.clone());
    // Metal is built into Wineglass: expose its virtual system bundle, not a
    // host file or arbitrary guest-controlled library. It has no principal class.
    state
        .lock()
        .unwrap()
        .loaded_bundles
        .insert("/System/Library/Frameworks/Metal.framework".into(), 0);
    let dirs = state.clone();
    registry.register(
        "NSSearchPathForDirectoriesInDomains",
        stub_handler(move |a, _, _| {
            let mut g = dirs.lock().unwrap();
            let mut paths = Vec::new();
            if a.args[1] & 1 != 0 && g.container.is_some() {
                let path = match a.args[0] {
                    5 => Some("Library"),
                    9 => Some("Documents"),
                    13 => Some("Library/Caches"),
                    14 => Some("Library/Application Support"),
                    _ => None,
                };
                if let Some(path) = path {
                    paths.push(g.ns_string(format!("/home/{path}")));
                }
            }
            let obj = g.objc.alloc_object("NSArray");
            g.arrays.insert(obj, paths);
            StubOutcome::Return(obj)
        }),
    );
    for (name, path) in [
        ("NSHomeDirectory", "/home"),
        ("NSTemporaryDirectory", "/home/tmp/"),
    ] {
        let st = state.clone();
        registry.register(
            name,
            stub_handler(move |_, _, _| {
                let mut g = st.lock().unwrap();
                StubOutcome::Return(if g.container.is_some() {
                    g.ns_string(path.into())
                } else {
                    0
                })
            }),
        );
    }
    // Keep destructor registrations for the lifetime of the loaded image.
    let exits = state.clone();
    registry.register(
        "__cxa_atexit",
        stub_handler(move |a, _, _| {
            exits
                .lock()
                .unwrap()
                .destructors
                .push((a.args[0], a.args[1], a.args[2]));
            StubOutcome::Return(0)
        }),
    );
    // No AudioUnit providers yet. Let guests choose their no-device path.
    registry.register(
        "AudioComponentFindNext",
        stub_handler(|_, _, _| {
            eprintln!("[compatibility] AudioToolbox has no registered output components");
            StubOutcome::Return(0)
        }),
    );
    for name in [
        "AudioComponentInstanceNew",
        "AudioUnitInitialize",
        "AudioOutputUnitStop",
        "AudioUnitUninitialize",
        "AudioComponentInstanceDispose",
        "AudioUnitSetProperty",
        "AudioOutputUnitStart",
    ] {
        registry.register(
            name,
            stub_handler(|_, _, _| StubOutcome::Return((-50i32) as u32 as u64)),
        );
    }
    {
        let st = state.clone();
        registry.register(
            "NSLogv",
            stub_handler(move |a, mem, _| {
                let mut g = st.lock().unwrap();
                let fmt = g.resolve_string_arg(a.args[0], mem);
                let mut text = String::new();
                let mut chars = fmt.chars();
                let mut cursor = a.args[1];
                while let Some(c) = chars.next() {
                    if c != '%' {
                        text.push(c);
                        continue;
                    }
                    let Some(spec) = chars.next() else {
                        text.push('%');
                        break;
                    };
                    if spec == '%' {
                        text.push('%');
                        continue;
                    }
                    if !matches!(spec, '@' | 's' | 'd' | 'i' | 'u') {
                        text.push('%');
                        text.push(spec);
                        text.extend(chars);
                        break;
                    }
                    let word = mem.read_u64(cursor).unwrap_or_default();
                    cursor = cursor.saturating_add(8);
                    let value = match spec {
                        '@' => g.resolve_string_arg(word, mem),
                        's' => mem.read_cstring(word, 8192).unwrap_or_default(),
                        'd' | 'i' => (word as i32).to_string(),
                        _ => (word as u32).to_string(),
                    };
                    text.push_str(&value);
                    if text.len() > 8192 {
                        break;
                    }
                }
                eprintln!("[NSLogv] {text}");
                g.last_nslog = Some(text);
                StubOutcome::Return(0)
            }),
        );
    }

    // ---- NSLog -----------------------------------------------------------
    {
        let st = state.clone();
        registry.register(
            "NSLog",
            stub_handler(move |a, mem, _out| {
                let mut g = st.lock().unwrap();
                let text = g.resolve_string_arg(a.args[0], mem);
                let line = if text.is_empty() {
                    format!("[NSLog] <NSString object at 0x{:x}>", a.args[0])
                } else {
                    format!("[NSLog] {text}")
                };
                eprintln!("[wineglass:framework] {line}");
                g.last_nslog = Some(line.clone());
                g.log.push(line);
                StubOutcome::Return(0)
            }),
        );
    }

    registry.register(
        "CGRectOffset",
        stub_handler(|a, _, _| {
            let f = a.fp.map(f64::from_bits);
            StubOutcome::ReturnRect([
                (f[0] + f[4]).to_bits(),
                (f[1] + f[5]).to_bits(),
                a.fp[2],
                a.fp[3],
            ])
        }),
    );
    registry.register(
        "CAFrameRateRangeMake",
        stub_handler(|a, _, _| {
            StubOutcome::ReturnRect([
                a.fp[0] as u32 as u64,
                a.fp[1] as u32 as u64,
                a.fp[2] as u32 as u64,
                0,
            ])
        }),
    );

    cf_uuid::install(registry, state.clone());

    // ---- UIApplicationMain ----------------------------------------------
    {
        let st = state.clone();
        registry.register(
            "UIApplicationMain",
            stub_handler(move |a, mem, _out| {
                eprintln!(
                    "[wineglass:framework] UIApplicationMain(argc={}, argv=0x{:x}, principal=0x{:x}, delegate=0x{:x}) â€” launching live UIKit scene loop",
                    a.args[0], a.args[1], a.args[2], a.args[3]
                );
                let mut g = st.lock().unwrap();
                g.app_launched = true;
                g.launched_with_args = a.args.to_vec();
                g.log.push("UIApplicationMain".to_string());
                if a.args[3]!=0 {
                    let name=g.get_string(a.args[3]).map(str::to_owned).unwrap_or_else(||{
                        let chars=mem.read_u64(a.args[3].wrapping_add(16)).unwrap_or(0);
                        mem.read_cstring(mask48(chars),256).unwrap_or_default()
                    });
                    eprintln!("[wineglass:objc] delegate {name:?}, {} indexed classes",g.guest_classes.len());
                    if let Some(&class)=g.guest_classes.get(&name){
                        let (_,ro)=guest_objc_class_name(mem,class);
                        let handle=g.objc.register_class(&name,Some("NSObject"),vec![]);
                        for (sel,imp) in parse_guest_method_list(mem,ro){
                            let sid=g.objc.intern_selector(&sel);
                            g.objc.add_method(handle,sid,imp);
                        }
                        for selector in ["application:didFinishLaunchingWithOptions:","applicationDidFinishLaunching:"]{
                            if let Some(imp)=g.objc.lookup_guest_imp(&name,selector){
                                let sid=g.objc.intern_selector(selector);
                                let app = g.shared_uikit_application();
                                let scene_app=g.has_declared_scene_manifest();
                                let obj=if scene_app {
                                    let Some(obj)=allocate_objc_instance(&mut g,mem,&a.addr_names,&name) else {return StubOutcome::Exit(1);};
                                    obj
                                } else {
                                    let obj=wineglass_runtime::HEAP_BASE+0x1000;
                                    g.objc.alloc_object_at(obj,&name);
                                    let _=mem.write_u64(obj,class);
                                    obj
                                };
                                let style = if selector == "applicationDidFinishLaunching:" {
                                    UIKitLaunchReturn::Void
                                } else {
                                    UIKitLaunchReturn::Bool
                                };
                                if g.container.as_ref().is_some_and(|c| c.id == "com.mediocre.smashhit"
                                    && c.files.keys().any(|k| k.starts_with("Base.lproj/Main.storyboardc/GLKViewController-") && k.ends_with(".nib"))) {
                                    g.install_glk_scene(mem, &a.addr_names);
                                }
                                let entry = g.uikit_launch_delegate_entry(mem, app, obj, style, imp);
                                eprintln!("[wineglass:objc] calling {name} {selector} at {imp:#x}");
                                if scene_app {
                                    if let Some(init)=g.objc.lookup_guest_imp(&name,"init") {
                                        let init_sel=g.objc.intern_selector("init");
                                        eprintln!("[wineglass:uikit] initializing application delegate before launch");
                                        return StubOutcome::GuestCallback(GuestCallback::new(init,[obj,init_sel,0,0,0,0,0,0],move|ret,_mem| {
                                            if ret.x[0]!=obj {
                                                return GuestCallbackResult::Fail("scene application delegate initializer returned a different object");
                                            }
                                            GuestCallbackResult::Call(GuestCallback::new(entry,[obj,sid,app,0,0,0,0,0],|ret,_|GuestCallbackResult::Return(ret.x[0])))
                                        }));
                                    }
                                }
                                return StubOutcome::CallGuestWithArgs(entry, [obj,sid,app,0,0,0,0,0]);
                            }
                        }
                    }
                }
                StubOutcome::Return(0)
            }),
        );
    }

    // ---- ObjC class / method registration --------------------------------
    {
        let st = state.clone();
        registry.register(
            "objc_getClass",
            stub_handler(move |a, mem, _out| {
                let name = mem.read_cstring(a.args[0], 256).unwrap_or_default();
                let mut g = st.lock().unwrap();
                match g.objc.class_handle(&name) {
                    Some(h) => StubOutcome::Return(h),
                    None => {
                        g.log
                            .push(format!("objc_getClass({name:?}) -> nil (unregistered)"));
                        StubOutcome::Return(0)
                    }
                }
            }),
        );
    }
    {
        let st = state.clone();
        registry.register(
            "objc_allocateClassPair",
            stub_handler(move |a, mem, _out| {
                let name = mem.read_cstring(a.args[1], 256).unwrap_or_default();
                let mut g = st.lock().unwrap();
                let sup = g
                    .objc
                    .class_name_for_handle(a.args[0])
                    .unwrap_or("NSObject")
                    .to_string();
                let h = g.objc.allocate_class_pair(&sup, &name);
                StubOutcome::Return(h)
            }),
        );
    }
    {
        let st = state.clone();
        registry.register(
            "objc_opt_class",
            stub_handler(move |a, _mem, _out| {
                let g = st.lock().unwrap();
                let receiver = a.args[0];
                // Class objects (including guest metadata) return themselves.
                StubOutcome::Return(match g.objc.object_class(receiver) {
                    Some(name) => g.objc.class_handle(name).unwrap_or(0),
                    None => receiver,
                })
            }),
        );
    }
    {
        let st = state.clone();
        registry.register(
            "object_getClass",
            stub_handler(move |a, mem, _| {
                let g = st.lock().unwrap();
                let receiver = a.args[0];
                if receiver == 0 {
                    return StubOutcome::Return(0);
                }
                if let Some(name) = g.objc.object_class(receiver) {
                    return StubOutcome::Return(
                        g.guest_classes
                            .get(name)
                            .copied()
                            .or_else(|| g.objc.class_handle(name))
                            .unwrap_or(0),
                    );
                }
                if let Some((class, is_meta)) = g.indexed_class_target(mem, receiver) {
                    let target = if is_meta { mask48(receiver) } else { class };
                    let isa = mem.read_u64(target).map(mask48).unwrap_or(0);
                    if isa != 0 && mem.is_mapped(isa, 40) {
                        return StubOutcome::Return(isa);
                    }
                }
                if g.objc.class_name_for_handle(receiver).is_some() {
                    eprintln!("[objc] object_getClass: native metaclass unsupported");
                }
                StubOutcome::Return(0)
            }),
        );
    }
    {
        let st = state.clone();
        registry.register(
            "class_replaceMethod",
            stub_handler(move |a, mem, _| {
                let mut g = st.lock().unwrap();
                let [target, sel, imp, ..] = a.args;
                let Some((class, is_meta)) = g.indexed_class_target(mem, target) else {
                    return StubOutcome::Return(0);
                };
                let target = if is_meta { mask48(target) } else { class };
                let Some(selector) = g.objc.selector_name(sel).map(str::to_owned)
                    .or_else(|| mem.read_cstring(sel, 256).ok())
                    .filter(|s| !s.is_empty())
                else { return StubOutcome::Return(0); };
                if imp == 0 || imp & 3 != 0 || !mem.is_mapped(imp, 4) {
                    return StubOutcome::Return(0);
                }
                let old = g.guest_own_method_imp(mem, target, &selector).unwrap_or(0);
                if std::env::var_os("WINEGLASS_MESSAGES").is_some() || selector == "layerClass" {
                    eprintln!("[objc] class_replaceMethod class={class:#x} meta={is_meta} selector={selector} imp={imp:#x} old={old:#x}");
                }
                g.guest_method_replacements.insert((target, selector), imp);
                StubOutcome::Return(old)
            }),
        );
    }
    {
        let st = state.clone();
        registry.register(
            "objc_opt_isKindOfClass",
            stub_handler(move |a, mem, _| {
                let g = st.lock().unwrap();
                let target = resolve_class_name_from_value(&g.objc, mem, &a.addr_names, a.args[1]);
                let found = g
                    .objc
                    .object_class(a.args[0])
                    .zip(target.as_deref())
                    .is_some_and(|(c, t)| c == t || g.objc.is_subclass_of(c, t));
                StubOutcome::Return(found as u64)
            }),
        );
    }
    {
        let st = state.clone();
        registry.register(
            "objc_opt_respondsToSelector",
            stub_handler(move |a, mem, _| {
                let g = st.lock().unwrap();
                let receiver = a.args[0];
                if receiver == 0 {
                    return StubOutcome::Return(0);
                }
                let selector = g
                    .objc
                    .selector_name(a.args[1])
                    .map(str::to_owned)
                    .or_else(|| mem.read_cstring(a.args[1], 256).ok())
                    .unwrap_or_default();
                if selector.is_empty() {
                    return StubOutcome::Return(0);
                }
                let found = if let Some(class) = g.objc.object_class(receiver) {
                    g.objc.lookup_guest_imp(class, &selector).is_some()
                        || g.indexed_guest_method_imp(mem, class, &selector, false)
                            .is_some()
                } else if let Some(class) =
                    resolve_class_name_from_value(&g.objc, mem, &a.addr_names, receiver)
                {
                    g.indexed_guest_method_imp(mem, &class, &selector, true)
                        .is_some()
                } else {
                    false
                };
                if std::env::var_os("WINEGLASS_SCENE_TRACE").is_some() {
                    eprintln!(
                        "[wineglass:objc] responds class={:?} selector={selector} -> {found}",
                        g.objc.object_class(receiver)
                    );
                }
                StubOutcome::Return(found as u64)
            }),
        );
    }
    for name in ["objc_retainAutorelease", "objc_retainBlock"] {
        registry.register(name, stub_handler(|a, _, _| StubOutcome::Return(a.args[0])));
    }
    for name in ["objc_autoreleasePoolPush", "objc_autoreleasePoolPop"] {
        registry.register(name, stub_handler(|_, _, _| StubOutcome::Return(0)));
    }
    for allocation in [
        "objc_allocWithZone",
        "objc_alloc",
        "objc_alloc_init",
        "objc_opt_new",
    ] {
        let st = state.clone();
        registry.register(
            allocation,
            stub_handler(move |a, mem, _o| {
                let mut g = st.lock().unwrap();
                let Some(cls_name) =
                    resolve_class_name_from_value(&g.objc, mem, &a.addr_names, a.args[0])
                else {
                    eprintln!(
                        "[wineglass:objc] objc_allocWithZone(0x{:x}) -> nil (unresolvable class) call_site=0x{:x}",
                        a.args[0], a.call_site
                    );
                    return StubOutcome::Return(0);
                };
                let obj = allocate_objc_instance(&mut g, mem, &a.addr_names, &cls_name).unwrap_or(0);
                // Keep allocation failures visible; normal mode samples the
                // first four allocations per call site instead of emitting
                // tens of thousands of repeated NSString/Metal lines.
                let log_alloc = if g.trace_objc_allocations || obj == 0 {
                    true
                } else if let Some(count) = g.objc_allocation_counts.get_mut(&a.call_site) {
                    if *count < 4 { *count += 1; true } else { false }
                } else if g.objc_allocation_counts.len() < 512 {
                    g.objc_allocation_counts.insert(a.call_site, 1);
                    true
                } else { false };
                if log_alloc {
                    eprintln!(
                        "[wineglass:objc] objc_allocWithZone({cls_name:?}) -> 0x{obj:x} call_site=0x{:x}",
                        a.call_site
                    );
                }
                if obj != 0 {
                    // Swift ObjC-compatible classes may be present only in the
                    // loader class index, not the host method cache. Match
                    // normal objc_msgSend instance method resolution.
                    let init = matches!(allocation, "objc_alloc_init" | "objc_opt_new")
                        .then(|| g.indexed_guest_method_imp(mem, &cls_name, "init", false)
                            .or_else(|| g.objc.lookup_guest_imp(&cls_name, "init"))).flatten();
                    let ctor = g.objc.lookup_guest_imp(&cls_name, ".cxx_construct");
                    if let Some(first) = ctor.or(init) {
                        let sid = g.objc.intern_selector(if ctor.is_some() { ".cxx_construct" } else { "init" });
                        let mut entry = first;
                        if let (Some(ctor), Some(init)) = (ctor, init) {
                            // Run Objective-C++ ivar constructors before -init. Preserve
                            // the original caller's LR and pass the constructed self in x0.
                            let Some(code) = mem.allocate_scratch(56) else { return StubOutcome::Return(0); };
                            let words: [u32; 8] = [
                                0xa9bf7bfd, 0x580000f0, 0xd63f0200, 0xa8c17bfd,
                                0x580000c1, 0x580000f0, 0xd61f0200, 0xd503201f,
                            ];
                            let mut bytes = Vec::new();
                            for word in words { bytes.extend(word.to_le_bytes()); }
                            for value in [ctor, g.objc.intern_selector("init"), init] {
                                bytes.extend(value.to_le_bytes());
                            }
                            if mem.write_bytes(code, &bytes).is_err() { return StubOutcome::Return(0); }
                            entry = code;
                        }
                        return StubOutcome::CallGuestWithArgs(entry, [obj, sid, 0, 0, 0, 0, 0, 0]);
                    }
                }
                StubOutcome::Return(obj)
            }),
        );
    }
    {
        let st = state.clone();
        registry.register(
            "objc_registerClassPair",
            stub_handler(move |a, _mem, _out| {
                let mut g = st.lock().unwrap();
                g.objc.register_class_pair(a.args[0]);
                StubOutcome::Return(0)
            }),
        );
    }
    {
        let st = state.clone();
        registry.register(
            "class_addMethod",
            stub_handler(move |a, _mem, _out| {
                let mut g = st.lock().unwrap();
                let ok = g.objc.add_method(a.args[0], a.args[1], a.args[2]);
                StubOutcome::Return(ok as u64)
            }),
        );
    }
    {
        let st = state.clone();
        registry.register(
            "sel_registerName",
            stub_handler(move |a, mem, _out| {
                let name = mem.read_cstring(a.args[0], 256).unwrap_or_default();
                let mut g = st.lock().unwrap();
                StubOutcome::Return(g.objc.intern_selector(&name))
            }),
        );
    }
    {
        let st = state.clone();
        registry.register(
            "sel_getUid",
            stub_handler(move |a, mem, _out| {
                let name = mem.read_cstring(a.args[0], 256).unwrap_or_default();
                let mut g = st.lock().unwrap();
                StubOutcome::Return(g.objc.intern_selector(&name))
            }),
        );
    }
    {
        let st = state.clone();
        registry.register(
            "class_getName",
            stub_handler(move |a, _mem, _out| {
                let g = st.lock().unwrap();
                let _name = g
                    .objc
                    .class_name_for_handle(a.args[0])
                    .unwrap_or("<unknown>");
                StubOutcome::Return(a.args[0])
            }),
        );
    }

    // ---- ARC retention helpers -------------------------------------------
    for sym in [
        "objc_retain",
        "objc_autorelease",
        "objc_autoreleaseReturnValue",
        "objc_retainAutoreleasedReturnValue",
        "objc_unsafeClaimAutoreleasedReturnValue",
        "objc_retainAutoreleaseReturnValue",
    ] {
        registry.register(
            sym,
            stub_handler(|a, _m, _o| StubOutcome::Return(a.args[0])),
        );
    }
    registry.register(
        "objc_release",
        stub_handler(|_a, _m, _o| StubOutcome::Return(0)),
    );
    // libobjc specialized retain variants (`objc_retain_x0`..`x28`):
    // retain the object held in register N and return it in x0.
    for i in 0..=28u32 {
        let idx = i as usize;
        registry.register(
            &format!("objc_retain_x{i}"),
            stub_handler(move |a, _m, _o| StubOutcome::Return(a.all_regs[idx])),
        );
    }
    // libobjc specialized release variants (`objc_release_x0`..`x28`):
    // release the object in the named register (Swift compiler emits these
    // as tail calls throughout generated code).
    for i in 0..=28u32 {
        registry.register(
            &format!("objc_release_x{i}"),
            stub_handler(|_a, _m, _o| StubOutcome::Return(0)),
        );
    }
    // Optimized property setters pass (self, _cmd, newValue, ivarOffset).
    // NSString values are immutable. Other objects currently retain identity.
    for name in [
        "objc_setProperty_nonatomic_copy",
        "objc_setProperty_nonatomic",
        "objc_setProperty_atomic",
    ] {
        registry.register(
            name,
            stub_handler(|a, mem, _| {
                if let Some(slot) = a.args[0].checked_add(a.args[3]) {
                    if let Err(e) = mem.write_u64(slot, a.args[2]) {
                        eprintln!("[wineglass:objc] property write failed: {e}");
                    }
                }
                StubOutcome::Return(0)
            }),
        );
    }
    objc_property::install(registry, state.clone());
    // Guest object ids live for the session, so weak slots only need to
    // be cleared on explicit destruction until ARC deallocation is modelled.
    registry.register(
        "objc_storeWeak",
        stub_handler(|a, mem, _| {
            StubOutcome::Return(if mem.write_u64(a.args[0], a.args[1]).is_ok() {
                a.args[1]
            } else {
                0
            })
        }),
    );
    registry.register(
        "objc_destroyWeak",
        stub_handler(|a, mem, _| {
            let _ = mem.write_u64(a.args[0], 0);
            StubOutcome::Return(0)
        }),
    );
    registry.register(
        "objc_loadWeakRetained",
        stub_handler(|a, mem, _| StubOutcome::Return(mem.read_u64(a.args[0]).unwrap_or(0))),
    );
    registry.register(
        "objc_storeStrong",
        stub_handler(|a, mem, _o| {
            let _ = mem.write_u64(a.args[0], a.args[1]);
            StubOutcome::Return(0)
        }),
    );

    // ---- objc_msgSendSuper2 ----------------------------------------------
    {
        let st = state.clone();
        registry.register(
            "objc_msgSendSuper2",
            stub_handler(move |a, mem, _o| {
                let super_ptr = a.args[0];
                let receiver = mem.read_u64(super_ptr).unwrap_or(0);
                let super_val = mem.read_u64(super_ptr + 8).unwrap_or(0);
                let mut g = st.lock().unwrap();
                let sel_name = g
                    .objc
                    .selector_name(a.args[1])
                    .map(|s| s.to_string())
                    .or_else(|| {
                        let s = mem.read_cstring(a.args[1], 256).unwrap_or_default();
                        if !s.is_empty()
                            && s.chars().all(|c| c.is_ascii_graphic() || c == ' ')
                        {
                            Some(s)
                        } else {
                            None
                        }
                    })
                    .unwrap_or_else(|| format!("<sel 0x{:x}>", a.args[1]));
                let (defining_class,super_class,is_meta)=match objc_super::resolve(&g,mem,&a.addr_names,receiver,super_val){
                    objc_super::Resolution::Raw{defining,parent,is_meta}=>(Some(defining),Some(parent),is_meta),
                    objc_super::Resolution::Invalid=>return g.missing_message("invalid raw objc_msgSendSuper2 ancestry".into(),&sel_name,a.call_site),
                    objc_super::Resolution::NotRaw=>{
                        // Historical synthetic handles used by the Foundation/UIKit
                        // model may directly designate the superclass. Preserve that
                        // lane; raw compiler class records use the real Super2 ABI.
                        let defining=resolve_class_name_from_value(&g.objc,mem,&a.addr_names,super_val);
                        let parent=if g.class_metadata.contains_key(&super_val){
                            defining.as_deref().and_then(|c|g.objc.class_info(c).and_then(|info|info.superclass.clone()))
                        }else{defining.clone()};
                        (defining,parent,false)
                    }
                };
                eprintln!(
                    "[wineglass:objc] objc_msgSendSuper2(recv=0x{receiver:x}, super={super_class:?} (defining={defining_class:?}), sel={sel_name:?}) call_site=0x{:x}",
                    a.call_site
                );
                if sel_name == "layerClass" && g.objc.object_class(receiver).is_none() {
                    let start=super_class.as_deref();
                    if let Some(sc) = start.filter(|name| g.objc.is_subclass_of(name, "UIView")) {
                        return layer_geometry::class_message(&g, mem, sc, receiver, a.args[1]);
                    }
                }
                if let Some(sc) = &super_class {
                    if let Some(imp) = g.indexed_guest_method_imp(mem, sc, &sel_name, is_meta)
                        .or_else(|| if is_meta {None} else {g.objc.lookup_guest_imp(sc, &sel_name)}) {
                        let sid = g.objc.intern_selector(&sel_name);
                        let mut args = [0u64; 8];
                        args[0] = receiver;
                        args[1] = sid;
                        args[2..].copy_from_slice(&a.args[2..]);
                        return StubOutcome::CallGuestWithArgs(imp, args);
                    }
                    if g.objc.is_subclass_of(sc, "UIView") {
                        if let Some(result) = g.view_scale_message(receiver, &sel_name, a.fp[0]) {
                            return result;
                        }
                    }
                }
                match sel_name.as_str() {
                    "initWithFrame:" => {
                        g.set_view_frame_from_fp(receiver, a.fp);
                        StubOutcome::Return(receiver)
                    }
                    "viewDidLoad" => {
                        if !g.vc_views.contains_key(&receiver) {
                            let view = g.objc.alloc_object("UIView");
                            if let Some(vs) = g.ensure_view(view) {
                                vs.frame = Rect {
                                    x: 0.0,
                                    y: 0.0,
                                    width: 390.0,
                                    height: 844.0,
                                };
                                vs.background = ColorRgba(0.0, 0.0, 0.0, 1.0);
                            }
                            g.vc_views.insert(receiver, view);
                        }
                        StubOutcome::Return(receiver)
                    }
                    "init" | "initWithCoder:" => StubOutcome::Return(receiver),
                    _ if g.auto_stub => g.missing_message(format!("super:{super_class:?}"),&sel_name,a.call_site),
                    _ => StubOutcome::Return(receiver),
                }
            }),
        );
    }

    // ---- objc_msgSend ----------------------------------------------------
    {
        let st = state.clone();
        registry.register(
            "objc_msgSend",
            stub_handler(move |a, mem, _out| {
                let receiver = a.args[0];
                let sel_arg = a.args[1];
                let mut g = st.lock().unwrap();

                let sel_name = if let Some(n) = g.objc.selector_name(sel_arg) {
                    n.to_string()
                } else {
                    let s = mem.read_cstring(sel_arg, 256).unwrap_or_default();
                    if !s.is_empty() && s.chars().all(|c| c.is_ascii_graphic() || c == ' ') {
                        s
                    } else {
                        format!("<sel 0x{sel_arg:x}>")
                    }
                };

                if std::env::var_os("WINEGLASS_MESSAGES").is_some(){eprintln!("[wineglass:message] {receiver:#x} {sel_name}");}
                if matches!(sel_name.as_str(),"nextDrawable"|"commandBuffer"|"commandBufferWithDescriptor:"|"commit"|"presentDrawable:"|"addCompletedHandler:"|"renderCommandEncoderWithDescriptor:"|"commandBufferWithUnretainedReferences") && std::env::var_os("WINEGLASS_METAL_TRACE").is_some(){
                    eprintln!("[gpu] {receiver:#x} {sel_name} arg={:#x} at={:#x}",a.args[2],a.call_site);
                }
                if receiver == 0 {
                    return StubOutcome::Return(0);
                }

                if let Some(result)=objc_property::copy_message(&g,a,mem,&sel_name) {return result;}
                if sel_name == "initWithBase64EncodedString:options:" && g.objc.object_class(receiver).is_some_and(|class| g.objc.is_subclass_of(class,"NSData")) {
                    if let Some(data)=foundation_data::decode_base64(&g,a,mem,a.args[3]) {
                        g.data_blobs.insert(receiver,data);return StubOutcome::Return(receiver);
                    }
                    return StubOutcome::Return(0);
                }
                if sel_name == "initWithData:encoding:" && g.objc.object_class(receiver)==Some("NSString") {
                    if let Some(text)=foundation_data::decode_data(&g,a.args[2],a.args[3]) {
                        g.strings.insert(receiver,text);return StubOutcome::Return(receiver);
                    }
                    return StubOutcome::Return(0);
                }
                if matches!(sel_name.as_str(), "initWithCString:encoding:" | "initWithUTF8String:") && g.objc.object_class(receiver)==Some("NSString") {
                    let encoding = if sel_name == "initWithUTF8String:" { 4 } else { a.args[3] };
                    if let Some(text) = foundation_data::decode_cstring(mem, a.args[2], encoding) {
                        g.strings.insert(receiver,text);
                        return StubOutcome::Return(receiver);
                    }
                    return StubOutcome::Return(0);
                }
                if matches!(sel_name.as_str(),"initWithBytes:length:encoding:"|"initWithBytesNoCopy:length:encoding:freeWhenDone:") && g.objc.object_class(receiver)==Some("NSString") {
                    let [_,_,ptr,len,encoding,..]=a.args;
                    if len<=16*1024*1024 && matches!(encoding,1|4){
                        if let Ok(bytes)=mem.read_contiguous_bytes(ptr,len as usize) {
                            if encoding==4 || bytes.is_ascii() {
                                if let Ok(text)=String::from_utf8(bytes){
                                    g.strings.insert(receiver,text);
                                    return StubOutcome::Return(receiver);
                                }
                            }
                        }
                    }
                    if std::env::var_os("WINEGLASS_METAL_TRACE").is_some(){
                        eprintln!("[NSString] byte decode failed ptr={ptr:#x} len={len} encoding={encoding} single_mapping={} site={:#x}",mem.is_mapped(ptr,len),a.call_site);
                    }
                    return StubOutcome::Return(0);
                }
                if g.metal.device.is_some() {
                    // MSL sources may be guest CFConstantStrings as well as
                    // NSString instances created through the Foundation bridge.
                    // Validate the real CFString class and bounded storage.
                    if sel_name=="newLibraryWithSource:options:error:" && !g.strings.contains_key(&a.args[2]) {
                        if let Some(source)=foundation_data::constant_cfstring(a,mem,a.args[2]) {
                            g.strings.insert(a.args[2],source);
                        } else if std::env::var_os("WINEGLASS_METAL_TRACE").is_some() {
                            eprintln!("[metal] source unavailable object={:#x} class={:?} call_site={:#x}",a.args[2],g.objc.object_class(a.args[2]),a.call_site);
                        }
                    }
                    if let Some(result)=metal::message_with_stack(&mut g,&sel_name,a.args,a.sp,mem){return result}
                    if let Some(result)=metal::render::send(&mut g,&sel_name,a.args,a.fp,mem){return result}
                    if sel_name=="newLibraryWithSource:options:error:" && std::env::var_os("WINEGLASS_METAL_TRACE").is_some(){
                        let src=g.get_string(a.args[2]).unwrap_or("");
                        if std::env::var_os("WINEGLASS_TRACE_MSL").is_some() && src.len()<4096 {eprintln!("[msl] {src}");}
                        eprintln!("[metal] library bytes={} entries={:?}",src.len(),src.lines().filter(|l|l.contains("vertex ")||l.contains("fragment ")).take(4).map(|s|s.chars().take(100).collect::<String>()).collect::<Vec<_>>());
                    }
                }
                if let Some(result) = metal::message(&mut g, &sel_name, a.args, mem) {
                    return result;
                }
                // Is the receiver a Class handle (or a loader stub address
                // standing in for a `_OBJC_CLASS_$_*` data symbol)?
                // Clang's bound static dictionary object is an instance. Its
                // raw fields are not an Objective-C class metadata record.
                let literal = constant_dictionary::materialize(&mut g, a, mem, receiver).or_else(||constant_array::materialize(&mut g,a,mem,receiver));
                if literal == Some(false) { return StubOutcome::MissingMessage; }
                let cls_name_opt = if literal == Some(true) { None } else { g
                    .objc
                    .class_name_for_handle(receiver)
                    .map(|s| s.to_string())
                    .or_else(|| {
                        resolve_class_name_from_value(&g.objc, mem, &a.addr_names, receiver)
                    }) };
                if let Some(cls_name) = cls_name_opt {
                    if cls_name=="MTLVertexDescriptor" && sel_name=="vertexDescriptor" {
                        return StubOutcome::Return(g.objc.alloc_object("MTLVertexDescriptor"));
                    }
                    if cls_name=="MTLRenderPassDescriptor" && sel_name=="renderPassDescriptor" {
                        return StubOutcome::Return(g.objc.alloc_object("MTLRenderPassDescriptor"));
                    }
                    if cls_name == "MTLTextureDescriptor" && sel_name == "texture2DDescriptorWithPixelFormat:width:height:mipmapped:" {
                        return StubOutcome::Return(metal::descriptor_2d(&mut g, a.args));
                    }
                    if cls_name == "FIRAnalytics" && sel_name.starts_with("logEvent")
                        && g.container.as_ref().is_some_and(|c| c.id == "com.mediocre.smashhit")
                    {
                        return StubOutcome::Return(0);
                    }
                    if let Some(imp) = g.indexed_guest_method_imp(mem, &cls_name, &sel_name, true) {
                        if std::env::var_os("WINEGLASS_MESSAGES").is_some() {
                            eprintln!("[wineglass:objc] calling +[{cls_name} {sel_name}] at {imp:#x}");
                        }
                        return StubOutcome::CallGuest(imp);
                    }
                    if sel_name == "conformsToProtocol:" {
                        if let Some(result)=objc_protocols::class_message(&g,mem,&a.addr_names,receiver,a.args[2]) {
                            if matches!(&result,StubOutcome::MissingMessage) {
                                return g.missing_message(format!("+{cls_name}"),&sel_name,a.call_site);
                            }
                            return result;
                        }
                    }
                    if cls_name == "NSThread" && sel_name == "isMainThread"
                        && !g.guest_classes.contains_key(&cls_name)
                    {
                        return StubOutcome::Return(u64::from(a.on_main_thread));
                    }
                    if cls_name == "NSJSONSerialization" {
                        if sel_name == "JSONObjectWithData:options:error:" {
                            return StubOutcome::Return(foundation_json::read(&mut g, a, mem));
                        }
                        if sel_name == "dataWithJSONObject:options:error:" {
                            return StubOutcome::Return(foundation_json::write(&mut g, a, mem));
                        }
                    }
                    if let Some(value) = storekit_offline::class_message(&g, &cls_name, &sel_name) {
                        return StubOutcome::Return(value);
                    }
                    if let Some(result) = notification_center::class_message(&mut g, &cls_name, &sel_name, a, mem) {return result;}
                    if let Some(result) = foundation_text::scanner_class_message(&mut g, &cls_name, &sel_name, a, mem) {return result;}
                    if let Some(result) = foundation_text::class_message(&mut g, &cls_name, &sel_name) {
                        return result;
                    }
                    if let Some(result) = foundation_set::class_message(&mut g, &cls_name, &sel_name, a) {
                        return result;
                    }
                    if let Some(result) = foundation_json::class_message(&mut g, &cls_name, &sel_name, a,mem) {
                        return result;
                    }
                    // The offline emulator has no advertising-tracking service
                    // and cannot ask the host for Apple ATT permissions. Return
                    // the genuine restricted status, never an authorization.
                    if cls_name=="ATTrackingManager" && g.offline {
                        if sel_name=="trackingAuthorizationStatus"{return StubOutcome::Return(1);}
                        if sel_name=="requestTrackingAuthorizationWithCompletionHandler:"{
                            if g.pending_main.len()<256{
                                if let Some((imp,bytes))=metal::copy_callback(mem,a.args[2]){
                                    // Block ABI: x0 block, x1 restricted status.
                                    g.pending_main.push_back((std::time::Instant::now(),ButtonAction{sender:0,target:0,selector:1,imp},Some(bytes)));
                                    eprintln!("[wineglass:privacy] offline tracking unavailable; queued Restricted completion");
                                }
                            }
                            return StubOutcome::Return(0);
                        }
                    }
                    if cls_name == "NSUserDefaults" && sel_name == "standardUserDefaults" {
                        return StubOutcome::Return(user_defaults::standard(&mut g));
                    }
                    if let Some(value) = firebase_options::class_message(&mut g, &cls_name, &sel_name, a, mem) {
                        return StubOutcome::Return(value);
                    }
                    if cls_name == "FIROptions" && sel_name == "defaultOptions"
                        && g.offline && !g.guest_classes.contains_key(&cls_name)
                    {
                        return StubOutcome::Return(firebase_options::default_object(&mut g));
                    }
                    let framework = &mut *g;
                    if let Some(result) = bundle_file_manager::class_message(
                        &mut framework.bundle_file_manager, &mut framework.objc, &cls_name, &sel_name
                    ) {
                        return result;
                    }
                    if let Some(result) = audio_session::class_message(&mut g, &cls_name, &sel_name, a, mem) {
                        return result;
                    }
                    if let Some(result) = storyboard::class_message(&mut g, &cls_name, &sel_name, a, mem) { return result; }
                    if let Some(result) = display_link::class_message(&mut g, &cls_name, &sel_name, a, mem) {
                        return result;
                    }
                    match sel_name.as_str() {
                        "alloc" | "new" | "allocWithZone:" if sel_name != "allocWithZone:" || a.args[2] == 0 => {
                            // Guest metaclass overrides (including inherited ones) are resolved
                            // above. The default nil-zone allocation uses the same class/ivar
                            // allocator as objc_alloc and does not send -init.
                            let Some(obj) = allocate_objc_instance(&mut g, mem, &a.addr_names, &cls_name) else {
                                return StubOutcome::Return(0);
                            };
                            if sel_name == "allocWithZone:" {
                                if let Some(ctor) = g.objc.lookup_guest_imp(&cls_name, ".cxx_construct") {
                                    let sid = g.objc.intern_selector(".cxx_construct");
                                    return StubOutcome::CallGuestWithArgs(ctor, [obj, sid, 0, 0, 0, 0, 0, 0]);
                                }
                            }
                            if sel_name == "new" {
                                // Indexed Swift classes deliberately do not eagerly
                                // register their methods during allocation.
                                if let Some(imp) = g.indexed_guest_method_imp(mem, &cls_name, "init", false)
                                    .or_else(|| g.objc.lookup_guest_imp(&cls_name, "init")) {
                                    let sid = g.objc.intern_selector("init");
                                    return StubOutcome::CallGuestWithArgs(imp, [obj, sid, 0, 0, 0, 0, 0, 0]);
                                }
                            }
                            return StubOutcome::Return(obj);
                        }

                        "setWithCapacity:" if cls_name=="NSMutableSet"=>{
                            if a.args[2]>65536{return StubOutcome::Return(0)}
                            let id=g.objc.alloc_object("NSMutableSet");g.arrays.insert(id,Vec::new());return StubOutcome::Return(id);
                        }
                        "UUID" if cls_name=="NSUUID"=>{
                            if g.uuids.len()>=4096{return StubOutcome::Return(0)}
                            let mut bytes=[0u8;16];
                            if getrandom::fill(&mut bytes).is_err(){return StubOutcome::Return(0)}
                            bytes[6]=(bytes[6]&15)|64;bytes[8]=(bytes[8]&63)|128;
                            let id=g.objc.alloc_object("NSUUID");g.uuids.insert(id,bytes);
                            return StubOutcome::Return(id);
                        }
                        "data" if cls_name=="NSMutableData"||cls_name=="NSData"=>{
                            let id=g.objc.alloc_object(&cls_name);g.data_blobs.insert(id,vec![]);return StubOutcome::Return(id);
                        }
                        "stringWithFormat:" if cls_name == "NSString" => {
                            return foundation_format::string_with_format(&mut g, a, mem);
                        }
                        "stringWithString:" if cls_name == "NSString" => {
                            return StubOutcome::Return(foundation_data::copy_string(&mut g, a, mem));
                        }
                        "dictionaryWithObjects:forKeys:count:" if matches!(cls_name.as_str(),"NSDictionary"|"NSMutableDictionary") => {
                            let count=a.args[4];if count>4096{return StubOutcome::Return(0)}
                            let mut values=Vec::new();for i in 0..count{let Some(key)=a.args[3].checked_add(i*8).and_then(|p|mem.read_u64(p).ok()).filter(|p|*p!=0)else{return StubOutcome::Return(0)};let Some(value)=a.args[2].checked_add(i*8).and_then(|p|mem.read_u64(p).ok()).filter(|p|*p!=0)else{return StubOutcome::Return(0)};values.push((key,value));}
                            let obj=g.objc.alloc_object(&cls_name);g.dictionaries.insert(obj,values);return StubOutcome::Return(obj);
                        }
                        "raise:format:" if cls_name=="NSException" => {
                            return foundation_exception::raise_with_format(&mut g,a,mem);
                        }
                        "exceptionWithName:reason:userInfo:" if cls_name=="NSException" => {
                            let obj=g.objc.alloc_object("NSException");
                            g.exceptions.insert(obj,(a.args[2],a.args[3],a.args[4]));
                            return StubOutcome::Return(obj);
                        }
                        "stringWithCString:encoding:" if cls_name == "NSString" => {
                            let text = foundation_data::decode_cstring(mem, a.args[2], a.args[3]);
                            return StubOutcome::Return(text.map_or(0, |text| g.ns_string(text)));
                        }
                        "stringWithUTF8String:" => {
                            let text = mem.read_cstring(a.args[2], 4096).unwrap_or_default();
                            let obj = g.objc.alloc_object("NSString");
                            g.strings.insert(obj, text);
                            return StubOutcome::Return(obj);
                        }
                        "blackColor" => {
                            return StubOutcome::Return(
                                g.alloc_color(ColorRgba(0.0, 0.0, 0.0, 1.0)),
                            );
                        }
                        "whiteColor" => {
                            return StubOutcome::Return(
                                g.alloc_color(ColorRgba(1.0, 1.0, 1.0, 1.0)),
                            );
                        }
                        "orangeColor" => {
                            return StubOutcome::Return(g.alloc_color(ColorRgba(
                                1.0,
                                159.0 / 255.0,
                                10.0 / 255.0,
                                1.0,
                            )));
                        }
                        "darkGrayColor" => {
                            return StubOutcome::Return(g.alloc_color(ColorRgba(
                                51.0 / 255.0,
                                51.0 / 255.0,
                                51.0 / 255.0,
                                1.0,
                            )));
                        }
                        "lightGrayColor" => {
                            return StubOutcome::Return(g.alloc_color(ColorRgba(
                                165.0 / 255.0,
                                165.0 / 255.0,
                                165.0 / 255.0,
                                1.0,
                            )));
                        }
                        "systemBlueColor" => {
                            return StubOutcome::Return(g.alloc_color(ColorRgba(
                                10.0 / 255.0,
                                132.0 / 255.0,
                                1.0,
                                1.0,
                            )));
                        }
                        "clearColor" => {
                            return StubOutcome::Return(
                                g.alloc_color(ColorRgba(0.0, 0.0, 0.0, 0.0)),
                            );
                        }
                        "colorWithRed:green:blue:alpha:" => {
                            let r = f64::from_bits(a.fp[0]) as f32;
                            let gr = f64::from_bits(a.fp[1]) as f32;
                            let b = f64::from_bits(a.fp[2]) as f32;
                            let al = f64::from_bits(a.fp[3]) as f32;
                            return StubOutcome::Return(g.alloc_color(ColorRgba(r, gr, b, al)));
                        }
                        "colorWithWhite:alpha:" => {
                            let w = f64::from_bits(a.fp[0]) as f32;
                            let al = f64::from_bits(a.fp[1]) as f32;
                            return StubOutcome::Return(g.alloc_color(ColorRgba(w, w, w, al)));
                        }
                        "systemFontOfSize:" | "systemFontOfSize:weight:" => {
                            let sz = f64::from_bits(a.fp[0]) as f32;
                            let obj = g.objc.alloc_object("UIFont");
                            g.fonts.insert(obj, sz.max(6.0));
                            return StubOutcome::Return(obj);
                        }
                        "systemImageNamed:" => {
                            let name = g.resolve_string_arg(a.args[2], mem);
                            let obj = g.objc.alloc_object("UIImage");
                            g.images.insert(obj, name);
                            return StubOutcome::Return(obj);
                        }
                        "configurationWithPointSize:weight:" => {
                            let obj = g.objc.alloc_object("UIImageSymbolConfiguration");
                            return StubOutcome::Return(obj);
                        }
                        "actionWithTitle:image:identifier:handler:" => {
                            let obj = g.objc.alloc_object("UIAction");
                            g.ui_actions.insert(obj, a.args[5]);
                            if let Ok(invoke) = mem.read_u64(a.args[5] + 24) {
                                g.ui_action_invokes.insert(obj, invoke);
                            }
                            return StubOutcome::Return(obj);
                        }
                        "setCurrentContext:" if cls_name=="EAGLContext" => {
                            let context=a.args[2];
                            if context!=0 && !g.eagl_contexts.contains_key(&context){return StubOutcome::Return(0)}
                            g.current_context=context;
                            return StubOutcome::Return(1);
                        }
                        "currentContext" if cls_name=="EAGLContext" => return StubOutcome::Return(g.current_context),
                        "layerClass" if g.objc.is_subclass_of(&cls_name, "UIView") => {
                            return layer_geometry::class_message(&g, mem, &cls_name, receiver, sel_arg);
                        }
                        "class"=>return StubOutcome::Return(receiver),
                        "bundleWithPath:" if cls_name=="NSBundle"=>{
                            let Some(path)=bundle_file_manager::path_string(&g,a,mem,a.args[2]).map(|s|s.into_owned()) else{return StubOutcome::Return(0);};
                            if !g.loaded_bundles.contains_key(&path){return StubOutcome::Return(0);}
                            let obj=g.objc.alloc_object("NSBundle");
                            g.framework_bundles.insert(obj,path);
                            return StubOutcome::Return(obj);
                        }
                        "bundleForClass:" if cls_name=="NSBundle"=>{
                            let Some((_,is_meta))=g.indexed_class_target(mem,a.args[2]) else{return StubOutcome::Return(0);};
                            if is_meta{return StubOutcome::Return(0);}
                            let obj=g.objc.alloc_object("NSBundle");
                            // The CLI indexes guest classes from the selected Mach-O image.
                            // If that is the UnityFramework, its classes belong to that bundle.
                            let framework="/app/Frameworks/UnityFramework.framework";
                            if g.loaded_bundles.contains_key(framework){g.framework_bundles.insert(obj,framework.into());}
                            return StubOutcome::Return(obj);
                        }
                        "arrayWithObjects:count:" if matches!(cls_name.as_str(),"NSArray"|"NSMutableArray")=>{
                            let count=a.args[3];if count>4096{return StubOutcome::Return(0);}
                            let Some(bytes)=mem.read_contiguous_bytes(a.args[2],count as usize*8).ok()else{return StubOutcome::Return(0);};
                            let values:Vec<_>=bytes.chunks_exact(8).map(|b|u64::from_le_bytes(b.try_into().unwrap())).collect();
                            if values.contains(&0){return StubOutcome::Return(0);}
                            let obj=g.objc.alloc_object(&cls_name);g.arrays.insert(obj,values);return StubOutcome::Return(obj);
                        }
                        "mainBundle" => return StubOutcome::Return(g.objc.alloc_object("NSBundle")),
                        "dictionaryWithContentsOfFile:"=>{
                            let path=g.resolve_string_arg(a.args[2],mem);
                            let name=path.strip_prefix("/app/").unwrap_or(&path);
                            let kind = resource_phase_profile::Kind::Plist;
                            let started = g.resource_phase_profile.start(kind);
                            let data = g.container.as_ref().and_then(|c| c.files.get(name));
                            let input_bytes = data.map_or(0, |d| d.len() as u64);
                            let value = data.and_then(|d| plist::Value::from_reader(std::io::Cursor::new(d.as_slice())).ok());
                            eprintln!("[bundle] plist {name:?} loaded={}", value.is_some());
                            let result = value.map_or(0, |v| g.plist_object(&v));
                            g.resource_phase_profile.record(kind, started, input_bytes, 0, result != 0);
                            return StubOutcome::Return(result);
                        }
                        "dataWithBase64EncodedString:" | "dataWithBase64EncodedString:options:" if cls_name=="NSData" => {
                            let options=if sel_name=="dataWithBase64EncodedString:" {0}else{a.args[3]};
                            let Some(data)=foundation_data::decode_base64(&g,a,mem,options) else {return StubOutcome::Return(0)};
                            let obj=g.objc.alloc_object("NSData");g.data_blobs.insert(obj,data);return StubOutcome::Return(obj);
                        }
                        "dataWithBytes:length:"=>{
                            if a.args[3]>64*1024*1024{return StubOutcome::Return(0)}
                            let Ok(data)=mem.read_bytes(a.args[2],a.args[3]as usize)else{return StubOutcome::Return(0)};
                            let obj=g.objc.alloc_object("NSData");
                            g.data_blobs.insert(obj,data);
                            return StubOutcome::Return(obj);
                        }
                        "imageWithData:"=>{
                            let Some(bytes) = g.data_blobs.get(&a.args[2]) else {
                                return StubOutcome::Return(0);
                            };
                            let kind = resource_phase_profile::Kind::ImageDecode;
                            let started = g.resource_phase_profile.start(kind);
                            let input_bytes = bytes.len() as u64;
                            let decoded = bitmap::decode(bytes);
                            let rgba_bytes = decoded.as_ref().map_or(0, |img| img.as_raw().len() as u64);
                            g.resource_phase_profile.record(kind, started, input_bytes, rgba_bytes, decoded.is_some());
                            let Some(img) = decoded else { return StubOutcome::Return(0); };
                            eprintln!("[wineglass:image] decoded {}x{}",img.width(),img.height());
                            let obj=g.objc.alloc_object("UIImage");
                            g.decoded.insert(obj,Arc::new(img));
                            return StubOutcome::Return(obj);
                        }
                        "dataWithContentsOfFile:" => {
                            let path=g.resolve_string_arg(a.args[2],mem);
                            let data = g.container.as_ref()
                                .and_then(|c| nsdata_storage::read(c, &path));
                            let Some(data)=data else{return StubOutcome::Return(0)};
                            let obj=g.objc.alloc_object("NSData");
                            g.data_blobs.insert(obj,data);
                            return StubOutcome::Return(obj);
                        }
                        "mainScreen" | "screens" if cls_name == "UIScreen" => {
                            let scr = g.main_screen_object();
                            if sel_name == "mainScreen" { return StubOutcome::Return(scr); }
                            let array = g.objc.alloc_object("NSArray");
                            g.arrays.insert(array, vec![scr]);
                            return StubOutcome::Return(array);
                        }
                        "mapTableWithKeyOptions:valueOptions:" if cls_name == "NSMapTable" => {
                            let table = g.objc.alloc_object("NSMapTable");
                            g.dictionaries.insert(table, Vec::new());
                            return StubOutcome::Return(table);
                        }
                        "activateConstraints:" => {
                            if let Some(elems) = g.arrays.get(&a.args[2]).cloned() {
                                for e in elems {
                                    if let Some(c) = g.constraints.get_mut(&e) {
                                        c.active = true;
                                    }
                                }
                            }
                            g.solve_layout();
                            return StubOutcome::Return(0);
                        }
                        "decimalNumberWithString:" => {
                            let s = g.resolve_string_arg(a.args[2], mem);
                            let obj = g.objc.alloc_object("NSDecimalNumber");
                            g.decimals.insert(obj, s);
                            return StubOutcome::Return(obj);
                        }
                        "date" => {
                            let obj = g.objc.alloc_object("NSDate");
                            g.dates.insert(obj, wineglass_host::unix_time_f64());
                            return StubOutcome::Return(obj);
                        }
                        "dateWithTimeIntervalSince1970:" => {
                            let obj = g.objc.alloc_object("NSDate");
                            g.dates.insert(obj, f64::from_bits(a.fp[0]));
                            return StubOutcome::Return(obj);
                        }
                        "localTimeZone" | "systemTimeZone" => {
                            let obj = g.objc.alloc_object("NSTimeZone");
                            return StubOutcome::Return(obj);
                        }
                        "currentDevice" => {
                            let obj = g.objc.alloc_object("UIDevice");
                            return StubOutcome::Return(obj);
                        }
                        "URLWithString:" => {
                            let raw = g.resolve_string_arg(a.args[2], mem);
                            let obj = g.objc.alloc_object("NSURL");
                            g.urls.insert(obj, raw);
                            return StubOutcome::Return(obj);
                        }
                        "requestWithURL:cachePolicy:timeoutInterval:" => {
                            return foundation_http::create_with_options(&mut g, &cls_name, a);
                        }
                        "sendSynchronousRequest:returningResponse:error:" if cls_name == "NSURLConnection" => {
                            return foundation_http::send_synchronous(&st, g, a, mem);
                        }
                        "requestWithURL:" => {
                            g.foundation_http.note("request.basic", 0);
                            let url_str = g.urls.get(&a.args[2]).cloned().unwrap_or_default();
                            let obj = g.objc.alloc_object("NSURLRequest");
                            g.requests
                                .insert(obj, wineglass_host::HttpRequest::get(url_str));
                            return StubOutcome::Return(obj);
                        }
                        "defaultSessionConfiguration" | "ephemeralSessionConfiguration" | "sessionWithConfiguration:" | "sessionWithConfiguration:delegate:delegateQueue:" if g.offline => {
                            if let Some(result)=session_offline::class_message(&mut g,&cls_name,&sel_name,a){return result;}
                            return StubOutcome::Return(0);
                        }
                        "sharedSession" => {
                            let obj = g.objc.alloc_object("NSURLSession");
                            return StubOutcome::Return(obj);
                        }
                        "buttonWithType:" => {
                            let obj = g.objc.alloc_object("UIButton");
                            let _ = g.ensure_view(obj);
                            return StubOutcome::Return(obj);
                        }
                        "sharedApplication" if cls_name == "UIApplication" => {
                            return StubOutcome::Return(g.shared_uikit_application());
                        }
                        _ => {
                            if g.auto_stub {
                                return g.missing_message(format!("+{cls_name}"), &sel_name, a.call_site);
                            }
                            g.objc.dispatch(receiver, &sel_name, &a.args[2..]);
                            return StubOutcome::Return(0);
                        }
                    }
                }

                // Instance method dispatch: check guest-registered IMP first!
                if let Some(cls_name) = g.objc.object_class(receiver).map(|s| s.to_string()) {
                    if let Some(imp) = g.indexed_guest_method_imp(mem, &cls_name, &sel_name, false)
                        .or_else(|| g.objc.lookup_guest_imp(&cls_name, &sel_name)) {
                        return StubOutcome::CallGuest(imp);
                    }
                }

                if sel_name == "conformsToProtocol:" {
                    if let Some(result)=objc_protocols::instance_message(&g,mem,&a.addr_names,receiver,a.args[2]) {
                        if matches!(&result,StubOutcome::MissingMessage) {
                            let name=g.objc.object_class(receiver).unwrap_or("<unknown>").to_owned();
                            return g.missing_message(format!("-{name}"),&sel_name,a.call_site);
                        }
                        return result;
                    }
                }
                if let Some(result)=connection_offline::message(&mut g,receiver,&sel_name,a){return result;}
                if let Some(result)=session_offline::message(&mut g,receiver,&sel_name,a,mem){return result;}
                if sel_name=="initWithDomain:code:userInfo:" && g.objc.object_class(receiver)==Some("NSError") {
                    let domain=bundle_file_manager::path_string(&g,a,mem,a.args[2]).map(|s|s.into_owned()).unwrap_or_default();
                    if domain.is_empty(){return StubOutcome::Return(0)}
                    let description=format!("{domain} error {}",a.args[3]as i64);
                    g.errors.insert(receiver,(a.args[3] as i64,description));g.error_details.insert(receiver,(a.args[2],a.args[4]));return StubOutcome::Return(receiver);
                }
                if sel_name=="initWithURL:" && matches!(g.objc.object_class(receiver),Some("NSURLRequest"|"NSMutableURLRequest")) {
                    let Some(url)=g.urls.get(&a.args[2]).cloned()else{return StubOutcome::Return(0)};
                    g.requests.insert(receiver,wineglass_host::HttpRequest::get(url));return StubOutcome::Return(receiver);
                }
                if sel_name=="performSelectorOnMainThread:withObject:waitUntilDone:" {
                    let selector=a.args[2];
                    let name=g.objc.selector_name(selector).map(str::to_owned).or_else(||mem.read_cstring(selector,256).ok().filter(|v|!v.is_empty()&&v.len()<256&&v.bytes().all(|b|b.is_ascii_alphanumeric()||matches!(b,b'_'|b':'))));
                    if let Some(name)=name {
                        if let Some(imp)=g.objc.object_class(receiver).and_then(|c|g.objc.lookup_guest_imp(c,&name)) {
                            if a.args[4]!=0 && a.on_main_thread {return StubOutcome::CallGuestWithArgs(imp,[receiver,selector,a.args[3],0,0,0,0,0]);}
                            if a.args[4]==0&&g.pending_main.len()<256 {
                                g.pending_main.push_back((std::time::Instant::now(),ButtonAction{target:receiver,selector,sender:a.args[3],imp},None));
                                eprintln!("[wineglass:dispatch] queued guest main selector");
                            }
                        }
                    }
                    return StubOutcome::Return(0);
                }

                if let Some(result) = storyboard::instance_message(&mut g, receiver, &sel_name, a, mem) { return result; }
                if let Some(value) = g.firebase_options.property(receiver, &sel_name) {
                    return StubOutcome::Return(value);
                }
                if let Some(result) = storekit_offline::message(&mut g, receiver, &sel_name, a) {
                    return result;
                }
                if let Some(result) = notification_center::message(&mut g, receiver, &sel_name, a, mem) {return result;}
                if let Some(result) = foundation_lock::message(&mut g,receiver,&sel_name,mem) {return result;}
                if let Some(result) = foundation_text::scanner_message(&mut g, receiver, &sel_name, a, mem) {return result;}
                if let Some(result) = foundation_text::message(&mut g, receiver, &sel_name, a, mem) {
                    return result;
                }
                if let Some(result) = foundation_set::message(&mut g, receiver, &sel_name, a, mem) {
                    return result;
                }
                if let Some(result) = foundation_json::message(&mut g, receiver, &sel_name, a, mem) {
                    return result;
                }
                if let Some(result) = user_defaults::message(&mut g, receiver, &sel_name, a, mem) {
                    return result;
                }
                if let Some(result) = firebase_options::remote_message(&mut g, &st, receiver, &sel_name, a, mem) {
                    return result;
                }
                if let Some(result) = firebase_options::auth_message(&mut g, &st, receiver, &sel_name, a, mem) {
                    return result;
                }
                if let Some(value) = firebase_options::instance_message(&mut g, receiver, &sel_name, a, mem) {
                    return StubOutcome::Return(value);
                }
                if let Some(result) = audio_session::instance_message(&mut g, receiver, &sel_name, a, mem) {
                    return result;
                }
                if let Some(result) = display_link::instance_message(&mut g, receiver, &sel_name, a) {
                    return result;
                }
                if let Some(result) = touch::instance_message(&mut g, receiver, &sel_name, a, mem) {
                    return result;
                }
                if let Some(result) = g.view_scale_message(receiver, &sel_name, a.fp[0]) {
                    return result;
                }
                if let Some(result) = layer_geometry::message(&mut g, receiver, &sel_name, a) {
                    return result;
                }
                // Built-in UIKit / Foundation instance methods.
                if let Some(state) = g.uikit_application_state(receiver) {
                    if sel_name == "applicationState" {
                        return StubOutcome::Return(state as u64);
                    }
                    if sel_name == "keyWindow" {return StubOutcome::Return(g.key_window.unwrap_or(0));}
                    if sel_name == "delegate" {
                        return StubOutcome::Return(g.uikit_application_delegate(receiver).unwrap_or(0));
                    }
                }
                if let Some(result) = volume_attributes::message(&mut g, receiver, &sel_name, a, mem) {
                    return result;
                }
                if let Some(result) = bundle_file_manager::instance_message(&mut g, receiver, &sel_name, a, mem) {
                    return result;
                }
                match sel_name.as_str() {
                    "performSelector:withObject:afterDelay:" => {
                        let name=g.objc.selector_name(a.args[2]).map(str::to_owned).or_else(||mem.read_cstring(a.args[2],256).ok());
                        let delay=f64::from_bits(a.fp[0]);
                        if let Some(imp)=name.and_then(|n|g.objc.lookup_guest_imp(g.objc.object_class(receiver)?,&n)){
                            if delay.is_finite() && g.pending_main.len()<256 {
                                if let Some(due)=std::time::Duration::try_from_secs_f64(delay.max(0.)).ok().and_then(|d|std::time::Instant::now().checked_add(d)){
                                    g.pending_main.push_back((due, ButtonAction{sender:a.args[3],target:receiver,selector:a.args[2],imp},None));
                                }
                            }
                        }
                        StubOutcome::Return(0)
                    }
                    "initWithAPI:" if g.objc.object_class(receiver)==Some("EAGLContext") => {
                        if a.args[2]!=2 { return StubOutcome::Return(0); }
                        g.eagl_contexts.insert(receiver,a.args[2]);
                        StubOutcome::Return(receiver)
                    }
                    "API" if g.eagl_contexts.contains_key(&receiver)=> StubOutcome::Return(g.eagl_contexts[&receiver]),
                    "countByEnumeratingWithState:objects:count:"=>{
                        let [_,_,state,buf,limit,..]=a.args;
                        let start=mem.read_u64(state).unwrap_or(0)as usize;
                        let Some(items)=g.arrays.get(&receiver)else{return StubOutcome::Return(0)};
                        let mut n=0;
                        for item in items.iter().skip(start).take(limit as usize){
                            if mem.write_u64(buf.wrapping_add(n*8),*item).is_err(){break}
                            n+=1;
                        }
                        let _=mem.write_u64(state,start as u64+n);
                        let _=mem.write_u64(state.wrapping_add(8),buf);
                        let _=mem.write_u64(state.wrapping_add(16),state.wrapping_add(24));
                        if touch::trace_is_active(&g) { eprintln!("[wineglass:touch-probe] enumerate receiver={receiver:#x} start={start} returned={n}"); }
                        StubOutcome::Return(n)
                    }
                    "isKindOfClass:"|"isMemberOfClass:"=>{
                        let target=resolve_class_name_from_value(&g.objc,mem,&a.addr_names,a.args[2]);
                        let class=g.objc.object_class(receiver);
                        StubOutcome::Return(class.zip(target.as_deref()).is_some_and(|(c,t)|if sel_name=="isMemberOfClass:"{c==t}else{g.objc.is_subclass_of(c,t)}) as u64)
                    }
                    "setObject:forKey:" if g.objc.object_class(receiver) == Some("NSMapTable") => {
                        let entries = g.dictionaries.entry(receiver).or_default();
                        entries.retain(|pair| pair.0 != a.args[3]);
                        if a.args[2] != 0 { entries.push((a.args[3], a.args[2])); }
                        StubOutcome::Return(0)
                    }
                    "removeObjectForKey:" if g.objc.object_class(receiver) == Some("NSMapTable") => {
                        g.dictionaries.entry(receiver).or_default().retain(|pair| pair.0 != a.args[2]);
                        StubOutcome::Return(0)
                    }
                    "objectForKey:" if g.objc.object_class(receiver) == Some("NSMapTable") => {
                        let value = g.dictionaries.get(&receiver).and_then(|items| items.iter()
                            .find(|pair| pair.0 == a.args[2])).map_or(0, |pair| pair.1);
                        StubOutcome::Return(value)
                    }
                    "rootViewController" if g.objc.object_class(receiver) == Some("UIWindow") =>
                        StubOutcome::Return(g.root_view_controller.unwrap_or(0)),
                    "objectForKey:"|"objectForKeyedSubscript:" if g.dictionaries.contains_key(&receiver)=>{
                        let string=|id|g.get_string(id).map(str::to_owned).or_else(||foundation_data::constant_cfstring(a,mem,id));
                        let key=a.args[2];let text=string(key);
                        let value=g.dictionaries[&receiver].iter().find(|(k,_)|*k==key||text.as_ref().is_some_and(|s|string(*k).as_ref()==Some(s))).map_or(0,|(_,v)|*v);
                        StubOutcome::Return(value)
                    }
                    "copy"|"copyWithZone:"|"mutableCopy"|"mutableCopyWithZone:" if g.dictionaries.contains_key(&receiver)=>{
                        let values=g.dictionaries[&receiver].clone();
                        let class=if sel_name.starts_with("mutableCopy"){"NSMutableDictionary"}else{"NSDictionary"};
                        let obj=g.objc.alloc_object(class);g.dictionaries.insert(obj,values);StubOutcome::Return(obj)
                    }
                    "copy"|"copyWithZone:"|"mutableCopy"|"mutableCopyWithZone:" if g.arrays.contains_key(&receiver)=>{
                        let values=g.arrays[&receiver].clone();
                        let class=if sel_name.starts_with("mutableCopy"){"NSMutableArray"}else{"NSArray"};
                        let obj=g.objc.alloc_object(class);g.arrays.insert(obj,values);StubOutcome::Return(obj)
                    }
                    "isEqual:" if g.objc.object_class(receiver)==Some("NSString") || foundation_data::constant_cfstring(a,mem,receiver).is_some()=>{
                        let value=|id|g.get_string(id).map(str::to_owned).or_else(||foundation_data::constant_cfstring(a,mem,id));
                        StubOutcome::Return(u64::from(value(receiver).zip(value(a.args[2])).is_some_and(|(x,y)|x==y)))
                    }
                    "setValuesForKeysWithDictionary:" if g.objc.object_class(receiver)==Some("NSMutableDictionary")=>{
                        let Some(source)=g.dictionaries.get(&a.args[2]).cloned()else{return StubOutcome::MissingMessage;};
                        let mut dest=g.dictionaries.get(&receiver).cloned().unwrap_or_default();
                        for (key,value) in source {
                            let text=g.get_string(key).map(str::to_owned).or_else(||foundation_data::constant_cfstring(a,mem,key));
                            let matching=dest.iter().position(|(id,_)|*id==key||text.as_ref().is_some_and(|t|g.get_string(*id).map(str::to_owned).or_else(||foundation_data::constant_cfstring(a,mem,*id)).as_ref()==Some(t)));
                            if let Some(i)=matching{dest[i].1=value;}else if dest.len()<4096{dest.push((key,value));}else{return StubOutcome::MissingMessage;}
                        }
                        g.dictionaries.insert(receiver,dest);StubOutcome::Return(0)
                    }
                    "enumerateKeysAndObjectsUsingBlock:" if g.dictionaries.contains_key(&receiver)=>{
                        let entries=g.dictionaries[&receiver].clone();if entries.is_empty(){return StubOutcome::Return(0);}
                        if entries.len()>64{return StubOutcome::MissingMessage;}
                        let block=a.args[2];let Some(invoke)=mem.read_u64(block.wrapping_add(16)).ok().filter(|v|*v!=0&&*v&3==0&&mem.is_mapped(*v,4))else{return StubOutcome::MissingMessage;};
                        let Some(stop)=mem.allocate_scratch(1)else{return StubOutcome::MissingMessage;};
                        if mem.write_bytes(stop,&[0]).is_err(){mem.release_scratch(stop);return StubOutcome::MissingMessage;}
                        fn callback(entries:Arc<Vec<(u64,u64)>>,index:usize,block:u64,invoke:u64,stop:u64)->GuestCallback{
                            let (key,value)=entries[index];GuestCallback::new(invoke,[block,key,value,stop,0,0,0,0],move|_,mem|{
                                if mem.read_u8(stop).unwrap_or(1)!=0||index+1==entries.len(){GuestCallbackResult::Return(0)}else{GuestCallbackResult::Call(callback(entries.clone(),index+1,block,invoke,stop))}
                            })
                        }
                        StubOutcome::GuestCallback(callback(Arc::new(entries),0,block,invoke,stop).with_scratch(stop))
                    }
                    "count" if g.dictionaries.contains_key(&receiver)=>StubOutcome::Return(g.dictionaries[&receiver].len()as u64),
                    "allKeys" if g.dictionaries.contains_key(&receiver)=>{
                        let keys=g.dictionaries[&receiver].iter().map(|p|p.0).collect();
                        let array=g.objc.alloc_object("NSArray");
                        g.arrays.insert(array,keys);
                        StubOutcome::Return(array)
                    }
                    "renderbufferStorage:fromDrawable:" if receiver==g.current_context=>{
                        let target=a.args[2] as u32;
                        let layer=a.args[3];
                        let root=g.root_view_controller.and_then(|id|g.vc_views.get(&storyboard::active_controller(&g,id)).copied());
                        let metrics=g.window_drawable_metrics();
                        let accepted=if let (Some(view),Some((logical,scale)))=(root,metrics) {
                            if !g.eagl_layers.contains(&layer) || g.layers.get(&layer)!=Some(&view) {
                                false
                            } else {
                                g.gl.entry(receiver).or_default().store_window_renderbuffer(target,layer,view,logical,scale)
                            }
                        } else { false };
                        StubOutcome::Return(u64::from(accepted))
                    }
                    "presentRenderbuffer:" if receiver==g.current_context=>{
                        let screen=g.screen();
                        let metrics=g.window_drawable_metrics();
                        let context=g.gl.entry(receiver).or_default();
                        context.set_window_drawable_metrics(metrics);
                        context.observe_window_renderbuffer_present(a.args[2] as u32);
                        context.present(screen);
                        StubOutcome::Return(1)
                    }
                    "CGImage" if g.decoded.contains_key(&receiver)=>StubOutcome::Return(receiver),
                    "objectAtIndex:"|"objectAtIndexedSubscript:"|"firstObject"|"lastObject" if g.arrays.contains_key(&receiver)=>{
                        let items=&g.arrays[&receiver];
                        StubOutcome::Return(match sel_name.as_str(){
                            "firstObject"=>items.first(),"lastObject"=>items.last(),_=>items.get(a.args[2] as usize)
                        }.copied().unwrap_or(0))
                    }
                    "componentsSeparatedByString:"=>{
                        constant_array::components(&mut g,a,mem,receiver,a.args[2])
                            .map_or(StubOutcome::MissingMessage,StubOutcome::Return)
                    }
                    "containsObject:" if g.arrays.contains_key(&receiver)=>{
                        constant_array::contains(&g,a,mem,receiver,a.args[2])
                            .map_or(StubOutcome::MissingMessage,|yes|StubOutcome::Return(u64::from(yes)))
                    }
                    "count" if g.arrays.contains_key(&receiver)=>StubOutcome::Return(g.arrays[&receiver].len() as u64),
                    "cStringUsingEncoding:" => {
                        StubOutcome::Return(foundation_data::cstring_with_encoding(&mut g, a, mem).unwrap_or(0))
                    }
                    "UTF8String"|"fileSystemRepresentation" if g.strings.contains_key(&receiver)=>{
                        let g = &mut *g;
                        let text = &g.strings[&receiver];
                        StubOutcome::Return(g.c_strings.get(text, mem).unwrap_or(0))
                    }
                    "UTF8String"|"fileSystemRepresentation" => {
                        StubOutcome::Return(foundation_data::constant_utf8_string(&mut g, a, mem, receiver).unwrap_or(0))
                    }
                    "copy" if g.objc.object_class(receiver)==Some("NSString") && g.strings.contains_key(&receiver) => StubOutcome::Return(receiver),
                    "copy" if foundation_data::constant_cfstring(a, mem, receiver).is_some() => StubOutcome::Return(receiver),
                    "copy"|"mutableCopy" => {
                        if let Some(class)=g.objc.object_class(receiver).map(str::to_owned){
                            let selector=if sel_name=="copy"{"copyWithZone:"}else{"mutableCopyWithZone:"};
                            if let Some(imp)=g.indexed_guest_method_imp(mem,&class,selector,false).or_else(||g.objc.lookup_guest_imp(&class,selector)){
                                let sid=g.objc.intern_selector(selector);return StubOutcome::CallGuestWithArgs(imp,[receiver,sid,0,0,0,0,0,0]);
                            }
                        }
                        StubOutcome::Return(0)
                    }
                    "isAbsolutePath" => {
                        // Foundation recognizes POSIX and tilde absolute paths
                        // lexically. No host lookup or tilde expansion occurs.
                        let absolute = bundle_file_manager::path_string(&g, a, mem, receiver)
                            .is_some_and(|path| path.starts_with(['/', '~']));
                        StubOutcome::Return(u64::from(absolute))
                    }
                    "stringByAppendingString:"=>{
                        let Some(lhs)=bundle_file_manager::path_string(&g,a,mem,receiver) else{return StubOutcome::Return(0);};
                        let Some(rhs)=bundle_file_manager::path_string(&g,a,mem,a.args[2]) else{return StubOutcome::Return(0);};
                        let text=format!("{lhs}{rhs}");
                        StubOutcome::Return(g.ns_string(text))
                    }
                    "isLoaded"|"load" if g.framework_bundles.contains_key(&receiver)=>StubOutcome::Return(1),
                    "principalClass" if g.framework_bundles.contains_key(&receiver)=>StubOutcome::Return(g.loaded_bundles[&g.framework_bundles[&receiver]]),
                    "resourcePath"|"bundlePath" if g.framework_bundles.contains_key(&receiver)=>{
                        let path=g.framework_bundles[&receiver].clone();
                        StubOutcome::Return(g.ns_string(path))
                    }
                    "stringByAppendingPathComponent:" if g.strings.contains_key(&receiver)=>{
                        let component=g.resolve_string_arg(a.args[2],mem);
                        let path=format!("{}/{}",g.strings[&receiver].trim_end_matches('/'),component.trim_start_matches('/'));
                        StubOutcome::Return(g.ns_string(path))
                    }
                    "getUUIDBytes:" if g.uuids.contains_key(&receiver)=>{
                        let b=g.uuids[&receiver];
                        if mem.write_bytes(a.args[2],&b).is_err(){return StubOutcome::Exit(139);}
                        StubOutcome::Return(0)
                    }
                    "UUIDString" if g.uuids.contains_key(&receiver)=>{
                        let b=g.uuids[&receiver];
                        StubOutcome::Return(g.ns_string(format!("{:02X}{:02X}{:02X}{:02X}-{:02X}{:02X}-{:02X}{:02X}-{:02X}{:02X}-{:02X}{:02X}{:02X}{:02X}{:02X}{:02X}",b[0],b[1],b[2],b[3],b[4],b[5],b[6],b[7],b[8],b[9],b[10],b[11],b[12],b[13],b[14],b[15])))
                    }
                    "lowercaseString"|"uppercaseString"=>{
                        let text=bundle_file_manager::path_string(&g,a,mem,receiver).map(|s|s.into_owned()).or_else(||foundation_data::constant_cfstring(a,mem,receiver));
                        StubOutcome::Return(text.map_or(0,|s|g.ns_string(if sel_name=="lowercaseString"{s.to_lowercase()}else{s.to_uppercase()})))
                    }
                    "isEqualToString:" => {
                        let lhs=bundle_file_manager::path_string(&g,a,mem,receiver).or_else(||foundation_data::constant_cfstring(a,mem,receiver).map(std::borrow::Cow::Owned));
                        let rhs=bundle_file_manager::path_string(&g,a,mem,a.args[2]).or_else(||foundation_data::constant_cfstring(a,mem,a.args[2]).map(std::borrow::Cow::Owned));
                        StubOutcome::Return(u64::from(lhs.zip(rhs).is_some_and(|(l,r)|l==r)))
                    }
                    "systemVersion" if g.objc.object_class(receiver)==Some("UIDevice") => StubOutcome::Return(g.ns_string("16.0".into())),
                    "model" if g.objc.object_class(receiver)==Some("UIDevice") => StubOutcome::Return(g.ns_string("iPhone".into())),
                    "userInterfaceIdiom" if g.objc.object_class(receiver)==Some("UIDevice")=>StubOutcome::Return(0),
                    "infoDictionary"|"objectForInfoDictionaryKey:" if g.objc.object_class(receiver)==Some("NSBundle")=>{
                        let key=bundle_file_manager::path_string(&g,a,mem,a.args[2]).map(|s|s.into_owned());
                        let data=g.container.as_ref().and_then(|c|c.files.get("Info.plist")).and_then(|d|plist::Value::from_reader(std::io::Cursor::new(d.as_slice())).ok());
                        let value=data.and_then(|v|if sel_name=="infoDictionary"{Some(v)}else{v.as_dictionary()?.get(&key?).cloned()});
                        StubOutcome::Return(value.map_or(0,|v|g.plist_object(&v)))
                    }
                    "bundleIdentifier" => {
                        let id=g.container.as_ref().map(|c|c.id.clone());
                        StubOutcome::Return(id.map_or(0,|id|g.ns_string(id)))
                    }
                    "executablePath" if g.objc.object_class(receiver) == Some("NSBundle")
                        && !g.framework_bundles.contains_key(&receiver) => {
                        let path = g.main_executable_path.clone();
                        StubOutcome::Return(path.map_or(0, |p| g.ns_string(p)))
                    }
                    "resourcePath" | "bundlePath" => StubOutcome::Return(g.ns_string("/app".into())),
                    "pathForResource:ofType:"|"pathForResource:ofType:inDirectory:"
                        if g.objc.object_class(receiver).is_some_and(|class|g.objc.is_subclass_of(class,"NSBundle")) => {
                        let found=(||{
                            let name=bundle_file_manager::path_string(&g,a,mem,a.args[2])?;
                            let kind=if a.args[3]==0{None}else{Some(bundle_file_manager::path_string(&g,a,mem,a.args[3])?)};
                            let directory=if sel_name.ends_with("inDirectory:") && a.args[4]!=0 {Some(bundle_file_manager::path_string(&g,a,mem,a.args[4])?)}else{None};
                            let framework=g.framework_bundles.get(&receiver).map(String::as_str);
                            let scoped=if let Some(path)=framework {
                                let prefix=path.strip_prefix("/app/")?;
                                if let Some(dir)=directory.as_deref(){format!("{prefix}/{dir}")}else{prefix.to_owned()}
                            }else{directory.as_deref().unwrap_or_default().to_owned()};
                            bundle_file_manager::resource_path(g.container.as_ref()?,&name,kind.as_deref(),Some(&scoped))
                        })();
                        StubOutcome::Return(found.map_or(0,|p|g.ns_string(p)))
                    }
                    "base64EncodedStringWithOptions:" | "base64EncodedString" if g.data_blobs.contains_key(&receiver) => {
                        let options=if sel_name=="base64EncodedString" {0}else{a.args[2]};
                        let value=foundation_data::encode_base64(&g,receiver,options);
                        StubOutcome::Return(value.map_or(0,|value|g.ns_string(value)))
                    }
                    "domain" | "userInfo" if g.error_details.contains_key(&receiver) => {
                        let (domain,info)=g.error_details[&receiver];StubOutcome::Return(if sel_name=="domain"{domain}else{info})
                    }
                    "setObject:forKey:" | "setObject:forKeyedSubscript:" | "setValue:forKey:" if g.objc.object_class(receiver)==Some("NSMutableDictionary") => {
                        let key=a.args[3];let value=a.args[2];if key==0{return StubOutcome::Return(0)}
                        let text=bundle_file_manager::path_string(&g,a,mem,key).map(|s|s.into_owned());
                        let existing=g.dictionaries.get(&receiver).and_then(|entries|entries.iter().position(|(id,_)|*id==key||text.as_ref().is_some_and(|text|bundle_file_manager::path_string(&g,a,mem,*id).is_some_and(|s|s==*text))));
                        let entries=g.dictionaries.entry(receiver).or_default();if let Some(i)=existing{entries.remove(i);}if value!=0&&entries.len()<4096{entries.push((key,value));}StubOutcome::Return(0)
                    }
                    "raise" if g.exceptions.contains_key(&receiver) => {
                        foundation_exception::raise_existing(&g,receiver)
                    }
                    "name" | "reason" | "userInfo" if g.exceptions.contains_key(&receiver) => {
                        let (name,reason,info)=g.exceptions[&receiver];
                        StubOutcome::Return(match sel_name.as_str(){"name"=>name,"reason"=>reason,_=>info})
                    }
                    "rangeOfString:" => {
                        let (location, length) = foundation_data::string_range(&g, a, mem);
                        StubOutcome::Return2(location, length)
                    }
                    "dataUsingEncoding:" => {
                        StubOutcome::Return(foundation_data::encode_string(&mut g, a, mem))
                    }
                    "getBytes:" | "getBytes:length:" | "getBytes:range:" if g.objc.object_class(receiver)
                        .is_some_and(|class| g.objc.is_subclass_of(class,"NSData")) => foundation_data::get_bytes(&mut g,a,mem,&sel_name),
                    "bytes" if g.objc.object_class(receiver)
                        .is_some_and(|class| g.objc.is_subclass_of(class, "NSData")) =>
                    {
                        let state = &mut *g;
                        let address = state.data_blobs.get(&receiver).map_or(0, |bytes| {
                            state.data_byte_views.address(receiver, bytes, mem)
                        });
                        StubOutcome::Return(address)
                    }
                    "writeToFile:atomically:" if g.data_blobs.contains_key(&receiver) => {
                        let path = g.resolve_string_arg(a.args[2], mem);
                        let ok = g.container.as_ref().is_some_and(|c| nsdata_storage::write(
                            c, &path, &g.data_blobs[&receiver], a.args[3] as u8 != 0,
                        ));
                        StubOutcome::Return(u64::from(ok))
                    }
                    "initWithCapacity:" | "initWithNibName:bundle:" => StubOutcome::Return(receiver),
                    "initWithWhite:alpha:" => {
                        let w = f64::from_bits(a.fp[0]) as f32;
                        let al = f64::from_bits(a.fp[1]) as f32;
                        g.colors.insert(receiver, ColorRgba(w, w, w, al));
                        StubOutcome::Return(receiver)
                    }
                    "initWithRed:green:blue:alpha:" => {
                        let r = f64::from_bits(a.fp[0]) as f32;
                        let gr = f64::from_bits(a.fp[1]) as f32;
                        let b = f64::from_bits(a.fp[2]) as f32;
                        let al = f64::from_bits(a.fp[3]) as f32;
                        g.colors.insert(receiver, ColorRgba(r, gr, b, al));
                        StubOutcome::Return(receiver)
                    }
                    "retain" | "autorelease" => StubOutcome::Return(receiver),
                    "init" => {
                        if let Some(cls_name) = g.objc.object_class(receiver).map(|s| s.to_string()) {
                            if let Some(imp) = g.objc.lookup_guest_imp(&cls_name, "initWithNibName:bundle:") {
                                let sid = g.objc.intern_selector("initWithNibName:bundle:");
                                return StubOutcome::CallGuestWithArgs(imp, [receiver, sid, 0, 0, 0, 0, 0, 0]);
                            }
                        }
                        StubOutcome::Return(receiver)
                    },
                    "release" => StubOutcome::Return(0),
                    "delegate" | "session" | "activationState" | "windows" | "URLContexts" | "userActivities" | "shortcutItem" | "notificationResponse"
                        if g.is_scene_property(receiver,&sel_name) => {
                        StubOutcome::Return(g.scene_property(receiver,&sel_name).unwrap_or(0))
                    }
                    "screen" if g.objc.object_class(receiver).is_some_and(|c|
                        g.objc.is_subclass_of(c, "UIWindow") || g.objc.is_subclass_of(c, "UIWindowScene")) => {
                        StubOutcome::Return(g.main_screen_object())
                    }
                    "windowScene" if g.objc.object_class(receiver).is_some_and(|c|g.objc.is_subclass_of(c,"UIWindow")) =>
                        StubOutcome::Return(g.scene_windows.get(&receiver).copied().unwrap_or(0)),
                    "window" if g.views.contains_key(&receiver) => {
                        let mut current=receiver;
                        let mut found=0;
                        for _ in 0..64 {
                            if g.objc.object_class(current).is_some_and(|c|g.objc.is_subclass_of(c,"UIWindow")) {
                                found=current;break;
                            }
                            let Some(parent)=g.views.iter().find_map(|(&id,v)|v.subviews.contains(&current).then_some(id)) else{break;};
                            if parent==current {break;}
                            current=parent;
                        }
                        StubOutcome::Return(found)
                    }
                    "initWithWindowScene:" if g.objc.object_class(receiver).is_some_and(|c| g.objc.is_subclass_of(c, "UIWindow")) => {
                        if g.objc.object_class(a.args[2]).is_some_and(|c|g.objc.is_subclass_of(c,"UIWindowScene")) {
                            g.scene_windows.insert(receiver,a.args[2]);
                        }
                        let (w, h) = g.screen();
                        if let Some(window) = g.ensure_view(receiver) {
                            window.frame = Rect { x: 0.0, y: 0.0, width: w as f32, height: h as f32 };
                        }
                        StubOutcome::Return(receiver)
                    }
                    "initWithFrame:" => {
                        g.set_view_frame_from_fp(receiver, a.fp);
                        StubOutcome::Return(receiver)
                    }
                    "nativeBounds" if g.objc.object_class(receiver) == Some("UIScreen") => {
                        let (width, height) = g.display_profile.dimensions(false);
                        let scale = g.display_scale();
                        StubOutcome::ReturnRect([0, 0, (f64::from(width) * scale).to_bits(), (f64::from(height) * scale).to_bits()])
                    }
                    "scale" | "nativeScale" if g.objc.object_class(receiver) == Some("UIScreen") => {
                        StubOutcome::ReturnFloat(g.display_scale().to_bits())
                    }

                    "currentMode" | "preferredMode" if g.objc.object_class(receiver) == Some("UIScreen") => {
                        StubOutcome::Return(g.objc.alloc_object("UIScreenMode"))
                    }
                    "size" if g.objc.object_class(receiver) == Some("UIScreenMode") => {
                        let (w,h) = g.screen();
                        let scale = g.display_scale();
                        StubOutcome::ReturnRect([(w as f64 * scale).to_bits(), (h as f64 * scale).to_bits(),0,0])
                    }
                    "connectedScenes" if g.objc.object_class(receiver) == Some("UIApplication") => {
                        if g.scene_list.is_none() {
                            let scene = g.objc.alloc_object("UIWindowScene");
                            let list = g.objc.alloc_object("NSArray");
                            g.arrays.insert(list, vec![scene]);
                            g.scene_list = Some(list);
                        }
                        StubOutcome::Return(g.scene_list.unwrap())
                    }
                    "allObjects" if Some(receiver) == g.scene_list => StubOutcome::Return(receiver),
                    "interfaceOrientation" if g.objc.object_class(receiver) == Some("UIWindowScene") =>
                        StubOutcome::Return(if g.landscape { 4 } else { 1 }),
                    // The emulated full-screen surface has no system cutouts.
                    "safeAreaInsets" => StubOutcome::ReturnRect([0; 4]),
                    "bounds" => {
                        let cls = g.objc.object_class(receiver).unwrap_or("").to_string();
                        let (w, h) = if cls == "UIScreen" {
                            g.screen()
                        } else if let Some(v) = g.views.get(&receiver) {
                            (v.frame.width, v.frame.height)
                        } else {
                            g.screen()
                        };
                        StubOutcome::ReturnRect([
                            0.0_f64.to_bits(),
                            0.0_f64.to_bits(),
                            (w as f64).to_bits(),
                            (h as f64).to_bits(),
                        ])
                    }
                    "frame" => {
                        let f = g
                            .views
                            .get(&receiver)
                            .map(|v| v.frame)
                            .unwrap_or(Rect {
                                x: 0.0,
                                y: 0.0,
                                width: 390.0,
                                height: 844.0,
                            });
                        StubOutcome::ReturnRect([
                            (f.x as f64).to_bits(),
                            (f.y as f64).to_bits(),
                            (f.width as f64).to_bits(),
                            (f.height as f64).to_bits(),
                        ])
                    }
                    "setFrame:" => {
                        let rect = Rect {
                            x: f64::from_bits(a.fp[0]) as f32,
                            y: f64::from_bits(a.fp[1]) as f32,
                            width: f64::from_bits(a.fp[2]) as f32,
                            height: f64::from_bits(a.fp[3]) as f32,
                        };
                        if let Some(v) = g.ensure_view(receiver) {
                            v.frame = rect;
                        }
                        StubOutcome::Return(0)
                    }
                    "setBackgroundColor:" => {
                        if let Some(&c) = g.colors.get(&a.args[2]) {
                            if let Some(v) = g.ensure_view(receiver) {
                                v.background = c;
                            }
                        }
                        StubOutcome::Return(0)
                    }
                    "addSubview:" => {
                        let child = a.args[2];
                        let _ = g.ensure_view(child);
                        if let Some(v) = g.ensure_view(receiver) {
                            if !v.subviews.contains(&child) {
                                v.subviews.push(child);
                            }
                        }
                        StubOutcome::Return(0)
                    }
                    "setText:" => {
                        let text = g.resolve_string_arg(a.args[2], mem);
                        if let Some(v) = g.ensure_view(receiver) {
                            v.text = text;
                        }
                        StubOutcome::Return(0)
                    }
                    "setTextColor:" => {
                        if let Some(&c) = g.colors.get(&a.args[2]) {
                            if let Some(v) = g.ensure_view(receiver) {
                                v.text_color = c;
                            }
                        }
                        StubOutcome::Return(0)
                    }
                    "setFont:" => {
                        let target_id = g.title_labels.get(&receiver).copied().unwrap_or(receiver);
                        if let Some(&sz) = g.fonts.get(&a.args[2]) {
                            if let Some(v) = g.ensure_view(target_id) {
                                v.font_size = sz;
                            }
                        }
                        StubOutcome::Return(0)
                    }
                    "setAdjustsFontSizeToFitWidth:" => {
                        if let Some(v) = g.ensure_view(receiver) {
                            v.adjusts_font_size = a.args[2] != 0;
                        }
                        StubOutcome::Return(0)
                    }
                    "setMinimumScaleFactor:" => {
                        let f = f64::from_bits(a.fp[0]) as f32;
                        if let Some(v) = g.ensure_view(receiver) {
                            v.minimum_scale_factor = f;
                        }
                        StubOutcome::Return(0)
                    }
                    "setTintColor:" => {
                        if let Some(&c) = g.colors.get(&a.args[2]) {
                            if let Some(v) = g.ensure_view(receiver) {
                                v.tint_color = c;
                            }
                        }
                        StubOutcome::Return(0)
                    }
                    "setClipsToBounds:" => {
                        if let Some(v) = g.ensure_view(receiver) {
                            v.clips_to_bounds = a.args[2] != 0;
                        }
                        StubOutcome::Return(0)
                    }
                    "setTranslatesAutoresizingMaskIntoConstraints:" => {
                        if let Some(v) = g.ensure_view(receiver) {
                            v.translates_autoresizing = a.args[2] != 0;
                        }
                        StubOutcome::Return(0)
                    }
                    "safeAreaLayoutGuide" => {
                        let lg = g.objc.alloc_object("UILayoutGuide");
                        g.layout_guides.insert(lg, receiver);
                        StubOutcome::Return(lg)
                    }
                    "leadingAnchor" | "trailingAnchor" | "topAnchor" | "bottomAnchor"
                    | "widthAnchor" | "heightAnchor" => {
                        let attr = match sel_name.as_str() {
                            "leadingAnchor" => LayoutAnchorAttr::Leading,
                            "trailingAnchor" => LayoutAnchorAttr::Trailing,
                            "topAnchor" => LayoutAnchorAttr::Top,
                            "bottomAnchor" => LayoutAnchorAttr::Bottom,
                            "widthAnchor" => LayoutAnchorAttr::Width,
                            _ => LayoutAnchorAttr::Height,
                        };
                        let (owner_id, is_safe_area) = match g.layout_guides.get(&receiver) {
                            Some(&vid) => (vid, true),
                            None => (receiver, false),
                        };
                        let aid = g.objc.alloc_object("NSLayoutAnchor");
                        g.anchors.insert(
                            aid,
                            LayoutAnchorInfo {
                                owner_id,
                                is_safe_area,
                                attr,
                            },
                        );
                        StubOutcome::Return(aid)
                    }
                    "constraintEqualToAnchor:"
                    | "constraintEqualToAnchor:constant:"
                    | "constraintEqualToAnchor:multiplier:"
                    | "constraintEqualToConstant:" => {
                        let Some(&first) = g.anchors.get(&receiver) else {
                            return StubOutcome::Return(0);
                        };
                        let info = match sel_name.as_str() {
                            "constraintEqualToAnchor:" => LayoutConstraintInfo {
                                first,
                                second: g.anchors.get(&a.args[2]).copied(),
                                constant: 0.0,
                                multiplier: 1.0,
                                active: false,
                            },
                            "constraintEqualToAnchor:constant:" => LayoutConstraintInfo {
                                first,
                                second: g.anchors.get(&a.args[2]).copied(),
                                constant: f64::from_bits(a.fp[0]) as f32,
                                multiplier: 1.0,
                                active: false,
                            },
                            "constraintEqualToAnchor:multiplier:" => LayoutConstraintInfo {
                                first,
                                second: g.anchors.get(&a.args[2]).copied(),
                                constant: 0.0,
                                multiplier: f64::from_bits(a.fp[0]) as f32,
                                active: false,
                            },
                            _ => LayoutConstraintInfo {
                                first,
                                second: None,
                                constant: f64::from_bits(a.fp[0]) as f32,
                                multiplier: 1.0,
                                active: false,
                            },
                        };
                        let cid = g.objc.alloc_object("NSLayoutConstraint");
                        g.constraints.insert(cid, info);
                        StubOutcome::Return(cid)
                    }
                    "setActive:" => {
                        if let Some(c) = g.constraints.get_mut(&receiver) {
                            c.active = a.args[2] != 0;
                        }
                        if a.args[2] != 0 {
                            g.solve_layout();
                        }
                        StubOutcome::Return(0)
                    }
                    "setAxis:" => {
                        if let Some(v) = g.ensure_view(receiver) {
                            v.stack_axis = a.args[2];
                        }
                        StubOutcome::Return(0)
                    }
                    "setSpacing:" => {
                        let sp = f64::from_bits(a.fp[0]) as f32;
                        if let Some(v) = g.ensure_view(receiver) {
                            v.stack_spacing = sp;
                        }
                        StubOutcome::Return(0)
                    }
                    "setDistribution:" | "setAlignment:" => StubOutcome::Return(0),
                    "addArrangedSubview:" => {
                        let child = a.args[2];
                        let _ = g.ensure_view(child);
                        if let Some(v) = g.ensure_view(receiver) {
                            if !v.arranged_subviews.contains(&child) {
                                v.arranged_subviews.push(child);
                            }
                            if !v.subviews.contains(&child) {
                                v.subviews.push(child);
                            }
                        }
                        g.solve_layout();
                        StubOutcome::Return(0)
                    }
                    "titleLabel" => {
                        let lid = g.objc.alloc_object("UILabel");
                        g.title_labels.insert(lid, receiver);
                        StubOutcome::Return(lid)
                    }
                    "setImage:forState:" => {
                        let name = g.images.get(&a.args[2]).cloned();
                        if let Some(v) = g.ensure_view(receiver) {
                            v.image_name = name;
                        }
                        StubOutcome::Return(0)
                    }
                    "setPreferredSymbolConfiguration:forImageIn:" => StubOutcome::Return(0),
                    "setContentHorizontalAlignment:" => {
                        let align = match a.args[2] {
                            1 => TextAlign::Left,
                            2 => TextAlign::Right,
                            _ => TextAlign::Center,
                        };
                        if let Some(v) = g.ensure_view(receiver) {
                            v.align = align;
                        }
                        StubOutcome::Return(0)
                    }
                    "addAction:forControlEvents:" => {
                        if let Some(v) = g.ensure_view(receiver) {
                            v.ui_action = Some(a.args[2]);
                        }
                        StubOutcome::Return(0)
                    }
                    "initWithDecimal:" => {
                        let value = mem
                            .read_u64(a.args[2])
                            .map(f64::from_bits)
                            .unwrap_or(0.0);
                        g.decimals.insert(receiver, format_swift_decimal(value));
                        StubOutcome::Return(receiver)
                    }
                    "stringValue" => {
                        let text = g
                            .decimals
                            .get(&receiver)
                            .cloned()
                            .unwrap_or_else(|| "0".to_string());
                        let obj = g.objc.alloc_object("NSString");
                        g.strings.insert(obj, text);
                        StubOutcome::Return(obj)
                    }
                    "timeIntervalSince1970" => {
                        let ts = g
                            .dates
                            .get(&receiver)
                            .copied()
                            .unwrap_or_else(wineglass_host::unix_time_f64);
                        StubOutcome::ReturnFloat(ts.to_bits())
                    }
                    "secondsFromGMT" => {
                        let off = wineglass_host::local_time().utc_offset_secs as i64;
                        StubOutcome::Return(off as u64)
                    }
                    "abbreviation" => {
                        let name = wineglass_host::local_time().tz_name;
                        let obj = g.objc.alloc_object("NSString");
                        g.strings.insert(obj, name);
                        StubOutcome::Return(obj)
                    }
                    "setBatteryMonitoringEnabled:" => {
                        g.battery_monitoring_enabled = a.args[2] != 0;
                        StubOutcome::Return(0)
                    }
                    "batteryMonitoringEnabled" => {
                        StubOutcome::Return(g.battery_monitoring_enabled as u64)
                    }
                    "batteryLevel" => {
                        let lvl = wineglass_host::read_battery().level;
                        StubOutcome::ReturnFloat((lvl as f64).to_bits())
                    }
                    "batteryState" => {
                        let st_raw = wineglass_host::read_battery().state as i64;
                        StubOutcome::Return(st_raw as u64)
                    }
                    "scheme" | "host" | "path" | "query" | "absoluteString" => {
                        let raw = g.urls.get(&receiver).cloned().unwrap_or_default();
                        let val = if sel_name == "absoluteString" {
                            raw
                        } else if let Ok(p) = wineglass_host::net::ParsedUrl::parse(&raw) {
                            match sel_name.as_str() {
                                "scheme" => p.scheme,
                                "host" => p.host,
                                "path" => p.path,
                                _ => p.query,
                            }
                        } else {
                            String::new()
                        };
                        let obj = g.objc.alloc_object("NSString");
                        g.strings.insert(obj, val);
                        StubOutcome::Return(obj)
                    }
                    "setHTTPMethod:" => {
                        let m = g.resolve_string_arg(a.args[2], mem);
                        if let Some(r) = g.requests.get_mut(&receiver) {
                            r.method = m;
                        }
                        StubOutcome::Return(0)
                    }
                    "setValue:forHTTPHeaderField:" => {
                        let v = g.resolve_string_arg(a.args[2], mem);
                        let k = g.resolve_string_arg(a.args[3], mem);
                        if let Some(r) = g.requests.get_mut(&receiver) {
                            r.headers.push((k, v));
                        }
                        StubOutcome::Return(0)
                    }
                    "dataTaskWithURL:" | "dataTaskWithRequest:" => {
                        g.foundation_http.note("task.create", 0);
                        let req = if sel_name == "dataTaskWithURL:" {
                            let u = g.urls.get(&a.args[2]).cloned().unwrap_or_default();
                            wineglass_host::HttpRequest::get(u)
                        } else {
                            g.requests
                                .get(&a.args[2])
                                .cloned()
                                .unwrap_or_else(|| wineglass_host::HttpRequest::get(""))
                        };
                        let task = g.objc.alloc_object("NSURLSessionDataTask");
                        g.tasks.insert(task, (req, 0, 0, 0, false));
                        StubOutcome::Return(task)
                    }
                    "cancel" => {
                        if let Some(entry) = g.tasks.get_mut(&receiver) {
                            entry.4 = true;
                        }
                        StubOutcome::Return(0)
                    }
                    "resume" => foundation_http::resume(&st, g, receiver),
                    "response" => {
                        let id = g.tasks.get(&receiver).map(|t| t.1).unwrap_or(0);
                        StubOutcome::Return(id)
                    }
                    "data" => {
                        let id = g.tasks.get(&receiver).map(|t| t.2).unwrap_or(0);
                        StubOutcome::Return(id)
                    }
                    "error" => {
                        let id = g.tasks.get(&receiver).map(|t| t.3).unwrap_or(0);
                        StubOutcome::Return(id)
                    }
                    "statusCode" => {
                        let code = g.responses.get(&receiver).map(|r| r.0 as u64).unwrap_or(0);
                        StubOutcome::Return(code)
                    }
                    "code" => {
                        let c = g.errors.get(&receiver).map(|e| e.0 as u64).unwrap_or(0);
                        StubOutcome::Return(c)
                    }
                    "localizedDescription" => {
                        let msg = g
                            .errors
                            .get(&receiver)
                            .map(|e| e.1.clone())
                            .unwrap_or_default();
                        let obj = g.objc.alloc_object("NSString");
                        g.strings.insert(obj, msg);
                        StubOutcome::Return(obj)
                    }
                    "setTextAlignment:" => {
                        let align = match a.args[2] {
                            1 => TextAlign::Center,
                            2 => TextAlign::Right,
                            _ => TextAlign::Left,
                        };
                        if let Some(v) = g.ensure_view(receiver) {
                            v.align = align;
                        }
                        StubOutcome::Return(0)
                    }
                    "setTag:" => {
                        if let Some(v) = g.ensure_view(receiver) {
                            v.tag = a.args[2] as i64;
                        }
                        StubOutcome::Return(0)
                    }
                    "tag" => {
                        let t = g.views.get(&receiver).map(|v| v.tag).unwrap_or(0);
                        StubOutcome::Return(t as u64)
                    }
                    "setTitle:forState:" => {
                        let title = g.resolve_string_arg(a.args[2], mem);
                        if let Some(v) = g.ensure_view(receiver) {
                            v.text = title;
                        }
                        StubOutcome::Return(0)
                    }
                    "setTitleColor:forState:" => {
                        if let Some(&c) = g.colors.get(&a.args[2]) {
                            if let Some(v) = g.ensure_view(receiver) {
                                v.text_color = c;
                            }
                        }
                        StubOutcome::Return(0)
                    }
                    "addTarget:action:forControlEvents:" => {
                        let target = a.args[2];
                        let sel_id = a.args[3];
                        let sel_str = g.objc.selector_name(sel_id).unwrap_or("").to_string();
                        let imp = g
                            .objc
                            .object_class(target)
                            .and_then(|cls| g.objc.lookup_guest_imp(cls, &sel_str))
                            .unwrap_or(0);
                        if let Some(v) = g.ensure_view(receiver) {
                            v.target = target;
                            v.action_sel = sel_id;
                            v.action_imp = imp;
                        }
                        StubOutcome::Return(0)
                    }
                    "layer" => layer_geometry::backing_layer(&mut g, &st, a, mem),
                    "setDrawableProperties:" if g.layers.contains_key(&receiver) => {
                        g.eagl_layers.insert(receiver);
                        StubOutcome::Return(0)
                    }
                    "setCornerRadius:" => {
                        let r = f64::from_bits(a.fp[0]) as f32;
                        if let Some(&view_id) = g.layers.get(&receiver) {
                            if let Some(v) = g.views.get_mut(&view_id) {
                                v.corner_radius = r.max(0.0);
                            }
                        }
                        StubOutcome::Return(0)
                    }
                    "view" => {
                        if let Some(&vid) = g.vc_views.get(&receiver) {
                            return StubOutcome::Return(vid);
                        }
                        StubOutcome::Return(0)
                    }
                    "setView:" if g.views.contains_key(&a.args[2])=>{
                        g.vc_views.insert(receiver,a.args[2]);
                        StubOutcome::Return(0)
                    }
                    "setRootViewController:" => {
                        let vc = a.args[2];
                        g.root_view_controller = Some(vc);
                        if let Some(&vc_view) = g.vc_views.get(&vc) {
                            if let Some(win) = g.ensure_view(receiver) {
                                if !win.subviews.contains(&vc_view) {
                                    win.subviews.push(vc_view);
                                }
                            }
                        }
                        if storyboard::is_scene(&g,vc) {return if g.key_window==Some(receiver) {storyboard::root_loaded(&mut g,vc).unwrap_or(StubOutcome::Return(0))} else {StubOutcome::Return(0)};}
                        // Drive the root VC's guest viewDidLoad (UIKit loads
                        // the view when the VC becomes root).
                        let vc_class = g.objc.object_class(vc).map(|s| s.to_string());
                        let imp = vc_class
                            .as_deref()
                            .and_then(|c| g.objc.lookup_guest_imp(c, "viewDidLoad"));
                        if let Some(imp) = imp {
                            let sid = g.objc.intern_selector("viewDidLoad");
                            eprintln!(
                                "[wineglass:uikit] setRootViewController: driving guest viewDidLoad IMP 0x{imp:x} on 0x{vc:x}"
                            );
                            return StubOutcome::CallGuestWithArgs(
                                imp,
                                [vc, sid, 0, 0, 0, 0, 0, 0],
                            );
                        }
                        StubOutcome::Return(0)
                    }
                    // No recognizers attached yet. UIKit returns nil in this case.
                    "gestureRecognizers" if g.views.contains_key(&receiver) => StubOutcome::Return(0),
                    "makeKeyAndVisible" => {
                        g.key_window = Some(receiver);
                        if let Some(vc)=g.root_view_controller {if let Some(result)=storyboard::root_loaded(&mut g,vc){return result;}}
                        StubOutcome::Return(0)
                    }
                    "length" => {
                        let len = foundation_data::string_length(&g, a, mem)
                            .or_else(|| g.data_blobs.get(&receiver).map(|b| b.len()))
                            .unwrap_or(0);
                        StubOutcome::Return(len as u64)
                    }
                    _ => {
                        if g.auto_stub {
                            let class = format!("-{}",g.objc.object_class(receiver).unwrap_or("?"));
                            return g.missing_message(class, &sel_name, a.call_site);
                        }
                        let res = g.objc.dispatch(receiver, &sel_name, &a.args[2..]);
                        StubOutcome::Return(res)
                    }
                }
            }),
        );
    }

    // ---- Targeted Swift runtime / ARC / metadata stubs -------------------
    // Smallest subset required by Swift UIKit apps like StandardCalculator.
    for sym in [
        "swift_retain",
        "swift_retain_n",
        "swift_bridgeObjectRetain",
        "swift_getInitializedObjCClass",
        "objc_opt_self",
    ] {
        registry.register(
            sym,
            stub_handler(|a, _m, _o| StubOutcome::Return(a.args[0])),
        );
    }
    for sym in [
        "swift_release",
        "swift_release_n",
        "swift_bridgeObjectRelease",
        "swift_deallocObject",
        "swift_beginAccess",
        "swift_endAccess",
    ] {
        registry.register(sym, stub_handler(|_a, _m, _o| StubOutcome::Return(0)));
    }
    registry.register(
        "swift_once",
        stub_handler(|a, mem, _o| {
            // Minimal single-threaded dispatch_once semantics: if *token == 0,
            // mark done (-1) and tail-call the initializer function.
            let token_addr = a.args[0];
            let init_fn = a.args[1];
            let cur = mem.read_u64(token_addr).unwrap_or(0);
            if cur == 0 && init_fn != 0 {
                let _ = mem.write_u64(token_addr, u64::MAX);
                return StubOutcome::CallGuest(init_fn);
            }
            StubOutcome::Return(0)
        }),
    );

    // Swift `CommandLine.unsafeArgv` getter: the generated Swift entry
    // point calls this first and treats the return value as `char**`.
    // Materialize a one-element argv array ([ "app", NULL ]) in guest heap
    // scratch space and return its address.
    registry.register(
        "$ss11CommandLineO10unsafeArgvSpySpys4Int8VGSgGvgZ",
        stub_handler(|a, mem, _o| {
            const ARGV_ARRAY: u64 = wineglass_runtime::HEAP_BASE + 0x200;
            const ARGV0: u64 = wineglass_runtime::HEAP_BASE + 0x300;
            let _ = mem.write_bytes(ARGV0, b"app\0");
            let _ = mem.write_u64(ARGV_ARRAY, ARGV0);
            let _ = mem.write_u64(ARGV_ARRAY + 8, 0);
            eprintln!(
                "[wineglass:swift] CommandLine.unsafeArgv -> 0x{ARGV_ARRAY:x} ([\"app\", NULL]) call_site=0x{:x}",
                a.call_site
            );
            StubOutcome::Return(ARGV_ARRAY)
        }),
    );

    // Swift `CommandLine.argc` getter (called right after unsafeArgv by the
    // generated entry point).
    registry.register(
        "$ss11CommandLineO4argcs5Int32VvgZ",
        stub_handler(|a, _m, _o| {
            eprintln!(
                "[wineglass:swift] CommandLine.argc -> 1 call_site=0x{:x}",
                a.call_site
            );
            StubOutcome::Return(1)
        }),
    );

    // `swift_getObjCClassFromMetadata(metadata) -> Class`: read the ObjC
    // class name out of the guest class_ro (data field at +32, name at
    // class_ro+24) and return our registry handle for it.
    {
        let st = state.clone();
        registry.register(
            "swift_getObjCClassFromMetadata",
            stub_handler(move |a, mem, _o| {
                let metadata = a.args[0];
                let (name, ro) = guest_objc_class_name(mem, metadata);
                let super_raw = mem.read_u64(metadata + 8).unwrap_or(0);
                let mut super_name = guest_objc_class_name(mem, mask48(super_raw)).0;
                let guest_super = !super_name.is_empty();
                if super_name.is_empty() {
                    // Superclass field may hold a loader stub address for
                    // `_OBJC_CLASS_$_<Super>`; resolve via the import map.
                    if let Some(sym) = a.addr_names.get(&mask48(super_raw)) {
                        if let Some(n) = class_name_from_data_symbol(sym) {
                            super_name = n;
                        }
                    }
                }
                // Register this class's guest IMPs (parsed from its
                // class_ro method list) so lifecycle methods such as
                // viewDidLoad can be tail-called into guest code.
                let guest_methods = parse_guest_method_list(mem, ro);
                let mut g = st.lock().unwrap();
                if name.is_empty() {
                    let raw_data = mem.read_u64(metadata + 32).unwrap_or(0);
                    let raw_super = mem.read_u64(metadata + 8).unwrap_or(0);
                    let raw_name = if ro != 0 {
                        mem.read_u64(ro + 24).unwrap_or(0)
                    } else {
                        0
                    };
                    eprintln!(
                        "[wineglass:swift] swift_getObjCClassFromMetadata(0x{metadata:x}) -> nil (raw data=0x{raw_data:x} ro=0x{ro:x} name_ptr_raw=0x{raw_name:x} super_raw=0x{raw_super:x})"
                    );
                    return StubOutcome::Return(0);
                }
                let sup = if super_name.is_empty() || super_name == name {
                    "NSObject"
                } else {
                    // Register the superclass first so the chain resolves.
                    let sname = super_name.clone();
                    if !g.objc.has_class(&sname) {
                        let handle = g.objc.register_class(&sname, Some("NSObject"), Vec::new());
                        if guest_super {
                            g.provisional_class_ptrs.insert(handle, mask48(super_raw));
                        }
                    }
                    // Leak-free path: use the name string via a second lookup below.
                    ""
                };
                let handle = if sup.is_empty() {
                    // superclass already registered above under super_name
                    let sn = super_name.clone();
                    g.objc.register_class(&name, Some(&sn), Vec::new())
                } else {
                    g.objc.register_class(&name, Some(sup), Vec::new())
                };
                for (sel, imp) in &guest_methods {
                    let sid = g.objc.intern_selector(sel);
                    g.objc.add_method(handle, sid, *imp);
                }
                if !guest_methods.is_empty() {
                    eprintln!(
                        "[wineglass:swift] registered {} guest IMPs for {name:?}: {:?}",
                        guest_methods.len(),
                        guest_methods
                            .iter()
                            .map(|(s2, imp)| format!("{s2}@0x{imp:x}"))
                            .collect::<Vec<_>>()
                    );
                }
                g.class_metadata.insert(metadata, name.clone());
                g.last_class_name = Some(name.clone());
                if name.contains("AppDelegate") {
                    g.delegate_metadata = Some(metadata);
                    g.delegate_ro = Some(ro);
                }
                eprintln!(
                    "[wineglass:swift] swift_getObjCClassFromMetadata(0x{metadata:x}) -> {name:?} (super={super_name:?}) handle=0x{handle:x} call_site=0x{:x}",
                    a.call_site
                );
                let _ = (ro, super_name);
                StubOutcome::Return(handle)
            }),
        );
    }
    // `NSStringFromClass(Class) -> NSString*`
    {
        let st = state.clone();
        registry.register(
            "NSStringFromClass",
            stub_handler(move |a, mem, _o| {
                let mut g = st.lock().unwrap();
                let name = resolve_class_name_from_value(&g.objc, mem, &a.addr_names, a.args[0])
                    .unwrap_or_else(|| "<unknown>".to_string());
                let obj = g.objc.alloc_object("NSString");
                g.strings.insert(obj, name.clone());
                g.last_class_name = Some(name.clone());
                eprintln!(
                    "[wineglass:framework] NSStringFromClass(0x{:x}) -> {name:?} call_site=0x{:x}",
                    a.args[0], a.call_site
                );
                StubOutcome::Return(obj)
            }),
        );
    }
    // `String._unconditionallyBridgeFromObjectiveC(NSString) -> String`:
    // Produce a canonical small or immortal native UTF-8 Swift String pair.
    {
        let st = state.clone();
        registry.register(
            "$sSS10FoundationE36_unconditionallyBridgeFromObjectiveCySSSo8NSStringCSgFZ",
            stub_handler(move |a, mem, _o| {
                let mut g = st.lock().unwrap();
                let text = g
                    .strings
                    .get(&a.args[0])
                    .cloned()
                    .or_else(|| foundation_data::constant_cfstring(a, mem, a.args[0]))
                    .or_else(|| {
                        if a.args[0] == 0 {
                            Some(String::new())
                        } else {
                            None
                        }
                    });
                let Some(text) = text else {
                    eprintln!("[wineglass:swift] invalid NSString bridge receiver");
                    return StubOutcome::Exit(134);
                };
                eprintln!(
                    "[wineglass:swift] NSString bridge length={} call_site=0x{:x}",
                    text.len(),
                    a.call_site
                );
                let Some((x0, x1)) = g.swift_string_cache.encode(mem, &text) else {
                    return StubOutcome::Exit(134);
                };
                StubOutcome::Return2(x0, x1)
            }),
        );
    }

    // Swift `UIKit.UIApplicationMain(argc, argv, principal, delegate, ...)`:
    // records launch, registers the delegate's guest IMPs parsed from its
    // class_ro method list, allocates a guest-memory delegate instance,
    // and tail-calls `application:didFinishLaunchingWithOptions:` into
    // guest code when the delegate implements it (the usual programmatic
    // UIKit launch path). Returns 0 when there is no delegate IMP to call.
    {
        let st = state.clone();
        registry.register(
            "$s5UIKit17UIApplicationMainys5Int32VAD_SpySpys4Int8VGGSgSSSgAJtF",
            stub_handler(move |a, mem, _o| {
                let (delegate_name, ro, handle) = {
                    let mut g = st.lock().unwrap();
                    g.app_launched = true;
                    g.launched_with_args = a.args.to_vec();
                    g.log.push("UIApplicationMain(swift)".to_string());
                    let name = g.last_class_name.clone().unwrap_or_default();
                    let h = g
                        .objc
                        .class_handle(&name)
                        .unwrap_or(0);
                    (name, g.delegate_ro.unwrap_or(0), h)
                };
                eprintln!(
                    "[wineglass:framework] swift UIApplicationMain(argc={}, argv=0x{:x}, delegate={delegate_name:?}) ro=0x{ro:x}",
                    a.args[0], a.args[1]
                );
                if handle == 0 || ro == 0 {
                    eprintln!("[wineglass:framework] no delegate class/ro known; UIApplicationMain returns 0");
                    return StubOutcome::Return(0);
                }
                let methods = parse_guest_method_list(mem, ro);
                eprintln!(
                    "[wineglass:framework] delegate {delegate_name:?} guest methods: {:?}",
                    methods.iter().map(|(s, imp)| format!("{s}@0x{imp:x}")).collect::<Vec<_>>()
                );
                let (sel_id, app_id) = {
                    let mut g = st.lock().unwrap();
                    for (sel, imp) in &methods {
                        let sid = g.objc.intern_selector(sel);
                        g.objc.add_method(handle, sid, *imp);
                    }
                    let sid = g
                        .objc
                        .intern_selector("application:didFinishLaunchingWithOptions:");
                    let app = g.shared_uikit_application();
                    (sid, app)
                };
                let Some((_, imp)) = methods
                    .iter()
                    .find(|(s, _)| s == "application:didFinishLaunchingWithOptions:")
                else {
                    eprintln!("[wineglass:framework] delegate has no application:didFinishLaunchingWithOptions: IMP; UIApplicationMain returns 0");
                    return StubOutcome::Return(0);
                };
                let imp = *imp;
                // Delegate instance storage in guest heap scratch space.
                let self_ptr = wineglass_runtime::HEAP_BASE + 0x1000;
                let _ = mem.write_bytes(self_ptr, &vec![0u8; 512]);
                let entry = {
                    let mut g = st.lock().unwrap();
                    g.objc.alloc_object_at(self_ptr, &delegate_name);
                    g.uikit_launch_delegate_entry(mem, app_id, self_ptr, UIKitLaunchReturn::Bool, imp)
                };
                eprintln!(
                    "[wineglass:framework] calling guest IMP application:didFinishLaunchingWithOptions: at 0x{imp:x} self=0x{self_ptr:x} app=0x{app_id:x}"
                );
                StubOutcome::CallGuestWithArgs(
                    entry,
                    [self_ptr, sel_id, app_id, 0, 0, 0, 0, 0],
                )
            }),
        );
    }

    // `swift_getObjectType(obj) -> metadata`: dynamic (swift) type of an
    // object, resolved through our class registry + metadata map.
    {
        let st = state.clone();
        registry.register(
            "swift_getObjectType",
            stub_handler(move |a, _m, _o| {
                let g = st.lock().unwrap();
                let class = g.objc.object_class(a.args[0]).map(|s| s.to_string());
                let meta = class.as_deref().and_then(|c| {
                    g.class_metadata
                        .iter()
                        .find(|(_, n)| n.as_str() == c)
                        .map(|(addr, _)| *addr)
                });
                eprintln!(
                    "[wineglass:swift] swift_getObjectType(0x{:x}) class={class:?} -> 0x{:x} call_site=0x{:x}",
                    a.args[0],
                    meta.unwrap_or(0),
                    a.call_site
                );
                StubOutcome::Return(meta.unwrap_or(0))
            }),
        );
    }

    registry.register(
        "sysctlbyname",
        stub_handler(|a, mem, _| {
            let [name, oldp, oldlenp, newp, newlen, ..] = a.args;
            let err = |errno| StubOutcome::ReturnWithErrno {
                value: u64::MAX,
                errno,
            };
            if newp != 0 || newlen != 0 {
                return err(1);
            }
            let Ok(name) = mem.read_cstring(name, 256) else {
                return err(14);
            };
            let bytes: &[u8] = match name.as_str() {
                "hw.machine" => b"iPhone12,1\0",
                "kern.ostype" => b"Darwin\0",
                "kern.osrelease" => b"22.0.0\0",
                _ => return err(2),
            };
            if oldlenp == 0 {
                return err(14);
            }
            if oldp == 0 {
                return if mem.write_u64(oldlenp, bytes.len() as u64).is_ok() {
                    StubOutcome::Return(0)
                } else {
                    err(14)
                };
            }
            let Ok(size) = mem.read_u64(oldlenp) else {
                return err(14);
            };
            let n = size.min(bytes.len() as u64) as usize;
            if mem.write_bytes(oldp, &bytes[..n]).is_err()
                || mem.write_u64(oldlenp, n as u64).is_err()
            {
                return err(14);
            }
            if n != bytes.len() {
                err(12)
            } else {
                StubOutcome::Return(0)
            }
        }),
    );
    registry.register(
        "uname",
        stub_handler(|a, mem, _| {
            let mut info = [0u8; 256 * 5];
            for (slot, text) in
                info.chunks_mut(256)
                    .zip(["Darwin", "localhost", "22.0.0", "Darwin", "iPhone12,1"])
            {
                slot[..text.len()].copy_from_slice(text.as_bytes());
            }
            StubOutcome::Return(if mem.write_bytes(a.args[0], &info).is_ok() {
                0
            } else {
                u64::MAX
            })
        }),
    );
    for op in [
        "acos", "asin", "atan", "atan2", "cosh", "sinh", "tan", "tanh",
    ] {
        registry.register(
            op,
            stub_handler(move |a, _, _| {
                let x = f64::from_bits(a.fp[0]);
                let result = match op {
                    "acos" => x.acos(),
                    "asin" => x.asin(),
                    "atan" => x.atan(),
                    "atan2" => x.atan2(f64::from_bits(a.fp[1])),
                    "cosh" => x.cosh(),
                    "sinh" => x.sinh(),
                    "tan" => x.tan(),
                    _ => x.tanh(),
                };
                StubOutcome::ReturnFloat(result.to_bits())
            }),
        );
    }
    dispatch_main::install(registry, &state);
    // Block form of dispatch_once. The invoke function takes the block itself.
    registry.register(
        "dispatch_once",
        stub_handler(|a, mem, _| {
            let [token, block, ..] = a.args;
            if mem.read_u64(token).ok() == Some(0) {
                if let Ok(imp) = mem.read_u64(block.wrapping_add(16)) {
                    if imp != 0 && mem.write_u64(token, u64::MAX).is_ok() {
                        return StubOutcome::CallGuestWithArgs(imp, [block, 0, 0, 0, 0, 0, 0, 0]);
                    }
                }
            }
            StubOutcome::Return(0)
        }),
    );
    // libdispatch `dispatch_once_f(pred, context, fn)`: run fn(context)
    // Darwin libc++ __call_once uses the same argument order and done token.
    for once in ["dispatch_once_f", "__ZNSt3__111__call_onceERVmPvPFvS2_E"] {
        registry.register(
        once,
        stub_handler(|a, mem, _o| {
            let (pred, ctx, f) = (a.args[0], a.args[1], a.args[2]);
            let cur = mem.read_u64(pred).unwrap_or(1);
            if cur == 0 && f != 0 {
                let _ = mem.write_u64(pred, u64::MAX);
                eprintln!(
                    "[wineglass:dispatch] dispatch_once_f -> call 0x{f:x} ctx=0x{ctx:x} call_site=0x{:x}",
                    a.call_site
                );
                return StubOutcome::CallGuestWithArgs(f, [ctx, 0, 0, 0, 0, 0, 0, 0]);
            }
            StubOutcome::Return(0)
        }),
    );
    }
    // `__availability_version_check(platform, major, ...) -> bool`:
    // report the host as new enough (modern API path).
    let mut availability_trace = availability_trace::Trace::from_env();
    registry.register(
        "_availability_version_check",
        stub_handler(move |a, _m, _o| {
            if let Some(calls) = availability_trace.sample(a.call_site, a.args[0]) {
                eprintln!(
                    "[wineglass:framework] __availability_version_check(platform={}) -> true call_site=0x{:x} calls={calls}",
                    a.args[0], a.call_site
                );
            }
            StubOutcome::Return(1)
        }),
    );

    // `String._bridgeToObjectiveC() -> NSString`: decode a Swift String
    // (small-string inline in x0/x1, or heap buffer+count) into an
    // NSString object. Also accepts an existing NSString object id.
    {
        let st = state.clone();
        registry.register(
            "$sSS10FoundationE19_bridgeToObjectiveCSo8NSStringCyF",
            stub_handler(move |a, mem, _o| {
                let (x0, x1) = (a.args[0], a.args[1]);
                let existing = {
                    let g = st.lock().unwrap();
                    g.strings.get(&x0).cloned()
                };
                let text = existing.unwrap_or_else(|| decode_swift_string_pair(x0, x1, mem));
                let mut g = st.lock().unwrap();
                let obj = g.objc.alloc_object("NSString");
                g.strings.insert(obj, text.clone());
                eprintln!(
                    "[wineglass:swift] String._bridgeToObjectiveC -> {text:?} call_site=0x{:x}",
                    a.call_site
                );
                StubOutcome::Return(obj)
            }),
        );
    }

    // Length-delimited type lookup for explicitly supported Swift ABI layouts.
    let mut weak_optional = swift_weak_optional::MetadataCache::default();
    let mut optional_any = swift_optional_any::MetadataCache::default();
    let weak_lock = swift_weak_optional::LockMetadataCache::default();
    registry.register(
        "swift_getTypeByMangledNameInContext",
        stub_handler(move |a, mem, _| {
            let name = usize::try_from(a.args[1]).ok()
                .filter(|&len| len <= 512)
                .and_then(|len| mem.read_bytes(a.args[0], len).ok());
            if name.as_deref() == Some(b"ypSg") {
                return optional_any.lookup(a, mem);
            }
            if let Some(result) = weak_lock.lookup(a, mem, name.as_deref().unwrap_or(&[])) {
                return result;
            }
            if let Some(result) = swift_weak_optional::lookup_container(mem, a.args[0], name.as_deref().unwrap_or(&[])) {
                return result;
            }
            if let Some(result) = weak_optional.lookup(mem, a.args[0], name.as_deref().unwrap_or(&[])) {
                return result;
            }
            eprintln!("[wineglass:swift] unsupported length-delimited type lookup len={} call_site=0x{:x}", a.args[1], a.call_site);
            if std::env::var_os("WINEGLASS_TRACE_IMPORTS").is_some() {
                eprintln!("[wineglass:swift] unresolved mangled type addr=0x{:x} bytes={:02x?}", a.args[0], name.as_deref().unwrap_or(&[]));
            }
            StubOutcome::Return(0)
        }),
    );
    // `swift_getTypeByMangledNameInContext2(name, context) -> metadata`:
    // return the known guest metadata for a matching class name, else a
    // stable per-name scratch slot (identity semantics for cast checks).
    {
        let st = state.clone();
        registry.register(
            "swift_getTypeByMangledNameInContext2",
            stub_handler(move |a, mem, _o| {
                let name = mem.read_cstring(a.args[0], 512).unwrap_or_default();
                let g = st.lock().unwrap();
                let known = g
                    .class_metadata
                    .iter()
                    .find(|(_, n)| name.contains(n.as_str()) || n.contains(&name))
                    .map(|(addr, _)| *addr);
                let meta = if let Some(m) = known {
                    m
                } else {
                    // FNV-1a hash to a 16-byte scratch slot in guest heap.
                    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
                    for b in name.as_bytes() {
                        h ^= *b as u64;
                        h = h.wrapping_mul(0x0000_0100_0000_01b3);
                    }
                    let meta = wineglass_runtime::HEAP_BASE + 0x3000 + (h % 256) * 16;
                    let vwt = wineglass_runtime::HEAP_BASE + 0x10000 + (h % 256) * 0x80;
                    install_trivial_swift_witnesses(mem, vwt);
                    let _ = mem.write_u64(meta.wrapping_sub(8), vwt);
                    meta
                };
                eprintln!(
                    "[wineglass:swift] swift_getTypeByMangledNameInContext2({name:?}) -> 0x{meta:x} call_site=0x{:x}",
                    a.call_site
                );
                StubOutcome::Return(meta)
            }),
        );
    }

    // `swift_allocObject(metadata, size, alignMask) -> object`: allocate
    // guest-heap storage, stamp the metadata pointer at offset 0 (Swift
    // object header), and register the instance's class when known.
    {
        let st = state.clone();
        registry.register(
            "swift_allocObject",
            stub_handler(move |a, mem, _o| {
                let (metadata, size) = (a.args[0], a.args[1]);
                let mut g = st.lock().unwrap();
                if g.guest_instance_bump == 0 {
                    g.guest_instance_bump = wineglass_runtime::HEAP_BASE + 0x2000;
                }
                let alloc_size = ((size.max(16).min(0x100000)) + 15) & !15u64;
                let addr = g.guest_instance_bump;
                g.guest_instance_bump += alloc_size;
                let _ = mem.write_bytes(addr, &vec![0u8; alloc_size as usize]);
                let _ = mem.write_u64(addr, metadata);
                if let Some(name) = g.class_metadata.get(&metadata).cloned() {
                    g.objc.alloc_object_at(addr, &name);
                }
                eprintln!(
                    "[wineglass:swift] swift_allocObject(metadata=0x{metadata:x}, size={size}) -> 0x{addr:x} call_site=0x{:x}",
                    a.call_site
                );
                StubOutcome::Return(addr)
            }),
        );
    }

    // `swift_getObjCClassMetadata(Class) -> metadata`: inverse of
    // swift_getObjCClassFromMetadata; known guest metadata when available,
    // else a stable per-name scratch slot.
    {
        let st = state.clone();
        registry.register(
            "swift_getObjCClassMetadata",
            stub_handler(move |a, mem, _o| {
                let g = st.lock().unwrap();
                let name = resolve_class_name_from_value(&g.objc, mem, &a.addr_names, a.args[0]);
                let meta = name.as_deref().and_then(|n| {
                    g.class_metadata
                        .iter()
                        .find(|(_, cn)| cn.as_str() == n)
                        .map(|(addr, _)| *addr)
                });
                let meta = meta.unwrap_or_else(|| {
                    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
                    for b in name.as_deref().unwrap_or("").as_bytes() {
                        h ^= *b as u64;
                        h = h.wrapping_mul(0x0000_0100_0000_01b3);
                    }
                    let meta = wineglass_runtime::HEAP_BASE + 0x3000 + (h % 256) * 16;
                    let vwt = wineglass_runtime::HEAP_BASE + 0x10000 + (h % 256) * 0x80;
                    install_trivial_swift_witnesses(mem, vwt);
                    let _ = mem.write_u64(meta.wrapping_sub(8), vwt);
                    meta
                });
                eprintln!(
                    "[wineglass:swift] swift_getObjCClassMetadata(0x{:x}) class={name:?} -> 0x{meta:x} call_site=0x{:x}",
                    a.args[0], a.call_site
                );
                StubOutcome::Return(meta)
            }),
        );
    }

    // `Array._bridgeToObjectiveC() -> NSArray`: snapshot element object
    // ids from the Swift array storage (struct {buffer, count}; elements
    // past the 16-byte storage header) into our NSArray registry.
    {
        let st = state.clone();
        registry.register(
            "$sSa10FoundationE19_bridgeToObjectiveCSo7NSArrayCyF",
            stub_handler(move |a, mem, _o| {
                // Storage box layout: [metadata, refcount, count, _, elemsâ€¦]
                let mut elems = Vec::new();
                let buf = mem.read_u64(a.args[0]).unwrap_or(0);
                let cnt = mem.read_u64(a.args[0] + 16).unwrap_or(0);
                if (1..=10000).contains(&cnt) {
                    for i in 0..cnt {
                        if let Ok(v) = mem.read_u64(a.args[0] + 32 + i * 8) {
                            if v != 0 {
                                elems.push(v);
                            }
                        }
                    }
                }
                let dbg: Vec<u64> = (0..6)
                    .map(|i| mem.read_u64(a.args[0] + i * 8).unwrap_or(0))
                    .collect();
                eprintln!(
                    "[wineglass:swift] Array._bridgeToObjectiveC x0=0x{:x} qwords={dbg:x?}",
                    a.args[0]
                );
                let mut g = st.lock().unwrap();
                let obj = g.objc.alloc_object("NSArray");
                g.arrays.insert(obj, elems.clone());
                eprintln!(
                    "[wineglass:swift] Array._bridgeToObjectiveC -> NSArray 0x{obj:x} ({} elements, buf=0x{buf:x} cnt={cnt}) call_site=0x{:x}",
                    elems.len(),
                    a.call_site
                );
                StubOutcome::Return(obj)
            }),
        );
    }

    // `swift_arrayDestroy(buffer)`: releasing a bridged Swift array's
    // storage; elements are host-side objects, nothing to release here.
    registry.register(
        "swift_arrayDestroy",
        stub_handler(|a, _m, _o| {
            eprintln!(
                "[wineglass:swift] swift_arrayDestroy(0x{:x}) call_site=0x{:x}",
                a.args[0], a.call_site
            );
            StubOutcome::Return(0)
        }),
    );

    // `swift_initStackObject(metadata, size, align) -> object`: like
    // swift_allocObject but for compiler stack-allocated instances;
    // allocate in guest heap scratch with metadata header stamped.
    {
        let st = state.clone();
        registry.register(
            "swift_initStackObject",
            stub_handler(move |a, mem, _o| {
                // Signature: (metadata, buffer) -> buffer. Initializes the
                // caller-provided stack buffer as a Swift object.
                let (metadata, buffer) = (a.args[0], a.args[1]);
                let _ = mem.write_u64(buffer, metadata);
                let mut g = st.lock().unwrap();
                if let Some(name) = g.class_metadata.get(&metadata).cloned() {
                    g.objc.alloc_object_at(buffer, &name);
                }
                eprintln!(
                    "[wineglass:swift] swift_initStackObject(metadata=0x{metadata:x}, buffer=0x{buffer:x}) call_site=0x{:x}",
                    a.call_site
                );
                StubOutcome::Return(buffer)
            }),
        );
    }

    // `swift_initStaticObject(metadata, size, align)`: stable singleton
    // storage per metadata (Swift static/instance-once objects).
    {
        let st = state.clone();
        registry.register(
            "swift_initStaticObject",
            stub_handler(move |a, mem, _o| {
                // Signature: (metadata, storage) -> storage. Initializes
                // the static storage variable in place (stamps metadata
                // word on first use) and returns its address.
                let (metadata, storage) = (a.args[0], a.args[1]);
                let first = mem.read_u64(storage).unwrap_or(0);
                if first == 0 {
                    let _ = mem.write_u64(storage, metadata);
                }
                let mut g = st.lock().unwrap();
                if let Some(name) = g.class_metadata.get(&metadata).cloned() {
                    g.objc.alloc_object_at(storage, &name);
                }
                eprintln!(
                    "[wineglass:swift] swift_initStaticObject(metadata=0x{metadata:x}, storage=0x{storage:x}) call_site=0x{:x}",
                    a.call_site
                );
                StubOutcome::Return(storage)
            }),
        );
    }

    // Swift unknown-object weak references: weak semantics are not
    // modelled (objects are host/guest-scratch managed), so init/destroy
    // are no-ops and load-strong reads the referenced object pointer.
    registry.register(
        "swift_unknownObjectWeakInit",
        stub_handler(|a, mem, _o| {
            let _ = mem.write_u64(a.args[0], a.args[1]);
            let _ = mem.write_u64(a.args[0] + 8, 0);
            StubOutcome::Return(0)
        }),
    );
    registry.register(
        "swift_unknownObjectWeakDestroy",
        stub_handler(|a, _m, _o| {
            eprintln!(
                "[wineglass:swift] swift_unknownObjectWeakDestroy(0x{:x}) call_site=0x{:x}",
                a.args[0], a.call_site
            );
            StubOutcome::Return(0)
        }),
    );
    registry.register(
        "swift_unknownObjectWeakLoadStrong",
        stub_handler(|a, mem, _o| {
            let v = mem.read_u64(a.args[0]).unwrap_or(a.args[0]);
            eprintln!(
                "[wineglass:swift] swift_unknownObjectWeakLoadStrong(0x{:x}) -> 0x{v:x} call_site=0x{:x}",
                a.args[0], a.call_site
            );
            StubOutcome::Return(v)
        }),
    );

    // Swift `UIAction.init(title:subtitle:image:selectedImage:identifier:
    // discoverabilityTitle:attributes:state:handler:)`: the handler block
    // arrives on the guest stack at [sp] (invoke fn at +24, captures after).
    // Copy the block literal to guest heap scratch (the stack copy dies
    // with the configure call) and register it like the ObjC factory.
    {
        let st = state.clone();
        registry.register(
            "$sSo8UIActionC5UIKitE5title8subtitle5image13selectedImage10identifier20discoverabilityTitle10attributes5state7handlerABSS_SSSgSo7UIImageCSgAPSo0A10IdentifieraSgAMSo23UIMenuElementAttributesVSo0pQ5StateVyABctcfC",
            stub_handler(move |a, mem, _o| {
                let block_ptr = a.sp;
                let invoke = mem.read_u64(block_ptr + 24).unwrap_or(0);
                let capture_ctx = mem.read_u64(block_ptr + 0x20).unwrap_or(0);
                let mut g = st.lock().unwrap();
                if g.guest_instance_bump == 0 {
                    g.guest_instance_bump = wineglass_runtime::HEAP_BASE + 0x2000;
                }
                let heap_block = g.guest_instance_bump;
                g.guest_instance_bump += 64;
                if let Ok(bytes) = mem.read_bytes(block_ptr, 64) {
                    let _ = mem.write_bytes(heap_block, &bytes);
                }
                let obj = g.objc.alloc_object("UIAction");
                g.ui_actions.insert(obj, heap_block);
                g.ui_action_invokes.insert(obj, invoke);
                g.ui_action_contexts.insert(obj, capture_ctx);
                eprintln!(
                    "[wineglass:framework] swift UIAction.init -> 0x{obj:x} block=0x{heap_block:x} invoke=0x{invoke:x} call_site=0x{:x}",
                    a.call_site
                );
                StubOutcome::Return(obj)
            }),
        );
    }

    // Inline numeric strings use UTF-8 byte offsets in the high bits of String.Index.
    registry.register(
        "$sSS5index6beforeSS5IndexVAD_tF",
        stub_handler(|a, mem, _| {
            let text = decode_swift_string_pair(a.args[1], a.args[2], mem);
            let prefix = text.get(..(a.args[0] >> 16) as usize).unwrap_or_default();
            let pos = prefix.char_indices().next_back().map_or(0, |(i, _)| i);
            StubOutcome::Return((pos as u64) << 16 | 7)
        }),
    );
    registry.register(
        "$sSS6remove2atSJSS5IndexV_tF",
        stub_handler(|a, mem, _| {
            let addr = a.all_regs[20];
            let mut text = decode_swift_string_pair(
                mem.read_u64(addr).unwrap_or(0),
                mem.read_u64(addr + 8).unwrap_or(0),
                mem,
            );
            let pos = (a.args[0] >> 16) as usize;
            if pos >= text.len() || !text.is_char_boundary(pos) {
                return StubOutcome::Return2(0, 0);
            }
            let removed = text.remove(pos);
            if let Some((lo, hi)) = encode_swift_small_string(&text) {
                let _ = mem.write_u64(addr, lo);
                let _ = mem.write_u64(addr + 8, hi);
            }
            let (lo, hi) = encode_swift_small_string(&removed.to_string()).unwrap();
            StubOutcome::Return2(lo, hi)
        }),
    );
    registry.register(
        "$sSy10FoundationE8containsySbqd__SyRd__lF",
        stub_handler(|a, mem, _| {
            // Generic StringProtocol arguments are passed indirectly.
            let read = |addr: u64| {
                decode_swift_string_pair(
                    mem.read_u64(addr).unwrap_or(0),
                    mem.read_u64(addr + 8).unwrap_or(0),
                    mem,
                )
            };
            StubOutcome::Return(read(a.all_regs[20]).contains(&read(a.args[0])) as u64)
        }),
    );
    // `String.hasPrefix(_:) -> Bool`
    {
        let st = state.clone();
        registry.register(
            "$sSS9hasPrefixySbSSF",
            stub_handler(move |a, mem, _o| {
                let self_text = {
                    let g = st.lock().unwrap();
                    g.strings
                        .get(&a.args[0])
                        .cloned()
                        .unwrap_or_else(|| decode_swift_string_pair(a.args[0], a.args[1], mem))
                };
                let prefix = decode_swift_string_pair(a.args[2], a.args[3], mem);
                let result = self_text.starts_with(&prefix);
                eprintln!(
                    "[wineglass:swift] String.hasPrefix({self_text:?}, {prefix:?}) -> {result} call_site=0x{:x}",
                    a.call_site
                );
                StubOutcome::Return(result as u64)
            }),
        );
    }

    // `String.index(_:offsetBy:limitedBy:) -> Index?`: returns the
    // (possibly unchanged) index in x0 with Optional tag 0 (present) in x1.
    // Exact encoded-index arithmetic for dropFirst-style slicing is
    // approximated as identity for now (see docs); execution continues.
    registry.register(
        "$sSS5index_8offsetBy07limitedC0SS5IndexVSgAE_SiAEtF",
        stub_handler(|a, _m, _o| {
            eprintln!(
                "[wineglass:swift] String.index(offsetBy:limitedBy:) args={:x?} -> present(args[2]) call_site=0x{:x}",
                &a.args[..5],
                a.call_site
            );
            StubOutcome::Return2(a.args[2], 0)
        }),
    );

    // `String.subscript(range) -> Substring`: slice by encoded-index
    // offsets (index >> 16), return heap buffer+count pair.
    {
        let st = state.clone();
        registry.register(
            "$sSSySsSnySS5IndexVGcig",
            stub_handler(move |a, mem, _o| {
                let self_text = {
                    let g = st.lock().unwrap();
                    g.strings
                        .get(&a.args[0])
                        .cloned()
                        .unwrap_or_else(|| decode_swift_string_pair(a.args[0], a.args[1], mem))
                };
                let lo = ((a.args[2] >> 16) as usize).min(self_text.len());
                let hi = ((a.args[3] >> 16) as usize).min(self_text.len());
                let (lo, hi) = if lo <= hi { (lo, hi) } else { (hi, lo) };
                let sliced = &self_text[lo..hi];
                let mut g = st.lock().unwrap();
                if g.guest_instance_bump == 0 {
                    g.guest_instance_bump = wineglass_runtime::HEAP_BASE + 0x2000;
                }
                let dst = g.guest_instance_bump;
                let alloc_size = (((sliced.len() as u64).max(16)) + 15) & !15u64;
                g.guest_instance_bump += alloc_size;
                let _ = mem.write_bytes(dst, sliced.as_bytes());
                eprintln!(
                    "[wineglass:swift] String.subscript({self_text:?}[{lo}..{hi}]) -> {sliced:?} call_site=0x{:x}",
                    a.call_site
                );
                StubOutcome::Return2(dst, sliced.len() as u64)
            }),
        );
    }

    // Resolve only actual static guest witness tables or the exact opaque
    // StringProtocol identity consumed by the native bridge.
    registry.register(
        "swift_getWitnessTable",
        stub_handler(|a, mem, _| swift_witness::lookup(a, mem)),
    );

    {
        let st = state.clone();
        registry.register(
            "$sSS6appendyySSF",
            stub_handler(move |a, mem, _o| {
                if append_to_swift_string(a.all_regs[20], a.args[0], a.args[1], &st, mem) {
                    StubOutcome::Return(0)
                } else {
                    StubOutcome::Exit(134)
                }
            }),
        );
    }
    {
        let st = state.clone();
        registry.register(
            "$sSJ5write2toyxz_ts16TextOutputStreamRzlF",
            stub_handler(move |a, mem, _o| {
                if append_to_swift_string(a.all_regs[20], a.args[1], a.args[2], &st, mem) {
                    StubOutcome::Return(0)
                } else {
                    StubOutcome::Exit(134)
                }
            }),
        );
    }

    // `String.append(contentsOf:)`: self is an indirect String struct
    // pointer (x0); contents arrive as a String pair on the stack at
    // sp+0x18 in this specialization. Append and write the result String
    // struct (heap ptr + len) back to both candidate slots.
    {
        let st = state.clone();
        registry.register(
            "$sSS6append10contentsOfyx_tSTRzSJ7ElementRtzlF",
            stub_handler(move |a, mem, _o| {
                let self_pair = (
                    mem.read_u64(a.args[0]).unwrap_or(0),
                    mem.read_u64(a.args[0] + 8).unwrap_or(0),
                );
                let contents_pair = (
                    mem.read_u64(a.sp + 0x18).unwrap_or(0),
                    mem.read_u64(a.sp + 0x20).unwrap_or(0),
                );
                let self_text = decode_swift_string_pair(self_pair.0, self_pair.1, mem);
                let contents = decode_swift_string_pair(contents_pair.0, contents_pair.1, mem);
                let result = format!("{self_text}{contents}");
                let mut g = st.lock().unwrap();
                if g.guest_instance_bump == 0 {
                    g.guest_instance_bump = wineglass_runtime::HEAP_BASE + 0x2000;
                }
                let dst = g.guest_instance_bump;
                let alloc_size = (((result.len() as u64).max(16)) + 15) & !15u64;
                g.guest_instance_bump += alloc_size;
                let _ = mem.write_bytes(dst, result.as_bytes());
                for slot in [a.args[0], a.sp + 0x28] {
                    let _ = mem.write_u64(slot, dst);
                    let _ = mem.write_u64(slot + 8, result.len() as u64);
                }
                eprintln!(
                    "[wineglass:swift] String.append(contentsOf:) -> {result:?} call_site=0x{:x}",
                    a.call_site
                );
                StubOutcome::Return(0)
            }),
        );
    }

    registry.register(
        "___chkstk_darwin",
        // Darwin stack probes preserve the incoming argument registers.
        stub_handler(|a, _m, _o| StubOutcome::Return(a.args[0])),
    );

    registry.register(
        "$s10Foundation6LocaleVMa",
        stub_handler(|_a, mem, _o| StubOutcome::Return(install_locale_metadata(mem))),
    );
    {
        let st = state.clone();
        registry.register(
            "$sSo9NSDecimala10FoundationE6string6localeABSgSSh_AC6LocaleVSghtcfC",
            stub_handler(move |a, mem, _o| {
                let text = {
                    let g = st.lock().unwrap();
                    g.strings
                        .get(&a.args[0])
                        .cloned()
                        .unwrap_or_else(|| decode_swift_string_pair(a.args[0], a.args[1], mem))
                };
                match text.parse::<f64>() {
                    Ok(value) if value.is_finite() => StubOutcome::Return3(value.to_bits(), 0, 0),
                    _ => StubOutcome::Return3(0, 0, 1u64 << 32),
                }
            }),
        );
    }
    registry.register(
        "$sSo9NSDecimala10FoundationE14integerLiteralABSi_tcfC",
        stub_handler(|a, _mem, _o| {
            StubOutcome::Return3(((a.args[0] as i64) as f64).to_bits(), 0, 0)
        }),
    );
    for (name, op) in [
        ("$sSo9NSDecimala10FoundationE1doiyA2B_ABtFZ", '/'),
        ("$sSo9NSDecimala10FoundationE1moiyA2B_ABtFZ", '*'),
        ("$sSo9NSDecimala10FoundationE1poiyA2B_ABtFZ", '+'),
        ("$sSo9NSDecimala10FoundationE1soiyA2B_ABtFZ", '-'),
    ] {
        registry.register(
            name,
            stub_handler(move |a, _mem, _o| {
                let lhs = f64::from_bits(a.args[0]);
                let rhs = f64::from_bits(a.args[3]);
                let value = match op {
                    '/' => lhs / rhs,
                    '*' => lhs * rhs,
                    '+' => lhs + rhs,
                    _ => lhs - rhs,
                };
                StubOutcome::Return3(value.to_bits(), 0, 0)
            }),
        );
    }
    registry.register(
        "$sSo9NSDecimala10FoundationE2eeoiySbAB_ABtFZ",
        stub_handler(|a, _mem, _o| StubOutcome::Return((a.args[0] == a.args[3]) as u64)),
    );

    {
        let st = state.clone();
        registry.register(
            "$ss27_stringCompareWithSmolCheck__9expectingSbs11_StringGutsV_ADs01_G16ComparisonResultOtF",
            stub_handler(move |a, mem, _o| {
                let lhs = { let g = st.lock().unwrap(); g.strings.get(&a.args[0]).cloned().unwrap_or_else(|| decode_swift_string_pair(a.args[0], a.args[1], mem)) };
                let rhs = decode_swift_string_pair(a.args[2], a.args[3], mem);
                let cmp = lhs.cmp(&rhs);
                let result = matches!((a.args[4], cmp), (0, std::cmp::Ordering::Equal) | (1, std::cmp::Ordering::Less) | (2, std::cmp::Ordering::Greater));
                StubOutcome::Return(result as u64)
            }),
        );
    }
    {
        let st = state.clone();
        registry.register(
            "$sSS5countSivg",
            stub_handler(move |a, mem, _o| {
                let text = {
                    let g = st.lock().unwrap();
                    g.strings
                        .get(&a.args[0])
                        .cloned()
                        .unwrap_or_else(|| decode_swift_string_pair(a.args[0], a.args[1], mem))
                };
                StubOutcome::Return(text.chars().count() as u64)
            }),
        );
    }

    // ---- stack canary symbols (clang -fstack-protector) ------------------
    registry.register(
        "___stack_chk_guard",
        stub_handler(|_a, _m, _o| StubOutcome::Return(0)),
    );
    registry.register(
        "__stack_chk_guard",
        stub_handler(|_a, _m, _o| StubOutcome::Return(0)),
    );
    registry.register(
        "___stack_chk_fail",
        stub_handler(|a, _m, _o| {
            eprintln!(
                "[wineglass:framework] __stack_chk_fail reached call_site=0x{:x}",
                a.call_site
            );
            StubOutcome::Exit(134)
        }),
    );
    registry.register(
        "__stack_chk_fail",
        stub_handler(|a, _m, _o| {
            eprintln!(
                "[wineglass:framework] __stack_chk_fail reached call_site=0x{:x}",
                a.call_site
            );
            StubOutcome::Exit(134)
        }),
    );
    // Install opt-in native ARC after legacy retain and release handlers.
    swift_objc_metadata::install(registry, state.clone());
    swift_any_hashable::install(registry);
    swift_arc::install(registry);
    swift_dictionary_storage::install(registry, state.clone());
    swift_subscriber_set::install(registry);
    swift_contiguous_array::install(registry, &state);
    swift_managed_buffer::install(registry);
    dispatch_swift::install(registry, &state);
    objc_protocols::install(registry, state.clone());
}

/// Mask a possibly chained-encoded guest pointer to its vmaddr.
fn mask48(v: u64) -> u64 {
    v & 0x0000_FFFF_FFFF_FFFF
}

/// Parse a guest class_ro method list into (selector name, IMP addr) pairs.
/// Handles both absolute (24-byte) and relative-pointer (12-byte stride
/// fields are 32-bit relays in entsize-sized entries) method_t layouts by
/// validating the decoded selector string.
fn parse_guest_method_list(mem: &GuestMemory, ro: u64) -> Vec<(String, u64)> {
    let mut out = Vec::new();
    let Ok(bm_raw) = mem.read_u64(ro + 32) else {
        return out;
    };
    let bm = mask48(bm_raw) & !3u64;
    if bm == 0 {
        return out;
    }
    let Ok(hdr) = mem.read_bytes(bm, 8) else {
        return out;
    };
    let entsize_and_flags = u32::from_le_bytes(hdr[0..4].try_into().unwrap());
    let count = u32::from_le_bytes(hdr[4..8].try_into().unwrap()) as usize;
    let entsize = (entsize_and_flags & 0xFFFF) as u64;
    if std::env::var_os("WINEGLASS_MESSAGES").is_some() {
        eprintln!(
            "[wineglass:framework] parse_guest_method_list ro=0x{ro:x} bm=0x{bm:x} entsize_and_flags=0x{entsize_and_flags:x} entsize={entsize} count={count}"
        );
    }
    if count == 0 || count > 10000 || !(12..=24).contains(&entsize) {
        eprintln!(
            "[wineglass:framework] method list at 0x{bm:x}: suspicious entsize={entsize} count={count}, skipping"
        );
        return out;
    }
    let read_rel_or_abs = |field_addr: u64, mem: &GuestMemory| -> u64 {
        if entsize_and_flags & 0x80000000 == 0 {
            return mem.read_u64(field_addr).map(mask48).unwrap_or(0);
        }
        // Relative method list entries use signed field-relative offsets.
        if let Ok(b) = mem.read_bytes(field_addr, 4) {
            let rel = i32::from_le_bytes(b.try_into().unwrap()) as i64;
            let target = field_addr.wrapping_add(rel as u64);
            if target != 0 {
                return target;
            }
        }
        mem.read_u64(field_addr).map(mask48).unwrap_or(0)
    };
    for i in 0..count {
        let entry = bm + 8 + (i as u64) * entsize;
        let name_ptr = read_rel_or_abs(entry, mem);
        // A selref pointer can itself look like a short ASCII string.
        // Small-method flags determine whether to dereference its slot.
        let selector = if entsize_and_flags & 0xc000_0000 == 0x8000_0000 {
            mem.read_u64(name_ptr).map(mask48).unwrap_or(0)
        } else {
            name_ptr
        };
        let sel = mem.read_cstring(selector, 256).unwrap_or_default();
        if sel.is_empty() || !sel.chars().all(|c| c.is_ascii_graphic() || c == ' ') {
            continue;
        }
        // imp is the third pointer-sized field (offset 16 absolute / 8 relative);
        // try the entsize-derived third field first, then absolute offset 16.
        let imp_field = if entsize >= 16 {
            entry + entsize - 8
        } else {
            entry + 8
        };
        let imp = read_rel_or_abs(imp_field, mem);
        if imp != 0 {
            out.push((sel, imp));
        }
    }
    out
}

/// Class name encoded in a data import symbol, e.g.
/// `_OBJC_CLASS_$_UIWindow` -> `UIWindow`,
/// `_OBJC_METACLASS_$_NSObject` -> `NSObject`.
fn class_name_from_data_symbol(sym: &str) -> Option<String> {
    for prefix in [
        "_OBJC_CLASS_$_",
        "__OBJC_CLASS_$_",
        "_OBJC_METACLASS_$_",
        "__OBJC_METACLASS_$_",
    ] {
        if let Some(rest) = sym.strip_prefix(prefix) {
            if !rest.is_empty() {
                return Some(rest.to_string());
            }
        }
    }
    None
}

/// Resolve a guest/opaque class value (registry handle, loader stub
/// address for a `_OBJC_CLASS_$_*` data symbol, or a guest class struct
/// address) to a class name.
fn resolve_class_name_from_value(
    objc: &ObjcRuntime,
    mem: &GuestMemory,
    addr_names: &std::collections::HashMap<u64, String>,
    v: u64,
) -> Option<String> {
    if let Some(n) = objc.class_name_for_handle(v) {
        return Some(n.to_string());
    }
    if let Some(sym) = addr_names.get(&v) {
        if let Some(n) = class_name_from_data_symbol(sym) {
            return Some(n);
        }
    }
    let (n, _) = guest_objc_class_name(mem, v);
    if !n.is_empty() {
        return Some(n);
    }
    None
}

fn install_trivial_swift_witnesses(mem: &mut GuestMemory, witnesses: u64) {
    let destroy = witnesses + 0x60;
    let get_enum_tag = witnesses + 0x64;
    let store_enum_tag = witnesses + 0x6c;
    let copy = witnesses + 0x70;
    for (offset, word) in [
        (0x60, 0xd65f_03c0),
        (0x64, 0xaa1f_03e0),
        (0x68, 0xd65f_03c0),
        (0x6c, 0xd65f_03c0),
        (0x70, 0xa940_4828),
        (0x74, 0xa900_4808),
        (0x78, 0xd65f_03c0),
    ] {
        mem.write_u32(witnesses + offset, word).unwrap();
    }
    for (offset, value) in [
        (0x08, destroy),
        (0x10, copy),
        (0x18, copy),
        (0x20, copy),
        (0x28, copy),
        (0x30, get_enum_tag),
        (0x38, store_enum_tag),
        (0x40, 16),
        (0x48, 16),
        (0x50, 7),
        (0x58, 0),
    ] {
        mem.write_u64(witnesses + offset, value).unwrap();
    }
}

fn format_swift_decimal(value: f64) -> String {
    if value == 0.0 {
        "0".to_string()
    } else if value.is_finite() && value.fract() == 0.0 && value.abs() <= 9_007_199_254_740_992.0 {
        format!("{value:.0}")
    } else {
        value.to_string()
    }
}

fn install_locale_metadata(mem: &mut GuestMemory) -> u64 {
    let metadata = wineglass_runtime::HEAP_BASE + wineglass_runtime::HEAP_SIZE - 0x3000;
    let witnesses = metadata + 0x1000;
    let code = metadata + 0x2000;
    let get_enum_tag = code;
    let store_enum_tag = code + 8;
    mem.write_u32(get_enum_tag, 0x3940_2000).unwrap();
    mem.write_u32(get_enum_tag + 4, 0xd65f_03c0).unwrap();
    mem.write_u32(store_enum_tag, 0x3900_2001).unwrap();
    mem.write_u32(store_enum_tag + 4, 0xd65f_03c0).unwrap();
    mem.write_u64(metadata - 8, witnesses).unwrap();
    mem.write_u64(witnesses + 0x30, get_enum_tag).unwrap();
    mem.write_u64(witnesses + 0x38, store_enum_tag).unwrap();
    mem.write_u64(witnesses + 0x40, 8).unwrap();
    mem.write_u64(witnesses + 0x48, 8).unwrap();
    mem.write_u64(witnesses + 0x50, 7).unwrap();
    mem.write_u64(witnesses + 0x58, 0).unwrap();
    metadata
}

fn append_to_swift_string(
    self_ptr: u64,
    suffix_x0: u64,
    suffix_x1: u64,
    state: &Arc<Mutex<FrameworkState>>,
    mem: &mut GuestMemory,
) -> bool {
    if self_ptr == 0 || !mem.is_mapped(self_ptr, 16) {
        return false;
    }
    let self_text = decode_swift_string_pair(
        mem.read_u64(self_ptr).unwrap_or(0),
        mem.read_u64(self_ptr + 8).unwrap_or(0),
        mem,
    );
    let suffix = decode_swift_string_pair(suffix_x0, suffix_x1, mem);
    let result = format!("{self_text}{suffix}");
    let Some(pair) = state
        .lock()
        .unwrap()
        .swift_string_cache
        .encode(mem, &result)
    else {
        eprintln!("[wineglass:swift] string append exceeds supported immutable storage");
        return false;
    };
    mem.write_u64(self_ptr, pair.0).is_ok() && mem.write_u64(self_ptr + 8, pair.1).is_ok()
}

fn encode_swift_small_string(text: &str) -> Option<(u64, u64)> {
    if text.len() > 15 {
        return None;
    }
    let mut bytes = [0u8; 16];
    bytes[..text.len()].copy_from_slice(text.as_bytes());
    bytes[15] = (if text.is_ascii() { 0xe0 } else { 0xa0 }) | text.len() as u8;
    Some((
        u64::from_le_bytes(bytes[..8].try_into().unwrap()),
        u64::from_le_bytes(bytes[8..].try_into().unwrap()),
    ))
}

/// Decode a Swift String passed by value in a register pair: small-string
/// inline encoding (x0/x1 bytes, tag byte 0xF0|len at [15]) or heap
/// buffer pointer + count.
fn decode_swift_string_pair(x0: u64, x1: u64, mem: &GuestMemory) -> String {
    // Native immutable Swift ASCII strings use a tagged object pointer and
    // count word, with tail UTF-8 bytes 32 bytes past the untagged pointer.
    if matches!(x0 >> 60, 0x1 | 0xd) && x1 >> 60 == 8 {
        let count = x0 & 0x0000_ffff_ffff_ffff;
        if count <= 1_000_000 {
            if let Some(ptr) = (x1 & 0x0fff_ffff_ffff_ffff).checked_add(32) {
                if let Ok(bytes) = mem.read_bytes(ptr, count as usize) {
                    if let Ok(text) = String::from_utf8(bytes) {
                        return text;
                    }
                }
            }
        }
        return String::new();
    }
    let bytes: Vec<u8> = x0
        .to_le_bytes()
        .iter()
        .chain(x1.to_le_bytes().iter())
        .copied()
        .collect();
    if bytes[15] & 0xF0 == 0xF0 || bytes[15] & 0xE0 == 0xA0 || bytes[15] & 0xE0 == 0xE0 {
        let len = (bytes[15] & 0x0F) as usize;
        return String::from_utf8_lossy(&bytes[..len.min(15)]).into_owned();
    }
    if x1 <= 1_000_000 {
        if let Ok(b) = mem.read_bytes(x0, x1 as usize) {
            return String::from_utf8_lossy(&b).into_owned();
        }
    }
    String::new()
}

/// Read (name, class_ro) for a guest ObjC class struct address:
/// `data` at class+32 (class_ro_t*), name char* at class_ro+24.
fn guest_objc_class_name(mem: &GuestMemory, class_addr: u64) -> (String, u64) {
    let Ok(data) = mem.read_u64(class_addr.wrapping_add(32)) else {
        return (String::new(), 0);
    };
    // objc_class.data carries low flag bits (FAST_DATA_MASK); clear them.
    let ro = mask48(data) & !3u64;
    if ro == 0 {
        return (String::new(), 0);
    }
    if let Ok(np) = mem.read_u64(ro + 24) {
        let s = mem.read_cstring(mask48(np), 256).unwrap_or_default();
        if !s.is_empty() && s.chars().all(|c| c.is_ascii_graphic() || c == ' ') {
            return (s, ro);
        }
    }
    (String::new(), ro)
}

/// Fallback glyph for SF Symbols used by StandardCalculator when Apple's
/// proprietary SF Symbol font assets are not present.
pub fn sf_symbol_fallback_glyph(name: &str) -> &str {
    match name {
        "list.bullet" => "â‰¡",
        "delete.left" => "âŒ«",
        "calculator" => "â–¦",
        other => other,
    }
}

#[cfg(test)]
mod tests {

    #[test]
    fn small_method_list_flags_distinguish_direct_and_indirect_selectors() {
        let mut mem = GuestMemory::new();
        mem.map_region(0x1000, 0x1000);
        mem.map_region(0x4000, 0x1000);
        let ro = 0x1000;
        let list = 0x1100;
        let entry = list + 8;
        let imp = 0x1700;
        let text = 0x4141u64;
        mem.write_u64(ro + 32, list).unwrap();
        mem.write_u32(list + 4, 1).unwrap();
        mem.write_u32(entry + 8, (imp - entry - 8) as u32).unwrap();
        mem.write_bytes(text, b"actualSelector:\0").unwrap();
        mem.write_u64(0x1200, text).unwrap();
        mem.write_u32(entry, (0x1200 - entry) as u32).unwrap();
        mem.write_u32(list, 0x8000000c).unwrap();
        assert_eq!(
            parse_guest_method_list(&mem, ro),
            vec![("actualSelector:".to_owned(), imp)]
        );
        mem.write_u32(list, 0xc000000c).unwrap();
        mem.write_u32(entry, (text - entry) as u32).unwrap();
        assert_eq!(
            parse_guest_method_list(&mem, ro),
            vec![("actualSelector:".to_owned(), imp)]
        );
    }

    #[test]
    fn absent_audio_components_report_failure_without_touching_outputs() {
        let mut registry = StubRegistry::with_builtins();
        install_framework_stubs(&mut registry, Arc::new(Mutex::new(FrameworkState::new())));
        let mut mem = GuestMemory::new();
        mem.map_region(0x1000, 0x1000);
        mem.write_u64(0x1000, 73).unwrap();
        for name in ["_AudioComponentInstanceNew", "_AudioUnitInitialize"] {
            let result = registry.dispatch(name, [0, 0x1000, 0, 0, 0, 0, 0, 0], 0, 0, 0, &mut mem);
            assert_eq!(result, Some(StubOutcome::Return((-50i32) as u32 as u64)));
            assert_eq!(mem.read_u64(0x1000).unwrap(), 73);
        }
    }

    use super::*;
    use wineglass_runtime::{memory::GuestMemory, stubs::StubRegistry};

    #[test]
    fn auto_stub_records_unknown_instances_but_keeps_real_selectors() {
        let state = Arc::new(Mutex::new(FrameworkState::new()));
        let mut reg = StubRegistry::with_builtins();
        install_framework_stubs(&mut reg, state.clone());
        let mut mem = GuestMemory::new();
        let (obj, missing, known) = {
            let mut s = state.lock().unwrap();
            s.auto_stub = true;
            (
                s.ns_string("real".into()),
                s.objc.intern_selector("missingValue"),
                s.objc.intern_selector("length"),
            )
        };
        for _ in 0..3 {
            assert_eq!(
                reg.dispatch(
                    "objc_msgSend",
                    [obj, missing, 0, 0, 0, 0, 0, 0],
                    0,
                    0,
                    0,
                    &mut mem
                ),
                Some(StubOutcome::MissingMessage)
            );
        }
        assert_eq!(
            reg.dispatch(
                "objc_msgSend",
                [obj, known, 0, 0, 0, 0, 0, 0],
                0,
                0,
                0,
                &mut mem
            ),
            Some(StubOutcome::Return(4))
        );
        assert_eq!(
            state
                .lock()
                .unwrap()
                .missing_selectors
                .values()
                .copied()
                .collect::<Vec<_>>(),
            vec![3]
        );
    }

    #[test]
    fn foundation_guest_path_predicate_returns_real_boolean() {
        let state = Arc::new(Mutex::new(FrameworkState::new()));
        let mut reg = StubRegistry::with_builtins();
        install_framework_stubs(&mut reg, state.clone());
        let mut mem = GuestMemory::new();
        let selector = state.lock().unwrap().objc.intern_selector("isAbsolutePath");
        for (text, want) in [
            ("assets/sprite.png", 0),
            ("./assets/sprite.png", 0),
            ("", 0),
            ("/app/assets/sprite.png", 1),
            ("~/Documents", 1),
            ("~guest", 1),
            ("C:\\assets\\sprite.png", 0),
            ("file:///app/assets", 0),
        ] {
            let object = state.lock().unwrap().ns_string(text.into());
            assert_eq!(
                reg.dispatch(
                    "objc_msgSend",
                    [object, selector, 0, 0, 0, 0, 0, 0],
                    0,
                    0,
                    0,
                    &mut mem
                ),
                Some(StubOutcome::Return(want)),
                "path {text:?}"
            );
        }
    }

    #[test]
    fn dyld_main_image_and_bundle_share_a_readable_executable_path() {
        let mut g = FrameworkState::new();
        g.main_executable_path = Some("/app/Example".into());
        let class = g.objc.class_handle("NSBundle").unwrap();
        let main = g.objc.intern_selector("mainBundle");
        let path = g.objc.intern_selector("executablePath");
        let utf8 = g.objc.intern_selector("UTF8String");
        let state = Arc::new(Mutex::new(g));
        let mut reg = StubRegistry::with_builtins();
        install_framework_stubs(&mut reg, state);
        let mut mem = GuestMemory::new();
        let mut call = |name: &str, a, b| {
            let args = [a, b, 0, 0, 0, 0, 0, 0];
            let Some(StubOutcome::Return(v)) = reg.dispatch(name, args, 0, 0, 0, &mut mem) else {
                panic!("unexpected result from {name}");
            };
            v
        };
        assert_eq!(call("__dyld_image_count", 0, 0), 1);
        let image = call("__dyld_get_image_name", 0, 0);
        assert_ne!(image, 0);
        assert_eq!(call("__dyld_get_image_name", 1, 0), 0);
        let bundle = call("objc_msgSend", class, main);
        let string = call("objc_msgSend", bundle, path);
        let bytes = call("objc_msgSend", string, utf8);
        assert_eq!(call("__dyld_get_image_name", 0, 0), image);
        assert_eq!(mem.read_cstring(image, 128).unwrap(), "/app/Example");
        assert_eq!(mem.read_cstring(bytes, 128).unwrap(), "/app/Example");
    }

    #[test]
    fn foundation_guest_bundle_and_file_manager_use_only_virtual_resources() {
        let state = Arc::new(Mutex::new(FrameworkState::new()));
        let mut reg = StubRegistry::with_builtins();
        install_framework_stubs(&mut reg, state.clone());
        let mut mem = GuestMemory::new();
        let (
            nsbundle,
            main_bundle,
            resource,
            nsfile,
            default_manager,
            file_exists,
            name,
            ext,
            directory,
            outside,
        ) = {
            let mut s = state.lock().unwrap();
            s.container = Some(AppContainer {
                landscape: false,
                hidden: false,
                id: "org.example.assets".into(),
                root: "does-not-exist-on-host".into(),
                files: [("art/panel-hd.png".into(), Arc::new(vec![42]))]
                    .into_iter()
                    .collect(),
            });
            (
                s.objc.class_handle("NSBundle").unwrap(),
                s.objc.intern_selector("mainBundle"),
                s.objc
                    .intern_selector("pathForResource:ofType:inDirectory:"),
                s.objc.class_handle("NSFileManager").unwrap_or(0),
                s.objc.intern_selector("defaultManager"),
                s.objc.intern_selector("fileExistsAtPath:"),
                s.ns_string("panel-hd".into()),
                s.ns_string("png".into()),
                s.ns_string("art".into()),
                s.ns_string("../art".into()),
            )
        };
        let mut send = |receiver, selector, a, b, c| {
            reg.dispatch(
                "objc_msgSend",
                [receiver, selector, a, b, c, 0, 0, 0],
                0,
                0,
                0,
                &mut mem,
            )
            .unwrap()
        };
        let StubOutcome::Return(bundle) = send(nsbundle, main_bundle, 0, 0, 0) else {
            panic!("no bundle");
        };
        let StubOutcome::Return(path) = send(bundle, resource, name, ext, directory) else {
            panic!("no resource path");
        };
        assert_eq!(
            state.lock().unwrap().get_string(path),
            Some("/app/art/panel-hd.png")
        );
        assert_eq!(
            send(bundle, resource, name, ext, outside),
            StubOutcome::Return(0)
        );
        assert_eq!(send(bundle, resource, name, ext, 0), StubOutcome::Return(0));
        let StubOutcome::Return(manager) = send(nsfile, default_manager, 0, 0, 0) else {
            panic!("no file manager");
        };
        assert_ne!(manager, 0);
        assert_eq!(
            send(nsfile, default_manager, 0, 0, 0),
            StubOutcome::Return(manager)
        );
        assert_eq!(
            send(manager, file_exists, path, 0, 0),
            StubOutcome::Return(1)
        );
        assert_eq!(
            send(manager, file_exists, outside, 0, 0),
            StubOutcome::Return(0)
        );
    }

    #[test]
    fn uikit_launch_trampoline_observes_only_a_real_delegate_return() {
        use wineglass_runtime::{CpuState, Machine};

        for returned in [Some(false), Some(true), None] {
            let mut framework = FrameworkState::new();
            let app = framework.shared_uikit_application();
            let window = framework.objc.alloc_object("UIWindow");
            framework.key_window = Some(window);
            let delegate = 0x1100;
            framework
                .objc
                .alloc_object_at(delegate, "FixtureReturnProbeDelegate");

            let mut memory = GuestMemory::new();
            memory.map_region(0x1000, 0x2000);
            let imp = 0x1800;
            let words = [
                0xf900_0402, // str x2, [x0, #8]
                0xf900_0803, // str x3, [x0, #16]
                match returned {
                    Some(true) => 0x5280_0020,  // mov w0, #1
                    Some(false) => 0x5280_0000, // mov w0, #0
                    None => 0xf940_0080,        // ldr x0, [x4] (unmapped before RET)
                },
                0xd65f_03c0, // ret
            ];
            for (index, word) in words.into_iter().enumerate() {
                memory.write_u32(imp + index as u64 * 4, word).unwrap();
            }
            let entry = framework.uikit_launch_delegate_entry(
                &mut memory,
                app,
                delegate,
                UIKitLaunchReturn::Bool,
                imp,
            );
            assert_ne!(entry, imp);
            let mut machine = Machine::new(
                CpuState::new(0x1900, 0x2800),
                memory,
                StubRegistry::new(),
                Vec::new(),
            );
            let result = machine.call_guest_callback(entry, &[delegate, 0x55, app, 0x77], &[], 32);
            assert_eq!(result.ok(), returned.map(i64::from));
            assert_eq!(machine.memory.read_u64(delegate + 8).unwrap(), app);
            assert_eq!(machine.memory.read_u64(delegate + 16).unwrap(), 0x77);
            // The caller can change its register result after UIKitMain. It
            // must not change the recorded evidence of the delegate's return.
            machine.cpu.x[0] = 0xdead_beef;
            assert_eq!(
                framework.observe_uikit_launch_return(&mut machine.memory),
                returned == Some(true)
            );
            assert!(!machine.memory.is_mapped(entry, 64));
            assert!(!framework.observe_uikit_launch_return(&mut machine.memory));
        }
    }

    #[test]
    fn nsstring_utf8_retains_bytes_independently_of_instance_heap() {
        let state = Arc::new(Mutex::new(FrameworkState::new()));
        let mut reg = StubRegistry::with_builtins();
        install_framework_stubs(&mut reg, state.clone());
        let mut mem = GuestMemory::new();
        mem.map_region(wineglass_runtime::HEAP_BASE, 0x10_0000);
        let (first, second, sel, limit) = {
            let mut s = state.lock().unwrap();
            let limit = wineglass_runtime::HEAP_BASE + 0x10_0000 - 8;
            s.guest_instance_bump = limit;
            (
                s.ns_string("Ã©-animation".into()),
                s.ns_string("Ã©-animation".into()),
                s.objc.intern_selector("UTF8String"),
                limit,
            )
        };
        let get = |reg: &mut StubRegistry, mem: &mut GuestMemory, obj| match reg.dispatch(
            "objc_msgSend",
            [obj, sel, 0, 0, 0, 0, 0, 0],
            0,
            0,
            0,
            mem,
        ) {
            Some(StubOutcome::Return(ptr)) => ptr,
            other => panic!("unexpected UTF8String: {other:?}"),
        };
        let ptr = get(&mut reg, &mut mem, first);
        assert_ne!(ptr, 0);
        assert_eq!(mem.read_cstring(ptr, 40).unwrap(), "Ã©-animation");
        assert_eq!(get(&mut reg, &mut mem, first), ptr);
        assert_eq!(get(&mut reg, &mut mem, second), ptr);
        assert_eq!(state.lock().unwrap().guest_instance_bump, limit);
    }
    #[test]
    fn screen_identity_survives_map_lookup_and_enumeration() {
        let state = Arc::new(Mutex::new(FrameworkState::new()));
        let mut reg = StubRegistry::with_builtins();
        install_framework_stubs(&mut reg, state.clone());
        let mut mem = GuestMemory::new();
        let (screen, map) = {
            let mut s = state.lock().unwrap();
            (
                s.objc.register_class("UIScreen", Some("NSObject"), vec![]),
                s.objc
                    .register_class("NSMapTable", Some("NSObject"), vec![]),
            )
        };
        let mut send = |id, name: &str, a, b| {
            let selector = state.lock().unwrap().objc.intern_selector(name);
            let args = [id, selector, a, b, 0, 0, 0, 0];
            let Some(StubOutcome::Return(value)) =
                reg.dispatch("objc_msgSend", args, 0, 0, 0, &mut mem)
            else {
                panic!("{name}")
            };
            value
        };
        let main = send(screen, "mainScreen", 0, 0);
        assert_ne!(main, 0);
        let table = send(map, "mapTableWithKeyOptions:valueOptions:", 0, 0);
        send(table, "setObject:forKey:", 42, main);
        let screens = send(screen, "screens", 0, 0);
        let first = send(screens, "firstObject", 0, 0);
        assert_eq!(main, first);
        assert_eq!(send(table, "objectForKey:", first, 0), 42);
        send(table, "removeObjectForKey:", main, 0);
        assert_eq!(send(table, "objectForKey:", first, 0), 0);
    }

    #[test]
    fn guest_super_init_with_frame_preserves_drawable_bounds_and_scale() {
        let state = Arc::new(Mutex::new(FrameworkState::new()));
        let mut reg = StubRegistry::with_builtins();
        install_framework_stubs(&mut reg, state.clone());
        let mut m = GuestMemory::new();
        m.map_region(0x1000, 0x1000);
        let (obj, superclass, init, bounds, get_scale, set_scale, screen, scale) = {
            let mut s = state.lock().unwrap();
            s.objc
                .register_class("TestDrawableView", Some("UIView"), vec![]);
            (
                s.objc.alloc_object("TestDrawableView"),
                s.objc.class_handle("UIView").unwrap(),
                s.objc.intern_selector("initWithFrame:"),
                s.objc.intern_selector("bounds"),
                s.objc.intern_selector("contentScaleFactor"),
                s.objc.intern_selector("setContentScaleFactor:"),
                s.objc.alloc_object("UIScreen"),
                s.objc.intern_selector("scale"),
            )
        };
        m.write_u64(0x1000, obj).unwrap();
        m.write_u64(0x1008, superclass).unwrap();
        let send = |r: &mut StubRegistry, m: &mut GuestMemory, sym, recv, sel, fp| {
            r.dispatch_fp(sym, [recv, sel, 0, 0, 0, 0, 0, 0], fp, 0, 0, 0, [0; 31], m)
                .unwrap()
        };
        assert_eq!(
            send(
                &mut reg,
                &mut m,
                "objc_msgSendSuper2",
                0x1000,
                init,
                [
                    10f64.to_bits(),
                    20f64.to_bits(),
                    844f64.to_bits(),
                    390f64.to_bits(),
                    0,
                    0,
                    0,
                    0
                ]
            ),
            StubOutcome::Return(obj)
        );
        assert_eq!(
            send(&mut reg, &mut m, "objc_msgSend", obj, bounds, [0; 8]),
            StubOutcome::ReturnRect([0, 0, 844f64.to_bits(), 390f64.to_bits()])
        );
        assert_eq!(
            send(&mut reg, &mut m, "objc_msgSend", obj, get_scale, [0; 8]),
            StubOutcome::ReturnFloat(1f64.to_bits())
        );
        send(
            &mut reg,
            &mut m,
            "objc_msgSend",
            obj,
            set_scale,
            [2f64.to_bits(), 0, 0, 0, 0, 0, 0, 0],
        );
        assert_eq!(
            send(&mut reg, &mut m, "objc_msgSend", obj, get_scale, [0; 8]),
            StubOutcome::ReturnFloat(2f64.to_bits())
        );
        assert_eq!(
            send(&mut reg, &mut m, "objc_msgSend", screen, scale, [0; 8]),
            StubOutcome::ReturnFloat(1f64.to_bits())
        );
    }

    #[test]
    fn display_link_factory_and_run_loop_schedule_the_guest_selector() {
        let state = Arc::new(Mutex::new(FrameworkState::new()));
        let mut reg = StubRegistry::with_builtins();
        install_framework_stubs(&mut reg, state.clone());
        let mut mem = GuestMemory::new();
        let send = |reg: &mut StubRegistry, mem: &mut GuestMemory, args| {
            reg.dispatch("objc_msgSend", args, 0, 0, 0, mem).unwrap()
        };
        let alloc = {
            let mut s = state.lock().unwrap();
            let class = s
                .objc
                .register_class("TestAnimator", Some("NSObject"), vec![]);
            let fire = s.objc.intern_selector("tick:");
            s.objc.add_method(class, fire, 0x1700);
            let target = s.objc.alloc_object("TestAnimator");
            [
                // Missing classes become 0 so the initial test can fail on the public API.
                s.objc.class_handle("CADisplayLink").unwrap_or(0),
                s.objc.intern_selector("displayLinkWithTarget:selector:"),
                target,
                fire,
                0,
                0,
                0,
                0,
            ]
        };
        let link = match send(&mut reg, &mut mem, alloc) {
            StubOutcome::Return(id) if id != 0 => id,
            out => panic!("display-link factory did not return an object: {out:?}"),
        };
        let args = {
            let mut s = state.lock().unwrap();
            [
                s.objc.class_handle("NSRunLoop").unwrap(),
                s.objc.intern_selector("currentRunLoop"),
                0,
                0,
                0,
                0,
                0,
                0,
            ]
        };
        let StubOutcome::Return(loop_id) = send(&mut reg, &mut mem, args) else {
            panic!("no run loop");
        };
        assert_ne!(loop_id, 0);
        let add = state
            .lock()
            .unwrap()
            .objc
            .intern_selector("addToRunLoop:forMode:");
        assert_eq!(
            send(&mut reg, &mut mem, [link, add, loop_id, 0, 0, 0, 0, 0]),
            StubOutcome::Return(0)
        );
        let timestamp = state.lock().unwrap().objc.intern_selector("timestamp");
        assert_eq!(
            send(&mut reg, &mut mem, [link, timestamp, 0, 0, 0, 0, 0, 0]),
            StubOutcome::ReturnFloat(0.0f64.to_bits())
        );
    }

    #[test]
    fn nsstring_byte_initializer_reads_adjacent_regions_without_truncation() {
        let state = Arc::new(Mutex::new(FrameworkState::new()));
        let mut reg = StubRegistry::with_builtins();
        install_framework_stubs(&mut reg, state.clone());
        let mut m = GuestMemory::new();
        m.map_region(0x1000, 3);
        m.map_region(0x1003, 5);
        m.write_bytes(0x1000, b"abc").unwrap();
        m.write_bytes(0x1003, b"defgh").unwrap();
        let (obj, sel) = {
            let mut g = state.lock().unwrap();
            (
                g.objc.alloc_object("NSString"),
                g.objc
                    .intern_selector("initWithBytesNoCopy:length:encoding:freeWhenDone:"),
            )
        };
        assert_eq!(
            reg.dispatch(
                "objc_msgSend",
                [obj, sel, 0x1000, 8, 1, 0, 0, 0],
                0,
                0,
                0,
                &mut m
            ),
            Some(StubOutcome::Return(obj))
        );
        assert_eq!(state.lock().unwrap().get_string(obj), Some("abcdefgh"));
        assert_eq!(
            reg.dispatch(
                "objc_msgSend",
                [obj, sel, 0x1000, 9, 1, 0, 0, 0],
                0,
                0,
                0,
                &mut m
            ),
            Some(StubOutcome::Return(0))
        );
        m.write_bytes(0x1003, &[0xc3, 0xa9, b'x', b'y', b'z'])
            .unwrap();
        assert_eq!(
            reg.dispatch(
                "objc_msgSend",
                [obj, sel, 0x1000, 8, 1, 0, 0, 0],
                0,
                0,
                0,
                &mut m
            ),
            Some(StubOutcome::Return(0))
        );
        assert_eq!(
            reg.dispatch(
                "objc_msgSend",
                [obj, sel, 0x1000, 8, 4, 0, 0, 0],
                0,
                0,
                0,
                &mut m
            ),
            Some(StubOutcome::Return(obj))
        );
        assert_eq!(state.lock().unwrap().get_string(obj), Some("abcéxyz"));
    }

    #[test]
    fn virtual_metal_bundle_exports_only_implemented_process_symbol() {
        let state = Arc::new(Mutex::new(FrameworkState::new()));
        let mut reg = StubRegistry::with_builtins();
        install_framework_stubs(&mut reg, state.clone());
        let mut mem = GuestMemory::new();
        mem.map_region(0x1000, 0x1000);
        let (bundle, path, unknown) = {
            let mut g = state.lock().unwrap();
            (
                g.objc.class_handle("NSBundle").unwrap(),
                g.ns_string("/System/Library/Frameworks/Metal.framework".into()),
                g.ns_string("/System/Library/Frameworks/Unimplemented.framework".into()),
            )
        };
        let mut send = |receiver, selector: &str, arg| {
            let sel = state.lock().unwrap().objc.intern_selector(selector);
            match reg.dispatch(
                "objc_msgSend",
                [receiver, sel, arg, 0, 0, 0, 0, 0],
                0,
                0,
                0,
                &mut mem,
            ) {
                Some(StubOutcome::Return(v)) => v,
                other => panic!("unexpected: {other:?}"),
            }
        };
        let obj = send(bundle, "bundleWithPath:", path);
        assert_ne!(obj, 0);
        assert_eq!(send(obj, "load", 0), 1);
        assert_eq!(send(obj, "principalClass", 0), 0);
        assert_eq!(send(bundle, "bundleWithPath:", unknown), 0);
        let Some(StubOutcome::Return(handle)) =
            reg.dispatch("dlopen", [0, 5, 0, 0, 0, 0, 0, 0], 0, 0, 0, &mut mem)
        else {
            panic!("process handle")
        };
        mem.write_bytes(0x1000, b"MTLCreateSystemDefaultDevice\0")
            .unwrap();
        assert_eq!(
            reg.dispatch(
                "dlsym",
                [handle, 0x1000, 0, 0, 0, 0, 0, 0],
                0,
                0,
                0,
                &mut mem
            ),
            Some(StubOutcome::ResolveGuestSymbol(
                "MTLCreateSystemDefaultDevice".into()
            ))
        );
        mem.write_bytes(0x1100, b"UnimplementedMetalExport\0")
            .unwrap();
        assert_eq!(
            reg.dispatch(
                "dlsym",
                [handle, 0x1100, 0, 0, 0, 0, 0, 0],
                0,
                0,
                0,
                &mut mem
            ),
            Some(StubOutcome::Return(0))
        );
        assert!(reg.has_handler("MTLCreateSystemDefaultDevice"));
    }

    #[test]
    fn dictionary_enumeration_invokes_real_guest_block_and_honors_stop() {
        let state = Arc::new(Mutex::new(FrameworkState::new()));
        let mut reg = StubRegistry::with_builtins();
        install_framework_stubs(&mut reg, state.clone());
        let mut m = GuestMemory::new();
        m.map_region(0x1000, 0x1000);
        let (dict, sel) = {
            let mut g = state.lock().unwrap();
            let key1 = g.ns_string("first".into());
            let key2 = g.ns_string("second".into());
            let value = g.ns_string("value".into());
            let d = g.objc.alloc_object("NSDictionary");
            g.dictionaries.insert(d, vec![(key1, value), (key2, value)]);
            (
                d,
                g.objc.intern_selector("enumerateKeysAndObjectsUsingBlock:"),
            )
        };
        // Synchronous stack block invokes a guest function which increments its
        // captured counter and sets the actual BOOL stop flag.
        for (i, w) in [
            0xf9401008, 0xb9400109, 0x11000529, 0xb9000109, 0x52800029, 0x39000069, 0xd65f03c0,
        ]
        .iter()
        .enumerate()
        {
            m.write_u32(0x1800 + i as u64 * 4, *w).unwrap();
        }
        m.write_u64(0x1100 + 16, 0x1800).unwrap();
        m.write_u64(0x1100 + 32, 0x1200).unwrap();
        let imports = vec![wineglass_runtime::ResolvedImport {
            name: "_objc_msgSend".into(),
            library: None,
            stub_addr: 0x7000,
            known: true,
        }];
        let mut machine = wineglass_runtime::Machine::new(
            wineglass_runtime::CpuState::new(0x7000, 0x1f00),
            m,
            reg,
            imports,
        );
        assert_eq!(
            machine
                .call_guest_callback(0x7000, &[dict, sel, 0x1100], &[], 256)
                .unwrap(),
            0
        );
        assert_eq!(machine.memory.read_u32(0x1200).unwrap(), 1);
    }

    #[test]
    fn plist_dictionary_copy_lookup_accepts_actual_cfconstantstring_key() {
        let state = Arc::new(Mutex::new(FrameworkState::new()));
        let mut reg = StubRegistry::with_builtins();
        install_framework_stubs(&mut reg, state.clone());
        reg.set_resolved_imports(&[wineglass_runtime::ResolvedImport {
            name: "___CFConstantStringClassReference".into(),
            library: None,
            stub_addr: 0x7000,
            known: true,
        }]);
        let mut m = GuestMemory::new();
        m.map_region(0x1000, 0x1000);
        m.write_u64(0x1000, 0x7000).unwrap();
        m.write_u64(0x1008, 0x7c8).unwrap();
        m.write_u64(0x1010, 0x1100).unwrap();
        m.write_u64(0x1018, 11).unwrap();
        m.write_bytes(0x1100, b"fixture-key").unwrap();
        let (original, copy_sel, get_sel) = {
            let mut g = state.lock().unwrap();
            let mut d = plist::Dictionary::new();
            d.insert(
                "fixture-key".into(),
                plist::Value::String("fixture-value".into()),
            );
            let obj = g.plist_object(&plist::Value::Dictionary(d));
            (
                obj,
                g.objc.intern_selector("mutableCopy"),
                g.objc.intern_selector("objectForKeyedSubscript:"),
            )
        };
        let Some(StubOutcome::Return(copy)) = reg.dispatch(
            "objc_msgSend",
            [original, copy_sel, 0, 0, 0, 0, 0, 0],
            0,
            0,
            0,
            &mut m,
        ) else {
            panic!("copy")
        };
        let Some(StubOutcome::Return(value)) = reg.dispatch(
            "objc_msgSend",
            [copy, get_sel, 0x1000, 0, 0, 0, 0, 0],
            0,
            0,
            0,
            &mut m,
        ) else {
            panic!("lookup")
        };
        assert_eq!(
            state.lock().unwrap().get_string(value),
            Some("fixture-value")
        );
    }

    #[test]
    fn mutable_collection_copy_preserves_values_and_independent_dictionary_storage() {
        let state = Arc::new(Mutex::new(FrameworkState::new()));
        let mut reg = StubRegistry::with_builtins();
        install_framework_stubs(&mut reg, state.clone());
        let mut mem = GuestMemory::new();
        let (original, key, value, new_value, sel_copy, sel_set, sel_get) = {
            let mut g = state.lock().unwrap();
            let key = g.ns_string("fixture-key".into());
            let value = g.ns_string("fixture-value".into());
            let new_value = g.ns_string("changed".into());
            let original = g.objc.alloc_object("NSDictionary");
            g.dictionaries.insert(original, vec![(key, value)]);
            (
                original,
                key,
                value,
                new_value,
                g.objc.intern_selector("mutableCopy"),
                g.objc.intern_selector("setObject:forKey:"),
                g.objc.intern_selector("objectForKey:"),
            )
        };
        let Some(StubOutcome::Return(copy)) = reg.dispatch(
            "objc_msgSend",
            [original, sel_copy, 0, 0, 0, 0, 0, 0],
            0,
            0,
            0,
            &mut mem,
        ) else {
            panic!("copy")
        };
        assert_ne!(original, copy);
        assert_eq!(
            reg.dispatch(
                "objc_msgSend",
                [copy, sel_get, key, 0, 0, 0, 0, 0],
                0,
                0,
                0,
                &mut mem
            ),
            Some(StubOutcome::Return(value))
        );
        reg.dispatch(
            "objc_msgSend",
            [copy, sel_set, new_value, key, 0, 0, 0, 0],
            0,
            0,
            0,
            &mut mem,
        );
        assert_eq!(
            reg.dispatch(
                "objc_msgSend",
                [copy, sel_get, key, 0, 0, 0, 0, 0],
                0,
                0,
                0,
                &mut mem
            ),
            Some(StubOutcome::Return(new_value))
        );
        assert_eq!(
            reg.dispatch(
                "objc_msgSend",
                [original, sel_get, key, 0, 0, 0, 0, 0],
                0,
                0,
                0,
                &mut mem
            ),
            Some(StubOutcome::Return(value))
        );
    }

    #[test]
    fn indexed_framework_bundle_resolves_its_own_resource_and_counted_array() {
        let state = Arc::new(Mutex::new(FrameworkState::new()));
        let mut reg = StubRegistry::with_builtins();
        install_framework_stubs(&mut reg, state.clone());
        let mut mem = GuestMemory::new();
        mem.map_region(0x1000, 0x1000);
        let (bundle, array, name, kind) = {
            let mut g = state.lock().unwrap();
            g.container = Some(AppContainer {
                id: "test.local".into(),
                root: Default::default(),
                files: [(
                    "Frameworks/UnityFramework.framework/Fixture.plist".into(),
                    Arc::new(vec![1]),
                )]
                .into_iter()
                .collect(),
                landscape: false,
                hidden: false,
            });
            g.loaded_bundles
                .insert("/app/Frameworks/UnityFramework.framework".into(), 0x1100);
            g.guest_classes.insert("FixtureClass".into(), 0x1100);
            (
                g.objc.class_handle("NSBundle").unwrap(),
                g.objc.class_handle("NSArray").unwrap(),
                g.ns_string("Fixture".into()),
                g.ns_string("plist".into()),
            )
        };
        let mut call = |receiver, selector: &str, arg1, arg2| {
            let sel = state.lock().unwrap().objc.intern_selector(selector);
            match reg.dispatch(
                "objc_msgSend",
                [receiver, sel, arg1, arg2, 0, 0, 0, 0],
                0,
                0,
                0,
                &mut mem,
            ) {
                Some(StubOutcome::Return(v)) => v,
                other => panic!("unexpected: {other:?}"),
            }
        };
        let fw = call(bundle, "bundleForClass:", 0x1100, 0);
        assert_ne!(fw, 0);
        let path = call(fw, "pathForResource:ofType:", name, kind);
        assert_eq!(
            state.lock().unwrap().get_string(path),
            Some("/app/Frameworks/UnityFramework.framework/Fixture.plist")
        );
        let main = call(bundle, "mainBundle", 0, 0);
        assert_eq!(call(main, "pathForResource:ofType:", name, kind), 0);
        drop(call);
        mem.write_u64(0x1200, fw).unwrap();
        mem.write_u64(0x1208, main).unwrap();
        let sel = state
            .lock()
            .unwrap()
            .objc
            .intern_selector("arrayWithObjects:count:");
        let Some(StubOutcome::Return(arr)) = reg.dispatch(
            "objc_msgSend",
            [array, sel, 0x1200, 2, 0, 0, 0, 0],
            0,
            0,
            0,
            &mut mem,
        ) else {
            panic!("counted array")
        };
        assert_eq!(state.lock().unwrap().arrays[&arr], vec![fw, main]);
    }

    #[test]
    fn prelinked_bundle_exposes_its_principal_class_only_at_the_registered_path() {
        let state = Arc::new(Mutex::new(FrameworkState::new()));
        let mut reg = StubRegistry::with_builtins();
        install_framework_stubs(&mut reg, state.clone());
        let mut mem = GuestMemory::new();
        let (bundle, root, relative) = {
            let mut s = state.lock().unwrap();
            s.loaded_bundles
                .insert("/app/Frameworks/Test.framework".into(), 0x1700);
            (
                s.objc.class_handle("NSBundle").unwrap(),
                s.ns_string("/app".into()),
                s.ns_string("/Frameworks/Test.framework".into()),
            )
        };
        let mut send = |receiver, selector: &str, arg| {
            let sel = state.lock().unwrap().objc.intern_selector(selector);
            let Some(StubOutcome::Return(value)) = reg.dispatch(
                "objc_msgSend",
                [receiver, sel, arg, 0, 0, 0, 0, 0],
                0,
                0,
                0,
                &mut mem,
            ) else {
                panic!("unexpected outcome for {selector}")
            };
            value
        };
        let path = send(root, "stringByAppendingString:", relative);
        assert_eq!(send(bundle, "bundleWithPath:", relative), 0);
        let object = send(bundle, "bundleWithPath:", path);
        assert_ne!(object, 0);
        assert_eq!(send(object, "isLoaded", 0), 1);
        assert_eq!(send(object, "principalClass", 0), 0x1700);
    }

    #[test]
    fn ns_class_from_string_resolves_guest_and_foundation_classes() {
        let state = Arc::new(Mutex::new(FrameworkState::new()));
        let mut reg = StubRegistry::with_builtins();
        install_framework_stubs(&mut reg, state.clone());
        let mut mem = GuestMemory::new();
        mem.map_region(0x1000, 0x1000);
        let foundation;
        let known;
        {
            let mut s = state.lock().unwrap();
            s.guest_classes
                .insert("TestDisplayController".to_owned(), 0x1700);
            let nsstring = s.objc.alloc_object("NSString");
            s.strings.insert(nsstring, "NSString".to_owned());
            foundation = s.objc.class_handle("NSString").unwrap();
            known = nsstring;
        }
        mem.write_u64(0x1100 + 16, 0x1200).unwrap();
        mem.write_u64(0x1100 + 24, 21).unwrap();
        mem.write_bytes(0x1200, b"TestDisplayController\0").unwrap();
        mem.write_u64(0x1300 + 16, 0x1400).unwrap();
        mem.write_u64(0x1300 + 24, 15).unwrap();
        mem.write_bytes(0x1400, b"UnknownTestType\0").unwrap();
        for (arg, want) in [(0x1100, 0x1700), (known, foundation), (0x1300, 0), (0, 0)] {
            assert_eq!(
                reg.dispatch(
                    "_NSClassFromString",
                    [arg, 0, 0, 0, 0, 0, 0, 0],
                    0,
                    0,
                    0,
                    &mut mem
                ),
                Some(StubOutcome::Return(want))
            );
        }
    }

    #[test]
    fn guest_class_new_allocates_instance_storage_and_dispatches_init() {
        let state = Arc::new(Mutex::new(FrameworkState::new()));
        let mut reg = StubRegistry::with_builtins();
        install_framework_stubs(&mut reg, state.clone());
        let mut mem = GuestMemory::new();
        mem.map_region(0x1000, 0x1000);
        mem.map_region(wineglass_runtime::HEAP_BASE, 0x10_000);
        mem.write_u64(0x1100 + 32, 0x1200).unwrap();
        mem.write_u32(0x1200 + 8, 64).unwrap();
        mem.write_u64(0x1200 + 24, 0x1400).unwrap();
        mem.write_u64(0x1200 + 32, 0x1500).unwrap();
        mem.write_bytes(0x1400, b"TestSceneController\0").unwrap();
        mem.write_u32(0x1500, 24).unwrap();
        mem.write_u32(0x1504, 1).unwrap();
        mem.write_u64(0x1508, 0x1600).unwrap();
        mem.write_u64(0x1518, 0x1700).unwrap();
        mem.write_bytes(0x1600, b"init\0").unwrap();
        mem.write_bytes(0x1610, b"new\0").unwrap();
        state
            .lock()
            .unwrap()
            .guest_classes
            .insert("TestSceneController".into(), 0x1100);
        let outcome = reg.dispatch(
            "objc_msgSend",
            [0x1100, 0x1610, 0, 0, 0, 0, 0, 0],
            0,
            0,
            0,
            &mut mem,
        );
        let Some(StubOutcome::CallGuestWithArgs(imp, args)) = outcome else {
            panic!("new didn't invoke the guest initializer: {outcome:?}");
        };
        assert_eq!(imp, 0x1700);
        assert_eq!(mem.read_u64(args[0]).unwrap(), 0x1100);
        assert_eq!(mem.read_bytes(args[0] + 8, 56).unwrap(), [0; 56]);
        let s = state.lock().unwrap();
        assert_eq!(s.objc.object_class(args[0]), Some("TestSceneController"));
        assert_eq!(s.objc.selector_name(args[1]), Some("init"));
    }

    #[test]
    fn swift_indexed_class_new_and_alloc_init_invoke_native_initializer() {
        let state = Arc::new(Mutex::new(FrameworkState::new()));
        let mut reg = StubRegistry::with_builtins();
        install_framework_stubs(&mut reg, state.clone());
        let mut mem = GuestMemory::new();
        mem.map_region(0x1000, 0x1000);
        mem.map_region(wineglass_runtime::HEAP_BASE, 0x10_000);
        let class = 0x1100;
        let name = "_TtC7Fixture6Logger";
        mem.write_u64(class + 32, 0x1200).unwrap();
        mem.write_u32(0x1200 + 8, 16).unwrap();
        mem.write_u64(0x1200 + 24, 0x1400).unwrap();
        mem.write_u64(0x1200 + 32, 0x1500).unwrap();
        mem.write_bytes(0x1400, b"_TtC7Fixture6Logger\0").unwrap();
        // Relative method table (indirect selector-reference form), as used
        // by a Swift class exposing -init to Objective-C.
        mem.write_u32(0x1500, 0x8000000c).unwrap();
        mem.write_u32(0x1504, 1).unwrap();
        for (off, target) in [(0x1508u64, 0x1580u64), (0x150c, 0x1608), (0x1510, 0x1700)] {
            mem.write_u32(off, (target as i64 - off as i64) as u32)
                .unwrap();
        }
        mem.write_u64(0x1580, 0x1600).unwrap();
        mem.write_bytes(0x1600, b"init\0").unwrap();
        mem.write_bytes(0x1608, b"@16@0:8\0").unwrap();
        mem.write_bytes(0x1618, b"new\0").unwrap();
        state
            .lock()
            .unwrap()
            .guest_classes
            .insert(name.into(), class);
        assert_eq!(
            state.lock().unwrap().objc.lookup_guest_imp(name, "init"),
            None
        );
        for (symbol, args) in [
            ("objc_msgSend", [class, 0x1618, 0, 0, 0, 0, 0, 0]),
            ("objc_alloc_init", [class, 0, 0, 0, 0, 0, 0, 0]),
            ("objc_opt_new", [class, 0, 0, 0, 0, 0, 0, 0]),
        ] {
            let outcome = reg.dispatch(symbol, args, 0, 0, 0, &mut mem);
            let Some(StubOutcome::CallGuestWithArgs(imp, args)) = outcome else {
                panic!("{symbol} skipped indexed Swift initializer: {outcome:?}");
            };
            assert_eq!(imp, 0x1700);
            assert_eq!(mem.read_u64(args[0]).unwrap(), class);
            assert_eq!(mem.read_u64(args[0] + 8).unwrap(), 0);
            let g = state.lock().unwrap();
            assert_eq!(g.objc.object_class(args[0]), Some(name));
            assert_eq!(g.objc.selector_name(args[1]), Some("init"));
            assert_eq!(g.objc.lookup_guest_imp(name, "init"), None);
        }
        let Some(StubOutcome::Return(allocated)) = reg.dispatch(
            "objc_alloc",
            [class, 0, 0, 0, 0, 0, 0, 0],
            0,
            0,
            0,
            &mut mem,
        ) else {
            panic!("plain alloc unexpectedly invoked init")
        };
        assert_eq!(mem.read_u64(allocated).unwrap(), class);
        assert_eq!(mem.read_u64(allocated + 8).unwrap(), 0);
    }

    #[test]
    fn inherited_alloc_with_nil_zone_allocates_guest_ivars_and_respects_override() {
        let state = Arc::new(Mutex::new(FrameworkState::new()));
        let mut reg = StubRegistry::with_builtins();
        install_framework_stubs(&mut reg, state.clone());
        let mut mem = GuestMemory::new();
        mem.map_region(0x1000, 0x1000);
        mem.map_region(wineglass_runtime::HEAP_BASE, 0x10_000);
        let class = 0x1100;
        let meta = 0x1300;
        mem.write_u64(class, meta).unwrap();
        mem.write_u64(class + 32, 0x1200).unwrap();
        mem.write_u32(0x1200 + 8, 1024).unwrap();
        mem.write_u64(0x1200 + 24, 0x1400).unwrap();
        mem.write_bytes(0x1400, b"TestCopyOptions\0").unwrap();
        let selector = {
            let mut s = state.lock().unwrap();
            s.guest_classes.insert("TestCopyOptions".into(), class);
            s.objc.intern_selector("allocWithZone:")
        };
        let mut send = |zone| {
            reg.dispatch(
                "objc_msgSend",
                [class, selector, zone, 0, 0, 0, 0, 0],
                0,
                0,
                0,
                &mut mem,
            )
        };
        let Some(StubOutcome::Return(obj)) = send(0) else {
            panic!("nil-zone allocation")
        };
        assert_ne!(obj, 0);
        let bump = state.lock().unwrap().guest_instance_bump;
        assert!(!matches!(send(0x18), Some(StubOutcome::Return(id)) if id != 0));
        assert_eq!(state.lock().unwrap().guest_instance_bump, bump);
        // A guest class-method override must still receive the original call.
        state
            .lock()
            .unwrap()
            .guest_method_replacements
            .insert((meta, "allocWithZone:".into()), 0x1700);
        assert_eq!(send(0), Some(StubOutcome::CallGuest(0x1700)));
        assert_eq!(state.lock().unwrap().guest_instance_bump, bump);
        drop(send);
        assert_eq!(mem.read_u64(obj).unwrap(), class);
        assert_eq!(mem.read_bytes(obj + 8, 1016).unwrap(), vec![0; 1016]);
        assert_eq!(
            state.lock().unwrap().objc.object_class(obj),
            Some("TestCopyOptions")
        );
    }

    #[test]
    fn nslog_stub_records_message() {
        let state = Arc::new(Mutex::new(FrameworkState::new()));
        let mut reg = StubRegistry::with_builtins();
        install_framework_stubs(&mut reg, state.clone());
        let mut mem = GuestMemory::new();
        mem.map_region(0x1000, 0x1000);
        mem.write_bytes(0x1000, b"hello log\0").unwrap();
        let out = reg
            .dispatch("_NSLog", [0x1000, 0, 0, 0, 0, 0, 0, 0], 0, 0, 0, &mut mem)
            .unwrap();
        assert_eq!(out, StubOutcome::Return(0));
        let g = state.lock().unwrap();
        assert_eq!(g.last_nslog.as_deref(), Some("[NSLog] hello log"));
    }

    #[test]
    fn objc_get_class_roundtrip() {
        let state = Arc::new(Mutex::new(FrameworkState::new()));
        let mut reg = StubRegistry::with_builtins();
        install_framework_stubs(&mut reg, state.clone());
        let mut mem = GuestMemory::new();
        mem.map_region(0x1000, 0x1000);
        mem.write_bytes(0x1000, b"UILabel\0").unwrap();
        let out = reg
            .dispatch(
                "objc_getClass",
                [0x1000, 0, 0, 0, 0, 0, 0, 0],
                0,
                0,
                0,
                &mut mem,
            )
            .unwrap();
        assert!(matches!(out, StubOutcome::Return(v) if v != 0));
    }

    #[test]
    fn stack_view_and_constraints_compute_frames() {
        let mut st = FrameworkState::new();
        let stack = st.objc.alloc_object("UIStackView");
        {
            let sv = st.ensure_view(stack).unwrap();
            sv.frame = Rect {
                x: 16.0,
                y: 400.0,
                width: 358.0,
                height: 80.0,
            };
            sv.stack_axis = 0; // horizontal
            sv.stack_spacing = 10.0;
        }
        let mut btns = Vec::new();
        for _ in 0..4 {
            let b = st.objc.alloc_object("UIButton");
            st.ensure_view(b);
            st.views.get_mut(&stack).unwrap().arranged_subviews.push(b);
            st.views.get_mut(&stack).unwrap().subviews.push(b);
            btns.push(b);
        }
        st.solve_layout();
        // (358 - 3*10) / 4 = 82.0 width each
        assert!((st.views[&btns[0]].frame.width - 82.0).abs() < 0.01);
        assert!((st.views[&btns[1]].frame.x - 92.0).abs() < 0.01);
        assert!((st.views[&btns[3]].frame.x - 276.0).abs() < 0.01);
        assert_eq!(sf_symbol_fallback_glyph("delete.left"), "âŒ«");
        assert_eq!(sf_symbol_fallback_glyph("list.bullet"), "â‰¡");
    }

    #[test]
    fn swift_runtime_arc_and_once_stubs() {
        let state = Arc::new(Mutex::new(FrameworkState::new()));
        let mut reg = StubRegistry::with_builtins();
        install_framework_stubs(&mut reg, state);
        let mut mem = GuestMemory::new();
        mem.map_region(0x2000, 0x1000);
        assert_eq!(
            reg.dispatch(
                "swift_retain",
                [0xDEAD, 0, 0, 0, 0, 0, 0, 0],
                0,
                0,
                0,
                &mut mem
            ),
            Some(StubOutcome::Return(0xDEAD))
        );
        assert_eq!(
            reg.dispatch(
                "swift_release",
                [0xDEAD, 0, 0, 0, 0, 0, 0, 0],
                0,
                0,
                0,
                &mut mem
            ),
            Some(StubOutcome::Return(0))
        );
        assert_eq!(
            reg.dispatch(
                "swift_once",
                [0x2000, 0x1_0000_4000, 0, 0, 0, 0, 0, 0],
                0,
                0,
                0,
                &mut mem
            ),
            Some(StubOutcome::CallGuest(0x1_0000_4000))
        );
        // Second call sees token != 0 and skips initializer.
        assert_eq!(
            reg.dispatch(
                "swift_once",
                [0x2000, 0x1_0000_4000, 0, 0, 0, 0, 0, 0],
                0,
                0,
                0,
                &mut mem
            ),
            Some(StubOutcome::Return(0))
        );
    }
}

/// Bind an optional surface-compatible Vulkan producer only to the live guest worker.
pub fn set_live_resident_gpu(
    presenter: Option<std::sync::Arc<wineglass_graphics::resident_present::SharedPresentGpu>>,
) {
    metal::set_live_resident_gpu(presenter.clone());
    gles::set_live_resident_gpu(presenter);
}
