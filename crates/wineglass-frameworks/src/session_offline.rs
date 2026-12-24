//! Offline NSURLSession completion-handler adapter. No host requests, fake
//! responses, account state or consent decisions. Deliver NSURLErrorDomain.
use super::{objc_property, FrameworkState};
use std::collections::{HashMap, HashSet, VecDeque};
use wineglass_runtime::{
    stubs::{GuestCallback, GuestCallbackResult, StubArgs, StubOutcome},
    GuestMemory,
};
#[derive(Debug, Clone)]
struct Task {
    callback: Option<(u64, u64)>,
    error: u64,
}
#[derive(Debug, Default, Clone)]
pub(super) struct State {
    tasks: HashMap<u64, Task>,
    errors: HashSet<u64>,
    pending: VecDeque<(u64, u64, u64, u64)>,
}
pub(super) fn class_message(
    g: &mut FrameworkState,
    class: &str,
    sel: &str,
    a: &StubArgs,
) -> Option<StubOutcome> {
    if !g.offline {
        return None;
    }
    let obj = match (class, sel) {
        (
            "NSURLSessionConfiguration",
            "defaultSessionConfiguration" | "ephemeralSessionConfiguration",
        ) => g.objc.alloc_object("NSURLSessionConfiguration"),
        (
            "NSURLSession",
            "sessionWithConfiguration:" | "sessionWithConfiguration:delegate:delegateQueue:",
        ) => {
            if g.objc.object_class(a.args[2]) != Some("NSURLSessionConfiguration") {
                0
            } else {
                g.objc.alloc_object("NSURLSession")
            }
        }
        _ => return None,
    };
    Some(StubOutcome::Return(obj))
}
fn enqueue(g: &mut FrameworkState, r: u64, code: i64) {
    if g.session_offline.pending.len() >= 256 {
        return;
    }
    let Some((imp, bytes)) = g
        .session_offline
        .tasks
        .get_mut(&r)
        .and_then(|task| task.callback.take())
    else {
        return;
    };
    let err = g.objc.alloc_object("NSError");
    let description = if code == -999 {
        "The operation was cancelled."
    } else {
        "The Internet connection appears to be offline."
    };
    g.errors.insert(err, (code, description.into()));
    g.session_offline.errors.insert(err);
    if let Some(task) = g.session_offline.tasks.get_mut(&r) {
        task.error = err;
    }
    g.session_offline.pending.push_back((r, imp, bytes, err));
    eprintln!("[wineglass:session] queued offline completion status={code}");
}
pub(super) fn message(
    g: &mut FrameworkState,
    r: u64,
    sel: &str,
    a: &StubArgs,
    m: &mut GuestMemory,
) -> Option<StubOutcome> {
    use StubOutcome::Return;
    if !g.offline {
        return None;
    }
    if sel == "domain" && g.session_offline.errors.contains(&r) {
        return Some(Return(g.ns_string("NSURLErrorDomain".into())));
    }
    if g.objc.object_class(r) == Some("NSURLSession")
        && matches!(
            sel,
            "dataTaskWithRequest:completionHandler:" | "dataTaskWithURL:completionHandler:"
        )
    {
        let valid = if sel == "dataTaskWithRequest:completionHandler:" {
            g.requests.contains_key(&a.args[2])
        } else {
            g.urls.contains_key(&a.args[2])
        };
        if !valid || g.session_offline.tasks.len() >= 1024 {
            return Some(Return(0));
        }
        // A completion block escapes the call. Promote its captured blocks and
        // byref storage with the existing Blocks ABI copy helper, not a shallow
        // snapshot of stack addresses that can be stale by the next run-loop tick.
        let copy = match objc_property::copy_block(m, &a.addr_names, &g.block_copies, a.args[3]) {
            Ok(Some(copy)) => copy,
            _ => return Some(Return(0)),
        };
        let Some(imp) = m
            .read_u64(copy.object + 16)
            .ok()
            .filter(|v| *v != 0 && v & 3 == 0)
        else {
            return Some(Return(0));
        };
        let callback = (imp, copy.object);
        let id = g.objc.alloc_object("NSURLSessionDataTask");
        g.session_offline.tasks.insert(
            id,
            Task {
                callback: Some(callback),
                error: 0,
            },
        );
        if let Some(helper) = copy.helper {
            return Some(StubOutcome::GuestCallback(GuestCallback::new(
                helper,
                [copy.object, a.args[3], 0, 0, 0, 0, 0, 0],
                move |_, _| GuestCallbackResult::Return(id),
            )));
        }
        return Some(Return(id));
    }
    if !g.session_offline.tasks.contains_key(&r) {
        return None;
    }
    Some(match sel {
        "resume" => {
            enqueue(g, r, -1009);
            Return(0)
        }
        "cancel" => {
            enqueue(g, r, -999);
            Return(0)
        }
        "error" => Return(g.session_offline.tasks.get(&r)?.error),
        "response" | "data" => Return(0),
        _ => return None,
    })
}
impl FrameworkState {
    pub fn take_session_work(&mut self) -> Vec<(u64, u64, u64)> {
        self.session_offline
            .pending
            .drain(..)
            .map(|(_, imp, bytes, err)| (imp, bytes, err))
            .collect()
    }
}
