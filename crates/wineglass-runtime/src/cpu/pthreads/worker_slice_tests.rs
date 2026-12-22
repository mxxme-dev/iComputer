//! Differential tests run the same instructions and quotas with only worker batching toggled.
use super::*;
use crate::{
    memory::GuestMemory,
    stubs::{ResolvedImport, StubRegistry},
};

const ENTRY: u64 = 0x1040;
const STUB: u64 = 0x1800;
const MEM: u64 = 0x1200;
fn build(fast: bool, words: &[u32], op: Option<&str>) -> Machine {
    let mut mem = GuestMemory::new();
    mem.map_region(0x1000, 0x1000);
    for (i, &w) in words.iter().enumerate() {
        mem.write_u32(ENTRY + 4 * i as u64, w).unwrap();
    }
    let imports = op
        .into_iter()
        .map(|name| ResolvedImport {
            name: name.into(),
            library: None,
            stub_addr: STUB,
            known: true,
        })
        .collect();
    let mut m = Machine::new(
        CpuState::new(0x1000, 0),
        mem,
        StubRegistry::with_builtins(),
        imports,
    );
    m.fast_instruction_slice = true;
    m.fast_worker_slice = fast;
    m
}
fn spawn(m: &mut Machine, out: u64, arg: u64) -> u64 {
    m.pthread_call("pthread_create", [out, 0, ENTRY, arg, 0, 0, 0, 0], 0x1000)
        .unwrap();
    assert_eq!(m.cpu.x[0], 0);
    m.memory.read_u64(out).unwrap()
}
fn eq_state(a: &Machine, b: &Machine) {
    assert_eq!(a.steps, b.steps);
    assert_eq!(format!("{:?}", a.cpu), format!("{:?}", b.cpu));
    assert_eq!(a.threads.ready, b.threads.ready);
    assert_eq!(a.threads.blocked.generation, b.threads.blocked.generation);
    assert_eq!(
        a.threads.workers.keys().collect::<Vec<_>>(),
        b.threads.workers.keys().collect::<Vec<_>>()
    );
    for (id, w) in &a.threads.workers {
        assert_eq!(
            format!("{:?}", w.cpu),
            format!("{:?}", b.threads.workers[id].cpu)
        );
        assert_eq!(w.result, b.threads.workers[id].result);
    }
    assert_eq!(a.memory.read_bytes(MEM, 32), b.memory.read_bytes(MEM, 32));
}

#[test]
fn worker_slice_exact_two_worker_quanta_and_code_refetch() {
    // ldr x2,[x0]; add x2,x2,#1; str x2,[x0]; b entry
    let words = [0xf9400002, 0x91000442, 0xf9000002, 0x17fffffd];
    let mut a = build(false, &words, None);
    let mut b = build(true, &words, None);
    for m in [&mut a, &mut b] {
        spawn(m, 0x1100, MEM);
        spawn(m, 0x1108, MEM + 8);
    }
    for q in 0..6 {
        if q == 2 {
            for m in [&mut a, &mut b] {
                m.memory.write_u32(ENTRY + 4, 0x91000842).unwrap();
            }
        }
        a.pump_pthreads().unwrap();
        b.pump_pthreads().unwrap();
        eq_state(&a, &b);
        assert_eq!(a.steps, (q + 1) * 2048);
    }
    assert_eq!(a.memory.read_u64(MEM).unwrap(), 2560);
    assert_eq!(a.memory.read_u64(MEM + 8).unwrap(), 2560);
}

#[test]
fn worker_slice_charges_zero_step_import_one_slot() {
    let bl = 0x94000000 | ((STUB - ENTRY) / 4) as u32;
    // One BL, the stub (0 retired instructions), one B per cycle.
    let mut a = build(false, &[bl, 0x17ffffff], Some("_pthread_self"));
    let mut b = build(true, &[bl, 0x17ffffff], Some("_pthread_self"));
    let id = spawn(&mut a, 0x1100, 0);
    assert_eq!(spawn(&mut b, 0x1100, 0), id);
    a.pump_pthreads().unwrap();
    b.pump_pthreads().unwrap();
    eq_state(&a, &b);
    let ctx = a.threads.workers[&id].cpu.as_ref().unwrap();
    assert_eq!((a.steps, ctx.pc, ctx.x[0]), (1365, ENTRY + 4, id));
}

