//! Exercise real framework registry and the delayed guest main queue.
use std::sync::{Arc, Mutex};
use wineglass_frameworks::{install_framework_stubs, FrameworkState};
use wineglass_runtime::{stubs::StubOutcome, GuestMemory, ResolvedImport, StubRegistry};

#[test]
fn dispatch_after_copies_stack_block_and_runs_only_when_due() {
    let state = Arc::new(Mutex::new(FrameworkState::new()));
    let mut reg = StubRegistry::new();
    install_framework_stubs(&mut reg, state.clone());
    reg.set_resolved_imports(&[ResolvedImport {
        name: "__dispatch_main_q".into(),
        library: None,
        stub_addr: 0x9000,
        known: true,
    }]);
    let mut mem = GuestMemory::new();
    mem.map_region(0x1000, 0x1000);
    // ABI layout: invoke at +16, descriptor at +24, first capture at +32.
    mem.write_u64(0x1110, 0x2000).unwrap();
    mem.write_u64(0x1118, 0x1200).unwrap();
    mem.write_u64(0x1120, 0x3344).unwrap();
    mem.write_u64(0x1208, 40).unwrap();
    let send = |reg: &mut StubRegistry, mem: &mut GuestMemory, when, queue, block| {
        assert_eq!(
            reg.dispatch(
                "_dispatch_after",
                [when, queue, block, 0, 0, 0, 0, 0],
                0,
                0,
                0,
                mem
            ),
            Some(StubOutcome::Return(0))
        );
    };
    let future = wineglass_host::monotonic_nanos().saturating_add(5_000_000_000);
    send(&mut reg, &mut mem, future, 0x9000, 0x1100);
    send(&mut reg, &mut mem, u64::MAX, 0x9000, 0x1100);
    send(&mut reg, &mut mem, 0, 0x8888, 0x1100);
    send(&mut reg, &mut mem, 0, 0x9000, 0);
    assert!(state.lock().unwrap().take_main_work().is_empty());
    send(&mut reg, &mut mem, 0, 0x9000, 0x1100);
    // The guest may reuse its stack before the next host loop iteration.
    mem.write_u64(0x1120, 0).unwrap();
    let work = state.lock().unwrap().take_main_work();
    assert_eq!(work.len(), 1);
    assert_eq!(work[0].0.imp, 0x2000);
    let bytes = work[0].1.as_ref().unwrap();
    assert_eq!(
        u64::from_le_bytes(bytes[32..40].try_into().unwrap()),
        0x3344
    );
    assert!(state.lock().unwrap().take_main_work().is_empty());
}
