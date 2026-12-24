//! Guest-local NSURLConnection failure callbacks. The offline mode never
//! issues a network request or fabricates a successful response.
use super::*;
use std::collections::{HashSet, VecDeque};

#[derive(Debug, Default, Clone)]
pub(super) struct State {
    connections: HashMap<u64, (u64, bool)>,
    pending: VecDeque<(u64, [u64; 4])>,
    errors: HashSet<u64>,
}
fn enqueue(g: &mut FrameworkState, id: u64) {
    let Some((delegate, started)) = g.connection_offline.connections.get_mut(&id) else {
        return;
    };
    if *started {
        return;
    }
    *started = true;
    let delegate = *delegate;
    let selector = "connection:didFailWithError:";
    let Some(imp) = g
        .objc
        .object_class(delegate)
        .and_then(|c| g.objc.lookup_guest_imp(c, selector))
    else {
        return;
    };
    if g.connection_offline.pending.len() >= 256 {
        return;
    }
    let error = g.objc.alloc_object("NSError");
    g.errors.insert(
        error,
        (
            -1009,
            "The Internet connection appears to be offline.".into(),
        ),
    );
    g.connection_offline.errors.insert(error);
    let sel = g.objc.intern_selector(selector);
    g.connection_offline
        .pending
        .push_back((imp, [delegate, sel, id, error]));
    eprintln!("[wineglass:connection] queued offline failure callback");
}
pub(super) fn message(
    g: &mut FrameworkState,
    r: u64,
    sel: &str,
    a: &wineglass_runtime::stubs::StubArgs,
) -> Option<StubOutcome> {
    if sel == "domain" && g.connection_offline.errors.contains(&r) {
        return Some(StubOutcome::Return(g.ns_string("NSURLErrorDomain".into())));
    }
    if !g.offline || g.objc.object_class(r) != Some("NSURLConnection") {
        return None;
    }
    match sel {
        "initWithRequest:delegate:" | "initWithRequest:delegate:startImmediately:" => {
            if g.connection_offline.connections.len() >= 1024
                || !g.requests.contains_key(&a.args[2])
            {
                return Some(StubOutcome::Return(0));
            }
            g.connection_offline
                .connections
                .insert(r, (a.args[3], false));
            if sel == "initWithRequest:delegate:" || a.args[4] != 0 {
                enqueue(g, r)
            }
            Some(StubOutcome::Return(r))
        }
        "start" => {
            enqueue(g, r);
            Some(StubOutcome::Return(0))
        }
        "cancel" => {
            g.connection_offline.connections.remove(&r);
            g.connection_offline
                .pending
                .retain(|(_, args)| args[2] != r);
            Some(StubOutcome::Return(0))
        }
        _ => None,
    }
}
impl FrameworkState {
    pub fn take_connection_work(&mut self) -> Vec<(u64, [u64; 4])> {
        self.connection_offline.pending.drain(..).collect()
    }
}