#[test]
fn worker_slice_parks_immediately_at_import_and_wakes_normally() {
    // Preserve LR; BL pthread_mutex_lock; set x4 marker; RET x19.
    let bl = 0x94000000 | ((STUB - (ENTRY + 4)) / 4) as u32;
    let words = [0xaa1e03f3, bl, 0xd2800544, 0xd65f0260];
    let mut a = build(false, &words, Some("_pthread_mutex_lock"));
    let mut b = build(true, &words, Some("_pthread_mutex_lock"));
    for m in [&mut a, &mut b] {
        for call in ["pthread_mutex_init", "pthread_mutex_lock"] {
            m.pthread_call(call, [MEM, 0, 0, 0, 0, 0, 0, 0], 0x1000)
                .unwrap();
            assert_eq!(m.cpu.x[0], 0);
        }
        let id = spawn(m, 0x1100, MEM);
        m.pump_pthreads().unwrap();
        assert!(m.threads.waiting(id));
        assert!(m.threads.ready.is_empty());
        assert_eq!(m.steps, 2);
        let cpu = m.threads.workers[&id].cpu.as_ref().unwrap();
        assert_eq!((cpu.pc, cpu.x[4]), (ENTRY + 8, 0));
    }
    eq_state(&a, &b);
    for m in [&mut a, &mut b] {
        m.pthread_call("pthread_mutex_unlock", [MEM, 0, 0, 0, 0, 0, 0, 0], 0x1000)
            .unwrap();
        m.pump_pthreads().unwrap();
        assert_eq!(m.steps, 4);
    }
    eq_state(&a, &b);
}

#[test]
fn worker_slice_native_calls_once_and_main_block_never_runs() {
    let words = [0x94000008, 0x14000000];
    let mut a = build(false, &words, None);
    let mut b = build(true, &words, None);
    for m in [&mut a, &mut b] {
        spawn(m, 0x1100, 0);
        m.native_block = Some((ENTRY + 4, 1, |_, _| {
            panic!("main-only translation ran on worker")
        }));
        m.native_calls = Some((
            vec![ENTRY],
            Box::new(|_, cpu, mem| {
                let x = mem.read_u64(MEM).unwrap();
                mem.write_u64(MEM, x + 1).unwrap();
                cpu.x[5] = cpu.x[30];
                true
            }),
        ));
        // At a registered BL the specialized core must stop before any actual dispatch.
        let saved = m.cpu.pc;
        m.cpu.pc = ENTRY;
        assert_eq!(m.try_unobserved_core::<true>(1).unwrap(), 0);
        m.cpu.pc = saved;
        assert_eq!(m.memory.read_u64(MEM).unwrap(), 0);
        m.pump_pthreads().unwrap();
        assert_eq!(m.steps, 2048);
        assert_eq!(m.memory.read_u64(MEM).unwrap(), 1);
    }
    eq_state(&a, &b);
}

#[test]
fn worker_slice_full_error_parity_and_context_restoration() {
    for words in [
        &[0xaa1f03fe, 0xd65f03c0][..],
        &[0xf9400002][..],
        &[0x14000bf0][..],
    ] {
        // Null return; unmapped LDR; a branch to an unmapped instruction fetch.
        let mut a = build(false, words, None);
        let mut b = build(true, words, None);
        for m in [&mut a, &mut b] {
            spawn(m, 0x1100, 0);
        }
        let erra = a.pump_pthreads().unwrap_err();
        let errb = b.pump_pthreads().unwrap_err();
        assert_eq!(erra, errb);
        assert!(matches!(erra, ExecError::GuestWorkerFault { .. }));
        eq_state(&a, &b);
    }
}

#[test]
fn worker_slice_observers_stay_on_scalar_path() {
    let mut m = build(true, &[0x14000000], None);
    m.cpu.pc = ENTRY;
    m.set_instruction_observer(Some(|_, _| {}));
    assert_eq!(m.try_unobserved_core::<true>(12).unwrap(), 0);
    m.set_instruction_observer(None);
    m.trace = true;
    assert_eq!(m.try_unobserved_core::<true>(12).unwrap(), 0);
    assert_eq!((m.steps, m.cpu.pc), (0, ENTRY));
}
