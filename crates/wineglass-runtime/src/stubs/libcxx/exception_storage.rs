//! Guest storage for constructing and releasing Darwin arm64 primary exceptions.
use super::super::cxx_primary::Primaries;
use super::{stub_handler, HeapState, StubOutcome, StubRegistry};
use std::sync::{Arc, Mutex};

pub(super) fn install(reg: &mut StubRegistry, heap: &Arc<Mutex<HeapState>>) {
    let owned = Arc::new(Mutex::new(Primaries::new(Arc::clone(heap))));
    reg.cxx_primaries = Some(Arc::clone(&owned));
    let alloc = Arc::clone(&owned);
    reg.register(
        "__cxa_allocate_exception",
        stub_handler(move |args, mem, _| {
            let size = args.args[0];
            match alloc.lock().unwrap().allocate(mem, size) {
                Some(object) => StubOutcome::Return(object),
                None => {
                    // Same guest termination status as abort(); never return nullptr.
                    eprintln!(
                        "[wineglass:stub] __cxa_allocate_exception({size}) out of storage at {:#x}",
                        args.call_site
                    );
                    StubOutcome::Exit(134)
                }
            }
        }),
    );
    reg.register(
        "__cxa_free_exception",
        stub_handler(move |args, _, _| {
            let object = args.args[0];
            if object == 0 || owned.lock().unwrap().free_unthrown(object) {
                StubOutcome::Return(0)
            } else {
                // In particular, do not release an ordinary heap allocation or an
                // exception whose unwinder/catch handler still owns the storage.
                eprintln!(
                    "[wineglass:stub] __cxa_free_exception: object {object:#x} not in construction"
                );
                StubOutcome::Exit(134)
            }
        }),
    );
}
