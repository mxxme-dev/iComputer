//! Explicit guest-local StoreKit request handling; never contacts Apple or
//! manufactures products, prices, transactions, purchases or entitlements.
//! Normally StoreKit remains unavailable. The opt-in offline storefront
//! contains zero items and completes queries against that local inventory.
use super::{foundation_json, FrameworkState};
use std::collections::{HashMap, HashSet, VecDeque};
use wineglass_runtime::stubs::{StubArgs, StubOutcome};

const MAX_REQUESTS: usize = 1024;
const MAX_PENDING: usize = 256;
const FAILURE_SELECTOR: &str = "request:didFailWithError:";
const RESPONSE_SELECTOR: &str = "productsRequest:didReceiveResponse:";
const FINISH_SELECTOR: &str = "requestDidFinish:";

#[derive(Clone, Debug)]
struct Request {
    identifiers: u64,
    delegate: u64,
    started: bool,
    cancelled: bool,
}

#[derive(Clone, Debug, Default)]
pub(super) struct State {
    local_empty: bool,
    requests: HashMap<u64, Request>,
    errors: HashSet<u64>,
    responses: HashMap<u64, (u64, u64)>,
    pending: VecDeque<(u64, u64, [u64; 4])>,
}

impl State {
    pub(super) fn from_env() -> Self {
        Self {
            local_empty: std::env::var_os("WINEGLASS_OFFLINE_STORE").as_deref()
                == Some(std::ffi::OsStr::new("1")),
            ..Default::default()
        }
    }
}

fn imp(g: &FrameworkState, delegate: u64, sel: &str) -> Option<u64> {
    g.objc
        .object_class(delegate)
        .and_then(|cls| g.objc.lookup_guest_imp(cls, sel))
}

pub(super) fn class_message(_g: &FrameworkState, class: &str, sel: &str) -> Option<u64> {
    // No purchases are possible in this runtime. In particular, even when
    // the local query provider is enabled there is no payment queue backend.
    (class == "SKPaymentQueue" && sel == "canMakePayments").then_some(0)
}

pub(super) fn message(
    g: &mut FrameworkState,
    r: u64,
    sel: &str,
    a: &StubArgs,
) -> Option<StubOutcome> {
    use StubOutcome::Return;
    if sel == "domain" && g.storekit_offline.errors.contains(&r) {
        return Some(Return(g.ns_string("SKErrorDomain".into())));
    }
    if let Some(&(products, invalid)) = g.storekit_offline.responses.get(&r) {
        return match sel {
            "products" => Some(Return(products)),
            "invalidProductIdentifiers" => Some(Return(invalid)),
            _ => None,
        };
    }
    if g.objc.object_class(r) != Some("SKProductsRequest") {
        return None;
    }
    match sel {
        "initWithProductIdentifiers:" => {
            let ids = a.args[2];
            if ids == 0
                || !matches!(g.objc.object_class(ids), Some("NSSet" | "NSMutableSet"))
                || g.storekit_offline.requests.len() >= MAX_REQUESTS
            {
                return Some(Return(0));
            }
            g.storekit_offline.requests.insert(
                r,
                Request {
                    identifiers: ids,
                    delegate: 0,
                    started: false,
                    cancelled: false,
                },
            );
            Some(Return(r))
        }
        "setDelegate:" => {
            let req = g.storekit_offline.requests.get_mut(&r)?;
            req.delegate = a.args[2];
            Some(Return(0))
        }
        "delegate" => Some(Return(g.storekit_offline.requests.get(&r)?.delegate)),
        "cancel" => {
            g.storekit_offline.requests.get_mut(&r)?.cancelled = true;
            g.storekit_offline
                .pending
                .retain(|(request, _, _)| *request != r);
            Some(Return(0))
        }
        "start" => {
            let req = g.storekit_offline.requests.get_mut(&r)?;
            if req.started || req.cancelled {
                return Some(Return(0));
            }
            req.started = true;
            let (delegate, ids) = (req.delegate, req.identifiers);
            if g.storekit_offline.pending.len() + 2 > MAX_PENDING {
                eprintln!("[wineglass:storekit] request callback queue full");
                return Some(Return(0));
            }
            if g.offline && g.storekit_offline.local_empty {
                // In the explicitly selected local inventory no products exist.
                // All known requested keys are therefore unlisted in that local
                // inventory, without asserting anything about Apple's catalog.
                if let (Some(product_imp), Some(keys)) = (
                    imp(g, delegate, RESPONSE_SELECTOR),
                    foundation_json::set_values(g, ids),
                ) {
                    let products = g.objc.alloc_object("NSArray");
                    g.arrays.insert(products, Vec::new());
                    let unavailable = g.objc.alloc_object("NSArray");
                    let all = keys
                        .into_iter()
                        .map(|key| g.ns_string(key))
                        .collect::<Vec<_>>();
                    let count = all.len();
                    g.arrays.insert(unavailable, all);
                    let response = g.objc.alloc_object("SKProductsResponse");
                    g.storekit_offline
                        .responses
                        .insert(response, (products, unavailable));
                    let sel = g.objc.intern_selector(RESPONSE_SELECTOR);
                    g.storekit_offline.pending.push_back((
                        r,
                        product_imp,
                        [delegate, sel, r, response],
                    ));
                    if let Some(finish) = imp(g, delegate, FINISH_SELECTOR) {
                        let sel = g.objc.intern_selector(FINISH_SELECTOR);
                        g.storekit_offline
                            .pending
                            .push_back((r, finish, [delegate, sel, r, 0]));
                    }
                    eprintln!("[wineglass:storekit] local empty storefront query: 0 products, {count} unlisted local identifiers; purchases disabled");
                    return Some(Return(0));
                }
                eprintln!("[wineglass:storekit] unsupported local query; reporting unavailable");
            }
            let Some(failure_imp) = imp(g, delegate, FAILURE_SELECTOR) else {
                eprintln!("[wineglass:storekit] no delegate failure callback for products request");
                return Some(Return(0));
            };
            let selector = g.objc.intern_selector(FAILURE_SELECTOR);
            let error = g.objc.alloc_object("NSError");
            g.errors
                .insert(error, (0, "StoreKit is unavailable in this runtime".into()));
            g.storekit_offline.errors.insert(error);
            g.storekit_offline
                .pending
                .push_back((r, failure_imp, [delegate, selector, r, error]));
            eprintln!("[wineglass:storekit] queued unavailable products request failure");
            Some(Return(0))
        }
        _ => None,
    }
}

impl FrameworkState {
    /// Select the explicitly local empty catalog. It works only while offline.
    pub fn set_local_empty_storefront(&mut self, enabled: bool) {
        self.storekit_offline.local_empty = enabled;
    }
    /// Drain request callbacks after the guest's start method has returned.
    pub fn take_storekit_work(&mut self) -> Vec<(u64, [u64; 4])> {
        self.storekit_offline
            .pending
            .drain(..)
            .map(|(_, imp, args)| (imp, args))
            .collect()
    }
}
