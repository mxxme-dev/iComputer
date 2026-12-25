//! UIKit's launch-to-foreground transition, independent of application content.
//! The caller observes completion of didFinish and invokes the prepared IMP
//! on the guest worker without holding the framework lock.
use super::FrameworkState;

const BECAME_ACTIVE: &str = "applicationDidBecomeActive:";
const WILL_RESIGN_ACTIVE: &str = "applicationWillResignActive:";
const DID_ENTER_BACKGROUND: &str = "applicationDidEnterBackground:";

/// Which UIApplicationDelegate launch signature was actually invoked.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum UIKitLaunchReturn {
    /// application:didFinishLaunchingWithOptions: returns an Objective-C BOOL.
    Bool,
    /// Legacy applicationDidFinishLaunching: does not produce a status value.
    Void,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(u64)]
pub enum UIKitApplicationState {
    Active = 0,
    Inactive = 1,
    Background = 2,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct UIKitActivationCall {
    pub imp: u64,
    /// Objective-C register arguments: delegate, _cmd, UIApplication.
    pub args: [u64; 3],
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
enum Stage {
    #[default]
    Initial,
    Launching(UIKitLaunchReturn),
    Rejected,
    Finished {
        key_window: Option<u64>,
    },
    Active,
    ClosingInactive,
    ClosingBackground,
}

#[derive(Clone, Copy, Debug)]
pub struct UIKitSceneConnection {
    pub init: Option<UIKitActivationCall>,
    pub imp: u64,
    pub args: [u64; 5],
}

#[derive(Clone, Copy, Debug)]
struct ConnectedScene {
    scene: u64,
    delegate: u64,
    session: u64,
    options: u64,
    connected: bool,
}

fn manifest_delegate(data: &[u8]) -> Option<String> {
    let value = plist::Value::from_reader(std::io::Cursor::new(data)).ok()?;
    let configurations = value
        .as_dictionary()?
        .get("UIApplicationSceneManifest")?
        .as_dictionary()?
        .get("UISceneConfigurations")?
        .as_dictionary()?
        .get("UIWindowSceneSessionRoleApplication")?
        .as_array()?;
    // Support the application role's single default configuration.
    // Multiple alternatives require the app's configuration selection callback.
    if configurations.len() != 1 {
        return None;
    }
    Some(
        configurations[0]
            .as_dictionary()?
            .get("UISceneDelegateClassName")?
            .as_string()?
            .to_owned(),
    )
}

#[derive(Clone, Debug, Default)]
pub(super) struct ApplicationLifecycle {
    application: Option<u64>,
    delegate: Option<u64>,
    stage: Stage,
    scene: Option<ConnectedScene>,
}

impl FrameworkState {
    /// The app singleton returned by sharedApplication and passed to the
    /// same delegate for both the launch and activation callbacks.
    pub fn shared_uikit_application(&mut self) -> u64 {
        if let Some(app) = self.application_lifecycle.application {
            return app;
        }
        let app = self.objc.alloc_object("UIApplication");
        self.application_lifecycle.application = Some(app);
        app
    }

    pub fn uikit_application_state(&self, receiver: u64) -> Option<UIKitApplicationState> {
        (self.application_lifecycle.application == Some(receiver)).then_some(
            match self.application_lifecycle.stage {
                Stage::Active => UIKitApplicationState::Active,
                Stage::ClosingBackground => UIKitApplicationState::Background,
                _ => UIKitApplicationState::Inactive,
            },
        )
    }

    pub fn uikit_application_delegate(&self, receiver: u64) -> Option<u64> {
        if self.application_lifecycle.application == Some(receiver) {
            self.application_lifecycle.delegate
        } else {
            None
        }
    }

    /// Called only when UIKitMain has selected and is about to invoke a real
    /// guest launch delegate method. Both handles must belong to this state.
    pub fn record_uikit_launch(
        &mut self,
        application: u64,
        delegate: u64,
        launch_return: UIKitLaunchReturn,
    ) -> bool {
        let state = &self.application_lifecycle;
        if state.stage != Stage::Initial
            || state
                .application
                .is_some_and(|registered| registered != application)
            || application == delegate
            || !self.is_uikit_kind(application, "UIApplication")
            || self.objc.object_class(delegate).is_none()
        {
            return false;
        }
        self.application_lifecycle.application = Some(application);
        self.application_lifecycle.delegate = Some(delegate);
        self.application_lifecycle.stage = Stage::Launching(launch_return);
        true
    }

    /// Record the actual launch delegate's return, after successful execution.
    /// Do not feed this an unrelated process exit code or interpreter fault.
    pub fn complete_uikit_launch(&mut self, callback_return: u64) -> bool {
        let Stage::Launching(style) = self.application_lifecycle.stage else {
            return false;
        };
        // AArch64 BOOL is returned in the low byte. Higher register bits are
        // not part of the delegate's result.
        if style == UIKitLaunchReturn::Bool && (callback_return as u8) == 0 {
            self.application_lifecycle.stage = Stage::Rejected;
            return false;
        }
        let key_window = self
            .key_window
            .filter(|&window| self.is_uikit_kind(window, "UIWindow"));
        self.application_lifecycle.stage = Stage::Finished { key_window };
        true
    }

    pub(super) fn has_declared_scene_manifest(&self) -> bool {
        self.container
            .as_ref()
            .and_then(|c| c.files.get("Info.plist"))
            .and_then(|p| manifest_delegate(p.as_slice()))
            .is_some()
    }

    /// Connect a scene only when the app actually declares one and the
    /// UIApplicationDelegate completed launch successfully.
    pub fn prepare_scene_connection(
        &mut self,
        mem: &mut wineglass_runtime::GuestMemory,
    ) -> Option<UIKitSceneConnection> {
        if !matches!(self.application_lifecycle.stage, Stage::Finished { .. })
            || self.application_lifecycle.scene.is_some()
        {
            return None;
        }
        let raw = self.container.as_ref()?.files.get("Info.plist")?;
        let name = manifest_delegate(raw.as_slice()).or_else(|| {
            eprintln!("[wineglass:uikit] no supported scene manifest");
            None
        })?;
        eprintln!(
            "[wineglass:uikit] scene manifest delegate {name}, indexed={}",
            self.guest_classes.contains_key(&name)
        );
        if !self.guest_classes.contains_key(&name) {
            return None;
        }
        let delegate =
            super::allocate_objc_instance(self, mem, &std::collections::HashMap::new(), &name)
                .or_else(|| {
                    eprintln!("[wineglass:uikit] scene delegate allocation failed");
                    None
                })?;
        let selector = "scene:willConnectToSession:options:";
        let imp = self.objc.lookup_guest_imp(&name, selector).or_else(|| {
            eprintln!("[wineglass:uikit] scene delegate has no {selector} IMP");
            None
        })?;
        let sid = self.objc.intern_selector(selector);
        let init = self
            .objc
            .lookup_guest_imp(&name, "init")
            .map(|imp| UIKitActivationCall {
                imp,
                args: [delegate, self.objc.intern_selector("init"), 0],
            });
        let scene = self.objc.alloc_object("UIWindowScene");
        let session = self.objc.alloc_object("UISceneSession");
        let options = self.objc.alloc_object("UISceneConnectionOptions");
        let list = self.objc.alloc_object("NSArray");
        self.arrays.insert(list, vec![scene]);
        self.scene_list = Some(list);
        self.application_lifecycle.scene = Some(ConnectedScene {
            scene,
            delegate,
            session,
            options,
            connected: false,
        });
        Some(UIKitSceneConnection {
            init,
            imp,
            args: [delegate, sid, scene, session, options],
        })
    }

    pub fn complete_scene_connection(&mut self) -> Option<UIKitActivationCall> {
        let scene = self.application_lifecycle.scene.as_mut()?;
        if scene.connected {
            return None;
        }
        scene.connected = true;
        self.application_lifecycle.stage = Stage::Finished {
            key_window: self
                .key_window
                .filter(|&w| self.is_uikit_kind(w, "UIWindow")),
        };
        self.scene_delegate_call("sceneWillEnterForeground:")
    }

    /// Scene activation is defined by the connected foreground scene, not by
    /// a preexisting UIWindow. A scene delegate can create its window here.
    pub fn prepare_scene_initial_activation(
        &mut self,
        foreground: bool,
    ) -> Option<UIKitActivationCall> {
        if !foreground
            || !matches!(self.application_lifecycle.stage, Stage::Finished { .. })
            || !self
                .application_lifecycle
                .scene
                .is_some_and(|s| s.connected)
        {
            return None;
        }
        self.application_lifecycle.stage = Stage::Active;
        self.scene_delegate_call("sceneDidBecomeActive:")
    }

    pub fn refresh_scene_key_window(&mut self) {
        if self
            .application_lifecycle
            .scene
            .is_some_and(|s| s.connected)
            && matches!(self.application_lifecycle.stage, Stage::Finished { .. })
        {
            self.application_lifecycle.stage = Stage::Finished {
                key_window: self
                    .key_window
                    .filter(|&w| self.is_uikit_kind(w, "UIWindow")),
            };
        }
    }

    fn scene_delegate_call(&mut self, selector: &str) -> Option<UIKitActivationCall> {
        let scene = self.application_lifecycle.scene.filter(|s| s.connected)?;
        let class = self.objc.object_class(scene.delegate)?;
        let imp = self.objc.lookup_guest_imp(class, selector)?;
        Some(UIKitActivationCall {
            imp,
            args: [
                scene.delegate,
                self.objc.intern_selector(selector),
                scene.scene,
            ],
        })
    }

    pub(super) fn is_scene_property(&self, receiver: u64, selector: &str) -> bool {
        self.application_lifecycle.scene.is_some_and(|s| {
            (receiver == s.scene
                && matches!(
                    selector,
                    "delegate" | "session" | "activationState" | "windows"
                ))
                || (receiver == s.options
                    && matches!(
                        selector,
                        "URLContexts" | "userActivities" | "shortcutItem" | "notificationResponse"
                    ))
        })
    }
    pub(super) fn scene_property(&mut self, receiver: u64, selector: &str) -> Option<u64> {
        let s = self.application_lifecycle.scene?;
        if receiver == s.scene {
            match selector {
                "delegate" => Some(s.delegate),
                "session" => Some(s.session),
                "activationState" => Some(match self.application_lifecycle.stage {
                    Stage::Active => 0,
                    Stage::ClosingBackground => 2,
                    _ => 1,
                }),
                "windows" => {
                    let list = self.objc.alloc_object("NSArray");
                    self.arrays.insert(
                        list,
                        self.scene_windows
                            .iter()
                            .filter_map(|(&w, &scene)| (scene == s.scene).then_some(w))
                            .collect(),
                    );
                    Some(list)
                }
                _ => None,
            }
        } else if receiver == s.options {
            match selector {
                "URLContexts" | "userActivities" => {
                    let list = self.objc.alloc_object("NSSet");
                    self.arrays.insert(list, vec![]);
                    Some(list)
                }
                "shortcutItem" | "notificationResponse" => Some(0),
                _ => None,
            }
        } else {
            None
        }
    }

    /// Transition one successfully launched, foreground app to Active. The
    /// window must match the one established at launch completion and still
    /// be the registered key window. No observer/surface peek can activate it.
    ///
    /// None also covers a valid activation whose delegate has no optional
    /// callback: UIKit state changes regardless of whether an IMP exists.
    pub fn prepare_application_did_become_active(
        &mut self,
        expected_key_window: u64,
        foreground: bool,
    ) -> Option<UIKitActivationCall> {
        if !foreground {
            return None;
        }
        let Stage::Finished {
            key_window: Some(launch_window),
        } = self.application_lifecycle.stage
        else {
            return None;
        };
        if expected_key_window != launch_window
            || self.key_window != Some(launch_window)
            || !self.is_uikit_kind(launch_window, "UIWindow")
        {
            return None;
        }
        if self
            .application_lifecycle
            .scene
            .is_some_and(|s| s.connected)
        {
            self.application_lifecycle.stage = Stage::Active;
            return self.scene_delegate_call("sceneDidBecomeActive:");
        }
        let app = self.application_lifecycle.application?;
        let delegate = self.application_lifecycle.delegate?;
        let class = self.objc.object_class(delegate)?;
        let imp = self.objc.lookup_guest_imp(class, BECAME_ACTIVE);
        // Commit before dispatch so applicationState is Active during the
        // callback. Never rerun a callback after a partial guest-side failure.
        self.application_lifecycle.stage = Stage::Active;
        let imp = imp?;
        let selector = self.objc.intern_selector(BECAME_ACTIVE);
        Some(UIKitActivationCall {
            imp,
            args: [delegate, selector, app],
        })
    }

    /// Start a real active guest's one-shot window-close transition. Prepare
    /// the delegate call under the framework lock; invoke its IMP after drop.
    pub fn prepare_application_will_resign_active(&mut self) -> Option<UIKitActivationCall> {
        if self.application_lifecycle.stage != Stage::Active {
            return None;
        }
        self.application_lifecycle.stage = Stage::ClosingInactive;
        if self
            .application_lifecycle
            .scene
            .is_some_and(|s| s.connected)
        {
            return self.scene_delegate_call("sceneWillResignActive:");
        }
        self.prepare_close_delegate_call(WILL_RESIGN_ACTIVE)
    }

    /// May follow resign even when that delegate method was absent. The
    /// application reports Background before handing control to its delegate.
    pub fn prepare_application_did_enter_background(&mut self) -> Option<UIKitActivationCall> {
        if self.application_lifecycle.stage != Stage::ClosingInactive {
            return None;
        }
        self.application_lifecycle.stage = Stage::ClosingBackground;
        if self
            .application_lifecycle
            .scene
            .is_some_and(|s| s.connected)
        {
            return self.scene_delegate_call("sceneDidEnterBackground:");
        }
        self.prepare_close_delegate_call(DID_ENTER_BACKGROUND)
    }

    fn prepare_close_delegate_call(&mut self, selector: &str) -> Option<UIKitActivationCall> {
        let app = self.application_lifecycle.application?;
        let delegate = self.application_lifecycle.delegate?;
        let class = self.objc.object_class(delegate)?;
        let imp = self.objc.lookup_guest_imp(class, selector)?;
        let selector = self.objc.intern_selector(selector);
        Some(UIKitActivationCall {
            imp,
            args: [delegate, selector, app],
        })
    }

    fn is_uikit_kind(&self, object: u64, base: &str) -> bool {
        self.objc
            .object_class(object)
            .is_some_and(|class| self.objc.is_subclass_of(class, base))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use wineglass_runtime::{CpuState, GuestMemory, Machine, StubRegistry};

    const DELEGATE: u64 = 0x1100;
    const IMP: u64 = 0x1800;

    fn fixture(has_imp: bool) -> (FrameworkState, u64, u64) {
        let mut state = FrameworkState::new();
        let app = state.shared_uikit_application();
        let class = state
            .objc
            .register_class("FixtureUIKitDelegate", Some("NSObject"), Vec::new());
        state.objc.alloc_object_at(DELEGATE, "FixtureUIKitDelegate");
        if has_imp {
            let cmd = state.objc.intern_selector(BECAME_ACTIVE);
            assert!(state.objc.add_method(class, cmd, IMP));
        }
        let window = state.objc.alloc_object("UIWindow");
        state.key_window = Some(window);
        (state, app, window)
    }

    #[test]
    fn activation_reuses_real_app_and_delegate_handles_and_runs_once() {
        let (mut state, app, window) = fixture(true);
        assert!(state.record_uikit_launch(app, DELEGATE, UIKitLaunchReturn::Bool));
        assert_eq!(state.shared_uikit_application(), app);
        assert_eq!(state.uikit_application_delegate(app), Some(DELEGATE));
        assert_eq!(state.uikit_application_delegate(window), None);
        assert_eq!(
            state.uikit_application_state(app),
            Some(UIKitApplicationState::Inactive)
        );
        assert_eq!(state.uikit_application_state(window), None);
        assert!(state
            .prepare_application_did_become_active(window, true)
            .is_none());
        assert!(state.complete_uikit_launch(1));
        assert!(state
            .prepare_application_did_become_active(window, false)
            .is_none());
        assert_eq!(
            state.uikit_application_state(app),
            Some(UIKitApplicationState::Inactive)
        );
        let call = state
            .prepare_application_did_become_active(window, true)
            .unwrap();
        assert_eq!(call.imp, IMP);
        assert_eq!(call.args[0], DELEGATE);
        assert_eq!(state.objc.selector_name(call.args[1]), Some(BECAME_ACTIVE));
        assert_eq!(call.args[2], app);
        assert_eq!(
            state.uikit_application_state(app),
            Some(UIKitApplicationState::Active)
        );

        let mut mem = GuestMemory::new();
        mem.map_region(0x1000, 0x1000);
        // str x2,[x0,#8]; ret: the guest observes its real UIApplication.
        mem.write_u32(IMP, 0xf900_0402).unwrap();
        mem.write_u32(IMP + 4, 0xd65f_03c0).unwrap();
        let mut machine = Machine::new(CpuState::default(), mem, StubRegistry::new(), Vec::new());
        machine
            .call_guest_callback(call.imp, &call.args, &[], 12)
            .unwrap();
        assert_eq!(machine.memory.read_u64(DELEGATE + 8).unwrap(), app);
        assert!(state
            .prepare_application_did_become_active(window, true)
            .is_none());
    }

    #[test]
    fn false_result_and_wrong_window_never_activate() {
        let (mut state, app, window) = fixture(true);
        let wrong_app = state.objc.alloc_object("UIApplication");
        assert!(!state.record_uikit_launch(wrong_app, DELEGATE, UIKitLaunchReturn::Bool));
        assert!(state.record_uikit_launch(app, DELEGATE, UIKitLaunchReturn::Bool));
        assert!(!state.complete_uikit_launch(0x100)); // false low byte
        assert!(!state.complete_uikit_launch(1));
        assert!(state
            .prepare_application_did_become_active(window, true)
            .is_none());

        let (mut state, app, window) = fixture(true);
        assert!(state.record_uikit_launch(app, DELEGATE, UIKitLaunchReturn::Void));
        assert!(state.complete_uikit_launch(0)); // void has no BOOL result
        let other = state.objc.alloc_object("UIWindow");
        state.key_window = Some(other);
        assert!(state
            .prepare_application_did_become_active(other, true)
            .is_none());
        assert!(state
            .prepare_application_did_become_active(window, true)
            .is_none());
        assert_eq!(
            state.uikit_application_state(app),
            Some(UIKitApplicationState::Inactive)
        );
    }

    #[test]
    fn missing_key_window_or_optional_imp_is_not_fabricated() {
        let (mut state, app, window) = fixture(true);
        state.key_window = None;
        assert!(state.record_uikit_launch(app, DELEGATE, UIKitLaunchReturn::Bool));
        assert!(state.complete_uikit_launch(1));
        state.key_window = Some(window);
        assert!(state
            .prepare_application_did_become_active(window, true)
            .is_none());
        assert_eq!(
            state.uikit_application_state(app),
            Some(UIKitApplicationState::Inactive)
        );

        let (mut state, app, window) = fixture(false);
        assert!(state.record_uikit_launch(app, DELEGATE, UIKitLaunchReturn::Bool));
        assert!(state.complete_uikit_launch(1));
        assert!(state
            .prepare_application_did_become_active(window, true)
            .is_none());
        assert_eq!(
            state.uikit_application_state(app),
            Some(UIKitApplicationState::Active)
        );
        assert!(state
            .prepare_application_did_become_active(window, true)
            .is_none());
    }
    #[test]
    fn user_close_delivers_resign_then_background_once_with_the_same_application() {
        let (mut state, app, window) = fixture(false);
        let class = state.objc.class_handle("FixtureUIKitDelegate").unwrap();
        let resign = state.objc.intern_selector("applicationWillResignActive:");
        let background = state.objc.intern_selector("applicationDidEnterBackground:");
        assert!(state.objc.add_method(class, resign, IMP));
        assert!(state.objc.add_method(class, background, IMP + 0x20));
        assert!(state.record_uikit_launch(app, DELEGATE, UIKitLaunchReturn::Bool));
        assert!(state.complete_uikit_launch(1));
        assert!(state.prepare_application_did_enter_background().is_none());
        assert!(state.prepare_application_will_resign_active().is_none());
        state.prepare_application_did_become_active(window, true);
        let mut mem = GuestMemory::new();
        mem.map_region(0x1000, 0x1000);
        // Resign records the application/selector. Background then copies
        // the previously observed app and records its distinct selector.
        for (addr, words) in [
            (IMP, [0xf900_0402, 0xf900_0801, 0xd503_201f, 0xd65f_03c0]),
            (
                IMP + 0x20,
                [0xf940_0403, 0xf900_0c03, 0xf900_1001, 0xd65f_03c0],
            ),
        ] {
            for (i, word) in words.into_iter().enumerate() {
                mem.write_u32(addr + i as u64 * 4, word).unwrap();
            }
        }
        let mut machine = Machine::new(CpuState::default(), mem, StubRegistry::new(), Vec::new());
        let will = state.prepare_application_will_resign_active().unwrap();
        assert_eq!(will.args, [DELEGATE, resign, app]);
        assert_eq!(
            state.uikit_application_state(app),
            Some(UIKitApplicationState::Inactive)
        );
        machine
            .call_guest_callback(will.imp, &will.args, &[], 12)
            .unwrap();
        assert!(state.prepare_application_will_resign_active().is_none());
        let did = state.prepare_application_did_enter_background().unwrap();
        assert_eq!(did.args, [DELEGATE, background, app]);
        assert_eq!(
            state.uikit_application_state(app),
            Some(UIKitApplicationState::Background)
        );
        machine
            .call_guest_callback(did.imp, &did.args, &[], 12)
            .unwrap();
        assert_eq!(machine.memory.read_u64(DELEGATE + 8).unwrap(), app);
        assert_eq!(machine.memory.read_u64(DELEGATE + 16).unwrap(), resign);
        assert_eq!(machine.memory.read_u64(DELEGATE + 24).unwrap(), app);
        assert_eq!(machine.memory.read_u64(DELEGATE + 32).unwrap(), background);
        assert!(state.prepare_application_did_enter_background().is_none());
        assert!(state.prepare_application_will_resign_active().is_none());
        assert!(state
            .prepare_application_did_become_active(window, true)
            .is_none());
    }

    #[test]
    fn close_is_not_fabricated_for_failed_launch_and_missing_imp_still_changes_state() {
        let (mut state, app, _window) = fixture(false);
        assert!(state.record_uikit_launch(app, DELEGATE, UIKitLaunchReturn::Bool));
        assert!(!state.complete_uikit_launch(0));
        assert!(state.prepare_application_will_resign_active().is_none());
        assert!(state.prepare_application_did_enter_background().is_none());
        assert_eq!(
            state.uikit_application_state(app),
            Some(UIKitApplicationState::Inactive)
        );

        let (mut state, app, window) = fixture(false);
        assert!(state.record_uikit_launch(app, DELEGATE, UIKitLaunchReturn::Bool));
        assert!(state.complete_uikit_launch(1));
        state.prepare_application_did_become_active(window, true);
        assert!(state.prepare_application_will_resign_active().is_none());
        assert!(state.prepare_application_did_enter_background().is_none());
        assert_eq!(
            state.uikit_application_state(app),
            Some(UIKitApplicationState::Background)
        );
    }
}
