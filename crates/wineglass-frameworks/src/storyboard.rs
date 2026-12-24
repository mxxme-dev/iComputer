//! Bounded NIBArchive reader and storyboard navigation subset.
//! Resolves actual archived controller classes, child relationships and push segues.
//! Unsupported archive types are rejected rather than guessed.
use super::*;
use wineglass_runtime::stubs::{GuestCallback, GuestCallbackResult, StubArgs};

#[derive(Debug, Clone)]
enum Value {
    Ref(usize),
    Data(Vec<u8>),
    Other,
}
#[derive(Debug, Clone)]
struct Object {
    class: String,
    values: Vec<(String, Value)>,
}
struct Archive(Vec<Object>);
struct Reader<'a> {
    data: &'a [u8],
    pos: usize,
}
impl<'a> Reader<'a> {
    fn take(&mut self, n: usize) -> Option<&'a [u8]> {
        let end = self.pos.checked_add(n)?;
        let out = self.data.get(self.pos..end)?;
        self.pos = end;
        Some(out)
    }
    fn var(&mut self) -> Option<usize> {
        let mut v = 0usize;
        for shift in (0..35).step_by(7) {
            let b = self.take(1)?[0];
            v |= usize::from(b & 127) << shift;
            if b & 128 != 0 {
                return Some(v);
            }
        }
        None
    }
}
impl Archive {
    fn parse(d: &[u8]) -> Option<Self> {
        if !d.starts_with(b"NIBArchive") || d.len() > 8 * 1024 * 1024 {
            return None;
        }
        let h = (0..10)
            .map(|i| {
                Some(u32::from_le_bytes(d.get(10 + i * 4..14 + i * 4)?.try_into().ok()?) as usize)
            })
            .collect::<Option<Vec<_>>>()?;
        if h[0] != 1
            || h[1] != 10
            || [h[2], h[4], h[6], h[8]].iter().any(|&v| v > 65536)
            || !(50 <= h[3] && h[3] <= h[5] && h[5] <= h[7] && h[7] <= h[9] && h[9] <= d.len())
        {
            return None;
        }
        let mut r = Reader {
            data: &d[..h[7]],
            pos: h[5],
        };
        let mut keys = Vec::new();
        for _ in 0..h[4] {
            let len = r.var()?;
            keys.push(std::str::from_utf8(r.take(len)?).ok()?.to_owned());
        }
        let mut r = Reader { data: d, pos: h[9] };
        let mut classes = Vec::new();
        for _ in 0..h[8] {
            let len = r.var()?;
            let extras = r.var()?;
            r.take(extras.checked_mul(4)?)?;
            classes.push(
                std::str::from_utf8(r.take(len)?)
                    .ok()?
                    .trim_end_matches('\0')
                    .to_owned(),
            );
        }
        let mut r = Reader {
            data: &d[..h[9]],
            pos: h[7],
        };
        let mut values = Vec::new();
        for _ in 0..h[6] {
            let key = keys.get(r.var()?)?.clone();
            let ty = r.take(1)?[0];
            let val = match ty {
                10 => {
                    let i = u32::from_le_bytes(r.take(4)?.try_into().ok()?) as usize;
                    if i >= h[2] {
                        return None;
                    }
                    Value::Ref(i)
                }
                8 => {
                    let n = r.var()?;
                    Value::Data(r.take(n)?.to_vec())
                }
                0 | 1 | 2 | 3 | 6 | 7 => {
                    r.take(match ty {
                        0 => 1,
                        1 => 2,
                        2 | 6 => 4,
                        _ => 8,
                    })?;
                    Value::Other
                }
                4 | 5 | 9 => Value::Other,
                _ => return None,
            };
            values.push((key, val));
        }
        let mut r = Reader {
            data: &d[..h[5]],
            pos: h[3],
        };
        let mut objects = Vec::new();
        for _ in 0..h[2] {
            let class = classes.get(r.var()?)?.clone();
            let start = r.var()?;
            let n = r.var()?;
            objects.push(Object {
                class,
                values: values.get(start..start.checked_add(n)?)?.to_vec(),
            });
        }
        Some(Self(objects))
    }
    fn reference(&self, i: usize, k: &str) -> Option<usize> {
        self.0.get(i)?.values.iter().find_map(|(key, v)| match v {
            Value::Ref(j) if key == k => Some(*j),
            _ => None,
        })
    }
    fn string(&self, i: usize, k: &str) -> Option<String> {
        let obj = self.0.get(self.reference(i, k)?)?;
        obj.values.iter().find_map(|(key, v)| match v {
            Value::Data(b) if key == "NS.bytes" => String::from_utf8(b.clone()).ok(),
            _ => None,
        })
    }
    fn array(&self, i: usize, k: &str) -> Vec<usize> {
        self.reference(i, k)
            .and_then(|j| self.0.get(j))
            .map(|o| {
                o.values
                    .iter()
                    .filter_map(|(k, v)| match v {
                        Value::Ref(j) if k == "UINibEncoderEmptyKey" => Some(*j),
                        _ => None,
                    })
                    .collect()
            })
            .unwrap_or_default()
    }
    fn swapped(&self, i: usize) -> Option<String> {
        (self.0.get(i)?.class == "UIClassSwapper")
            .then(|| self.string(i, "UIClassName"))
            .flatten()
    }
    fn root(&self) -> Option<usize> {
        self.0
            .iter()
            .enumerate()
            .find_map(|(i, _)| self.swapped(i).map(|_| i))
    }
}
#[derive(Debug, Clone)]
struct Scene {
    board: u64,
    nav: u64,
    segues: HashMap<String, String>,
}
#[derive(Debug, Default, Clone)]
pub(super) struct State {
    boards: HashMap<u64, String>,
    scenes: HashMap<u64, Scene>,
    stacks: HashMap<u64, Vec<u64>>,
    loaded: std::collections::HashSet<u64>,
    glk_links: HashMap<u64, [u64; 2]>,
    glk_contexts: HashMap<u64, u64>,
}
type Call = (u64, [u64; 8]);
fn chain(calls: Vec<Call>, result: u64) -> StubOutcome {
    fn next(calls: Arc<Vec<Call>>, i: usize, result: u64) -> GuestCallbackResult {
        if let Some(&(imp, args)) = calls.get(i) {
            GuestCallbackResult::Call(GuestCallback::new(imp, args, move |_, _| {
                next(calls.clone(), i + 1, result)
            }))
        } else {
            GuestCallbackResult::Return(result)
        }
    }
    match next(Arc::new(calls), 0, result) {
        GuestCallbackResult::Call(c) => StubOutcome::GuestCallback(c),
        _ => StubOutcome::Return(result),
    }
}
fn method(g: &mut FrameworkState, obj: u64, name: &str, arg: u64) -> Option<Call> {
    let imp = g.objc.lookup_guest_imp(g.objc.object_class(obj)?, name)?;
    Some((imp, [obj, g.objc.intern_selector(name), arg, 0, 0, 0, 0, 0]))
}
fn safe_name(n: &str) -> bool {
    !n.is_empty()
        && n.len() < 256
        && n.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_-.".contains(&b))
        && n != "."
        && n != ".."
}
fn instantiate(
    g: &mut FrameworkState,
    mem: &mut GuestMemory,
    a: &StubArgs,
    board: u64,
    name: &str,
    nav: u64,
) -> Option<(u64, Vec<Call>)> {
    if !safe_name(name) {
        return None;
    }
    let path = g.storyboards.boards.get(&board)?.clone();
    let data = g
        .container
        .as_ref()?
        .files
        .get(&format!("{path}/{name}.nib"))?;
    let ar = Archive::parse(data)?;
    let root = ar.root()?;
    let mut calls = Vec::new();
    let mut seen = std::collections::HashSet::new();
    let obj = make_controller(
        g, mem, a, &ar, root, board, nav, &path, &mut calls, &mut seen,
    )?;
    Some((obj, calls))
}
fn make_controller(
    g: &mut FrameworkState,
    mem: &mut GuestMemory,
    a: &StubArgs,
    ar: &Archive,
    i: usize,
    board: u64,
    nav: u64,
    path: &str,
    calls: &mut Vec<Call>,
    seen: &mut std::collections::HashSet<usize>,
) -> Option<u64> {
    if seen.len() >= 32 || !seen.insert(i) {
        return None;
    }
    let class = ar.swapped(i)?;
    if !g.guest_classes.contains_key(&class) && g.objc.class_info(&class).is_none() {
        return None;
    }
    let obj = allocate_objc_instance(g, mem, &a.addr_names, &class)?;
    let children = ar.array(i, "UIViewControllers");
    let is_nav = !children.is_empty();
    let nav = if is_nav { obj } else { nav };
    let segues = ar
        .array(i, "UIStoryboardSegueTemplates")
        .into_iter()
        .filter_map(|j| {
            Some((
                ar.string(j, "UIIdentifier")?,
                ar.string(j, "UIDestinationViewControllerIdentifier")?,
            ))
        })
        .collect();
    g.storyboards
        .scenes
        .insert(obj, Scene { board, nav, segues });
    if let Some(nib) = ar.string(i, "UINibName").filter(|s| safe_name(s)) {
        let view_archive = g
            .container
            .as_ref()?
            .files
            .get(&format!("{path}/{nib}.nib"))
            .and_then(|d| Archive::parse(d))?;
        let root = view_archive.root()?;
        let class = view_archive.swapped(root)?;
        if class == "GLKView" {
            g.objc.register_class("GLKView", Some("UIView"), vec![]);
        }
        let view = allocate_objc_instance(g, mem, &a.addr_names, &class)?;
        let (w, h) = g.screen();
        if let Some(v) = g.ensure_view(view) {
            v.frame = Rect {
                x: 0.,
                y: 0.,
                width: w as f32,
                height: h as f32,
            };
        }
        if class == "GLKView" {
            let layer = g.objc.alloc_object("CAEAGLLayer");
            g.layers.insert(layer, view);
            g.eagl_layers.insert(layer);
        }
        g.vc_views.insert(obj, view);
    }
    // A real NSCoder is not implemented yet; only controllers with no coder
    // dependency can use this subset. Invoke their guest initializer if present.
    if let Some(c) = method(g, obj, "initWithCoder:", 0).or_else(|| method(g, obj, "init", 0)) {
        calls.push(c);
    }
    if let Some(c) = method(g, obj, "awakeFromNib", 0) {
        calls.push(c);
    }
    if is_nav {
        let mut stack = Vec::new();
        for child in children {
            stack.push(make_controller(
                g, mem, a, ar, child, board, nav, path, calls, seen,
            )?);
        }
        g.storyboards.stacks.insert(obj, stack);
    }
    eprintln!("[wineglass:storyboard] decoded {class} -> {obj:#x}");
    Some(obj)
}
pub(super) fn class_message(
    g: &mut FrameworkState,
    class: &str,
    sel: &str,
    a: &StubArgs,
    mem: &GuestMemory,
) -> Option<StubOutcome> {
    if class != "UIStoryboard" || sel != "storyboardWithName:bundle:" {
        return None;
    }
    let name = bundle_file_manager::path_string(g, a, mem, a.args[2])
        .map(|s| s.into_owned())
        .unwrap_or_default();
    let path = format!("{name}.storyboardc");
    eprintln!("[wineglass:storyboard] requested {name:?} from bundle");
    if !safe_name(&name)
        || !g
            .container
            .as_ref()
            .is_some_and(|c| c.files.contains_key(&format!("{path}/Info.plist")))
    {
        return Some(StubOutcome::Return(0));
    }
    let id = g.objc.alloc_object("UIStoryboard");
    g.storyboards.boards.insert(id, path);
    Some(StubOutcome::Return(id))
}
fn appear(g: &mut FrameworkState, obj: u64, calls: &mut Vec<Call>) {
    if let Some(view) = g
        .vc_views
        .get(&obj)
        .copied()
        .filter(|v| g.objc.object_class(*v) == Some("GLKView"))
    {
        if !g.storyboards.glk_links.contains_key(&obj) {
            let update = g.objc.alloc_object("CADisplayLink");
            let draw = g.objc.alloc_object("CADisplayLink");
            for (id, sel) in [(update, "update"), (draw, "glkView:drawInRect:")] {
                if g.objc
                    .lookup_guest_imp(g.objc.object_class(obj).unwrap_or(""), sel)
                    .is_some()
                {
                    g.display_links.insert(
                        id,
                        display_link::Link {
                            target: obj,
                            selector: sel.into(),
                            run_loop: Some(view),
                            mode: 0,
                            paused: false,
                            fps: 60,
                            due: None,
                            timestamp: 0.,
                        },
                    );
                }
            }
            g.storyboards.glk_links.insert(obj, [update, draw]);
            eprintln!("[wineglass:glk] scheduled controller update/draw callbacks");
        }
    }
    if g.storyboards.loaded.insert(obj) {
        if let Some(c) = method(g, obj, "viewDidLoad", 0) {
            calls.push(c);
        }
    }
    for sel in ["viewWillAppear:", "viewDidAppear:"] {
        if let Some(c) = method(g, obj, sel, 0) {
            calls.push(c);
        }
    }
}
fn show_top(g: &mut FrameworkState, nav: u64) {
    if let Some(top) = g
        .storyboards
        .stacks
        .get(&nav)
        .and_then(|s| s.last())
        .copied()
    {
        if let Some(&v) = g.vc_views.get(&top) {
            if let Some(&n) = g.vc_views.get(&nav) {
                if let Some(view) = g.ensure_view(n) {
                    view.subviews = vec![v];
                    let (width, height) = (view.frame.width, view.frame.height);
                    if let Some(child) = g.ensure_view(v) {
                        child.frame = Rect {
                            x: 0.,
                            y: 0.,
                            width,
                            height,
                        };
                    }
                }
            }
        }
    }
}
pub(super) fn is_glk_controller(g: &FrameworkState, obj: u64) -> bool {
    g.storyboards.glk_links.contains_key(&obj)
}
pub(super) fn is_scene(g: &FrameworkState, obj: u64) -> bool {
    g.storyboards.scenes.contains_key(&obj)
}
pub(super) fn active_controller(g: &FrameworkState, obj: u64) -> u64 {
    g.storyboards
        .stacks
        .get(&obj)
        .and_then(|s| s.last())
        .copied()
        .unwrap_or(obj)
}
pub(super) fn root_loaded(g: &mut FrameworkState, obj: u64) -> Option<StubOutcome> {
    if !g.storyboards.scenes.contains_key(&obj) {
        return None;
    }
    // UIKit lays out the key window and navigation container before
    // delivering appearance callbacks, including in the headless runner.
    g.prepare_scene_layout();
    let mut calls = Vec::new();
    appear(g, obj, &mut calls);
    if let Some(top) = g
        .storyboards
        .stacks
        .get(&obj)
        .and_then(|s| s.last())
        .copied()
    {
        show_top(g, obj);
        appear(g, top, &mut calls);
    }
    Some(chain(calls, 0))
}
pub(super) fn instance_message(
    g: &mut FrameworkState,
    receiver: u64,
    sel: &str,
    a: &StubArgs,
    mem: &mut GuestMemory,
) -> Option<StubOutcome> {
    if let Some(path) = g.storyboards.boards.get(&receiver).cloned() {
        let info = g
            .container
            .as_ref()?
            .files
            .get(&format!("{path}/Info.plist"))?;
        let info = plist::Value::from_reader(std::io::Cursor::new(info.as_slice())).ok()?;
        let dict = info.as_dictionary()?;
        let id = match sel {
            "instantiateInitialViewController" => dict
                .get("UIStoryboardDesignatedEntryPointIdentifier")?
                .as_string()?
                .to_owned(),
            "instantiateViewControllerWithIdentifier:" => {
                bundle_file_manager::path_string(g, a, mem, a.args[2])?.into_owned()
            }
            _ => return None,
        };
        let name = dict
            .get("UIViewControllerIdentifiersToNibNames")?
            .as_dictionary()?
            .get(&id)?
            .as_string()?;
        return Some(
            instantiate(g, mem, a, receiver, name, 0)
                .map_or(StubOutcome::Return(0), |(obj, calls)| chain(calls, obj)),
        );
    }
    if g.objc.object_class(receiver) == Some("GLKView") {
        match sel {
            "setContext:" => {
                if g.eagl_contexts.contains_key(&a.args[2]) {
                    g.storyboards.glk_contexts.insert(receiver, a.args[2]);
                }
                return Some(StubOutcome::Return(0));
            }
            "context" => {
                return Some(StubOutcome::Return(
                    g.storyboards
                        .glk_contexts
                        .get(&receiver)
                        .copied()
                        .unwrap_or(0),
                ))
            }
            "drawableWidth" | "drawableHeight" => {
                let v = g.views.get(&receiver)?;
                let scale = g.display_scale();
                return Some(StubOutcome::Return(
                    (if sel == "drawableWidth" {
                        v.frame.width
                    } else {
                        v.frame.height
                    } as f64
                        * scale) as u64,
                ));
            }
            _ => {}
        }
    }
    if let Some(ids) = g.storyboards.glk_links.get(&receiver).copied() {
        match sel {
            "setPreferredFramesPerSecond:" => {
                let fps = (a.args[2] as u32).clamp(1, 60);
                for id in ids {
                    if let Some(l) = g.display_links.get_mut(&id) {
                        l.set_fps(fps);
                    }
                }
                return Some(StubOutcome::Return(0));
            }
            "preferredFramesPerSecond" | "framesPerSecond" => {
                return Some(StubOutcome::Return(
                    g.display_links
                        .get(&ids[0])
                        .or_else(|| g.display_links.get(&ids[1]))
                        .map_or(0, |l| l.fps as u64),
                ))
            }
            "setPaused:" => {
                for id in ids {
                    if let Some(l) = g.display_links.get_mut(&id) {
                        l.paused = a.args[2] != 0;
                        l.due = None;
                    }
                }
                return Some(StubOutcome::Return(0));
            }
            "isPaused" => {
                return Some(StubOutcome::Return(u64::from(
                    g.display_links
                        .get(&ids[0])
                        .or_else(|| g.display_links.get(&ids[1]))
                        .is_some_and(|l| l.paused),
                )))
            }
            "timeSinceLastUpdate" => {
                return Some(StubOutcome::ReturnFloat(
                    (1.0 / f64::from(g.display_links.get(&ids[0]).map_or(60, |l| l.fps))).to_bits(),
                ))
            }
            _ => {}
        }
    }
    let scene = g.storyboards.scenes.get(&receiver)?.clone();
    match sel {
        "storyboard" => Some(StubOutcome::Return(scene.board)),
        "navigationController" => Some(StubOutcome::Return(if scene.nav == receiver {
            0
        } else {
            scene.nav
        })),
        "topViewController" | "visibleViewController" => Some(StubOutcome::Return(
            g.storyboards
                .stacks
                .get(&receiver)
                .and_then(|s| s.last())
                .copied()
                .unwrap_or(0),
        )),
        "viewControllers" => {
            let items = g.storyboards.stacks.get(&receiver)?.clone();
            let arr = g.objc.alloc_object("NSArray");
            g.arrays.insert(arr, items);
            Some(StubOutcome::Return(arr))
        }
        "setNavigationBarHidden:animated:" => Some(StubOutcome::Return(0)),
        "performSegueWithIdentifier:sender:" => {
            let name = bundle_file_manager::path_string(g, a, mem, a.args[2])
                .map(|s| s.into_owned())
                .unwrap_or_default();
            let dest = scene.segues.get(&name)?;
            if scene.nav == 0
                || g.storyboards
                    .stacks
                    .get(&scene.nav)
                    .is_none_or(|s| s.len() >= 32)
            {
                return Some(StubOutcome::Return(0));
            }
            let Some((obj, mut calls)) = instantiate(g, mem, a, scene.board, dest, scene.nav)
            else {
                return Some(StubOutcome::Return(0));
            };
            if let Some(c) = method(g, receiver, "viewWillDisappear:", 0) {
                calls.push(c);
            }
            g.storyboards.stacks.get_mut(&scene.nav)?.push(obj);
            show_top(g, scene.nav);
            appear(g, obj, &mut calls);
            if let Some(c) = method(g, receiver, "viewDidDisappear:", 0) {
                calls.push(c);
            }
            eprintln!("[wineglass:storyboard] push segue {name:?} -> {dest:?}");
            Some(chain(calls, 0))
        }
        _ => None,
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn rejects_truncated_malformed_archives() {
        assert!(Archive::parse(b"NIBArchive").is_none());
        let mut d = vec![0; 50];
        d[..10].copy_from_slice(b"NIBArchive");
        assert!(Archive::parse(&d).is_none());
        assert!(!safe_name("../escape"));
    }
}
