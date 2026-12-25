//! Offline-only Swift Network path snapshots and one initial monitor update.
//! No host network access and no fabricated connected status.
use super::{stub_handler, FrameworkState, GuestMemory, StubOutcome, StubRegistry};
use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
};
use wineglass_runtime::{HEAP_BASE, HEAP_SIZE};
const BASE: u64 = HEAP_BASE + HEAP_SIZE - 0x3000;
const PATH: u64 = BASE + 0x200;
const STATUS: u64 = BASE + 0x300;
const INTERFACE: u64 = BASE + 0x400;
const MONITOR: u64 = BASE + 0x500;
const SNAPSHOT: u64 = BASE + 0x580;
const TRAMPOLINE: u64 = BASE + 0x2500;
const UNSATISFIED: u32 = 1;
const STATUS_EQ_DESCRIPTOR: &str = "_$s7Network6NWPathV6StatusOSQAAMc";
const STATUS_EQ_TABLE: u64 = BASE + 0xb00;
const STATUS_EQ_CODE: u64 = BASE + 0x2600;
// Swift Equatable's sole requirement takes two indirect enum values. The
// modeled NWPath.Status has three payload-free cases represented by one byte;
// compare actual tags, rejecting any unmodeled payload rather than returning a
// constant offline result. AArch64: ldrb, validate both tags, cmp, cset, ret.
const STATUS_EQ_WORDS: [u32; 10] = [
    0x39400008, 0x39400029, 0x7100091f, 0x540000c8, 0x7100093f, 0x54000088, 0x6b09011f, 0x1a9f17e0,
    0xd65f03c0, 0xd4200000,
];
fn status_descriptor(a: &wineglass_runtime::stubs::StubArgs) -> Option<u64> {
    let mut identities = a
        .addr_names
        .iter()
        .filter_map(|(&p, n)| (n == STATUS_EQ_DESCRIPTOR).then_some(p));
    let p = identities.next()?;
    identities.next().is_none().then_some(p)
}
fn install_status_equatable(
    a: &wineglass_runtime::stubs::StubArgs,
    m: &mut GuestMemory,
) -> Option<()> {
    let descriptor = status_descriptor(a)?;
    for (i, w) in STATUS_EQ_WORDS.into_iter().enumerate() {
        m.write_u32(STATUS_EQ_CODE + 4 * i as u64, w).ok()?;
    }
    m.write_u64(STATUS_EQ_TABLE, descriptor).ok()?;
    m.write_u64(STATUS_EQ_TABLE + 8, STATUS_EQ_CODE).ok()?;
    Some(())
}
/// Exact imported SDK conformance, backed by the modeled one-byte enum ABI
/// and executable equality requirement. Not a generic fallback witness.
pub(super) fn status_equatable(
    a: &wineglass_runtime::stubs::StubArgs,
    m: &GuestMemory,
    descriptor: u64,
    metadata: u64,
) -> Option<u64> {
    if metadata != STATUS
        || descriptor != status_descriptor(a)?
        || m.read_u64(STATUS).ok()? != 0x201
        || m.read_u64(STATUS - 8).ok()? != STATUS + 0x1000
        || m.read_u64(STATUS + 0x1040).ok()? != 1
        || m.read_u64(STATUS + 0x1048).ok()? != 1
        || m.read_u32(STATUS + 0x1050).ok()? != 0x200000
        || m.read_u64(STATUS_EQ_TABLE).ok()? != descriptor
        || m.read_u64(STATUS_EQ_TABLE + 8).ok()? != STATUS_EQ_CODE
        || !STATUS_EQ_WORDS
            .iter()
            .enumerate()
            .all(|(i, w)| m.read_u32(STATUS_EQ_CODE + 4 * i as u64).ok() == Some(*w))
    {
        return None;
    }
    Some(STATUS_EQ_TABLE)
}

#[derive(Debug, Default, Clone)]
struct Monitor {
    handler: Option<(u64, u64)>,
    started: bool,
    delivered: bool,
    cancelled: bool,
}
#[derive(Debug, Default, Clone)]
pub(super) struct State {
    monitors: HashMap<u64, Monitor>,
}

fn install_value_metadata(mem: &mut GuestMemory, meta: u64, size: u64, is_enum: bool) {
    let vwt = meta + 0x1000;
    let code = meta + 0x2000;
    let (load, store) = if size == 1 {
        (0x39400028, 0x39000008)
    } else {
        (0xf9400028, 0xf9000008)
    };
    // copy, destroy/project, get enum tag, inject enum tag, unsupported operation.
    let words = [
        load, store, 0xd65f03c0, 0xd65f03c0, 0x39400000, 0xd65f03c0, 0x39000001, 0xd65f03c0,
        0xd4200000, 0x52800000, 0xd65f03c0,
    ];
    for (i, w) in words.iter().enumerate() {
        mem.write_u32(code + 4 * i as u64, *w).unwrap();
    }
    mem.write_u64(meta - 8, vwt).unwrap();
    mem.write_u64(meta, if is_enum { 0x201 } else { 0x200 })
        .unwrap();
    for (off, val) in [
        (0, code),
        (8, code + 12),
        (0x10, code),
        (0x18, code),
        (0x20, code),
        (0x28, code),
        (0x30, code + 36),
        (0x38, code + 32),
        (0x40, size),
        (0x48, size),
        (0x50, (size - 1) | if is_enum { 0x200000 } else { 0 }),
        (0x58, code + 16),
        (0x60, code + 12),
        (0x68, code + 24),
    ] {
        mem.write_u64(vwt + off, val).unwrap();
    }
}
fn install_monitor_metadata(mem: &mut GuestMemory) {
    mem.write_u64(MONITOR, 0).unwrap();
    mem.write_u32(MONITOR + 0x30, 32).unwrap();
    mem.write_u32(MONITOR + 0x34, 7).unwrap();
}
fn offline_snapshot(mem: &mut GuestMemory, dest: u64) -> StubOutcome {
    if mem.write_u64(dest, SNAPSHOT).is_err() {
        return StubOutcome::Exit(134);
    }
    StubOutcome::Return(0)
}
impl FrameworkState {
    /// Drain initial notifications exactly once, respecting cancellation before delivery.
    pub fn take_swift_path_work(&mut self, mem: &mut GuestMemory) -> Vec<(u64, [u64; 3])> {
        let mut work = Vec::new();
        for monitor in self.swift_network.monitors.values_mut() {
            if monitor.started && !monitor.cancelled && !monitor.delivered {
                if let Some((function, context)) = monitor.handler {
                    monitor.delivered = true;
                    // Save/restore Swift's context register x20 around the actual closure.
                    let code = [
                        0xa9bf7bf4, 0xaa0103f4, 0xaa0203f0, 0xd63f0200, 0xa8c17bf4, 0xd65f03c0,
                    ];
                    for (n, w) in code.iter().enumerate() {
                        mem.write_u32(TRAMPOLINE + n as u64 * 4, *w).unwrap();
                    }
                    mem.write_u64(SNAPSHOT, SNAPSHOT).unwrap();
                    work.push((TRAMPOLINE, [SNAPSHOT, context, function]));
                }
            }
        }
        work
    }
}
pub(super) fn install(reg: &mut StubRegistry, state: Arc<Mutex<FrameworkState>>) {
    if !state.lock().unwrap().offline {
        return;
    }
    let equality = "$sSQ2eeoiySbx_xtFZTj";
    let previous = reg.registered_handler(equality);
    reg.register(
        equality,
        stub_handler(move |a, mem, out| {
            if a.args[2] == STATUS {
                if status_descriptor(a).and_then(|d| status_equatable(a, mem, d, STATUS))
                    != Some(a.args[3])
                {
                    return StubOutcome::Exit(134);
                }
                StubOutcome::CallGuest(STATUS_EQ_CODE)
            } else if let Some(handler) = &previous {
                (handler.lock().unwrap())(a, mem, out)
            } else if let Some(imp) = mem
                .read_u64(a.args[3].wrapping_add(8))
                .ok()
                .filter(|v| *v != 0 && *v & 3 == 0 && mem.is_mapped(*v, 4))
            {
                StubOutcome::CallGuest(imp)
            } else {
                eprintln!(
                    "[Swift] unsupported Equatable witness for metadata {:#x}",
                    a.args[2]
                );
                StubOutcome::Exit(134)
            }
        }),
    );
    for (name, tag) in [
        ("$s7Network6NWPathV6StatusO9satisfiedyA2EmFWC", 0),
        (
            "$s7Network6NWPathV6StatusO11unsatisfiedyA2EmFWC",
            UNSATISFIED,
        ),
        (
            "$s7Network11NWInterfaceV13InterfaceTypeO13wiredEthernetyA2EmFWC",
            0,
        ),
        ("$s7Network11NWInterfaceV13InterfaceTypeO4wifiyA2EmFWC", 1),
        (
            "$s7Network11NWInterfaceV13InterfaceTypeO8cellularyA2EmFWC",
            2,
        ),
        (
            "$s7Network11NWInterfaceV13InterfaceTypeO8loopbackyA2EmFWC",
            3,
        ),
    ] {
        reg.register_data_word_u32(name, tag);
    }
    for (name, meta, size, is_enum) in [
        ("$s7Network6NWPathVMa", PATH, 8, false),
        ("$s7Network6NWPathV6StatusOMa", STATUS, 1, true),
        (
            "$s7Network11NWInterfaceV13InterfaceTypeOMa",
            INTERFACE,
            1,
            true,
        ),
    ] {
        reg.register(
            name,
            stub_handler(move |a, mem, _| {
                install_value_metadata(mem, meta, size, is_enum);
                if meta == STATUS {
                    let _ = install_status_equatable(a, mem);
                }
                StubOutcome::Return2(meta, 0)
            }),
        );
    }
    reg.register(
        "$s7Network13NWPathMonitorCMa",
        stub_handler(|_, mem, _| {
            install_monitor_metadata(mem);
            StubOutcome::Return2(MONITOR, 0)
        }),
    );
    for (name, op) in [
        ("$s7Network13NWPathMonitorCACycfc", 0),
        (
            "$s7Network13NWPathMonitorC17pathUpdateHandleryAA0B0VcSgvs",
            1,
        ),
        (
            "$s7Network13NWPathMonitorC5start5queueySo012OS_dispatch_E0C_tF",
            2,
        ),
        ("$s7Network13NWPathMonitorC6cancelyyF", 3),
        ("$s7Network13NWPathMonitorC11currentPathAA0B0Vvg", 4),
    ] {
        let state = state.clone();
        reg.register(
            name,
            stub_handler(move |a, mem, _| {
                let object = a.all_regs[20];
                let mut g = state.lock().unwrap();
                if op == 0 {
                    if object == 0 || mem.read_u64(object).ok() != Some(MONITOR) {
                        return StubOutcome::Exit(134);
                    }
                    g.swift_network.monitors.insert(object, Monitor::default());
                    return StubOutcome::Return(object);
                }
                let Some(monitor) = g.swift_network.monitors.get_mut(&object) else {
                    return StubOutcome::Exit(134);
                };
                match op {
                    1 => {
                        monitor.handler = if a.args[0] == 0 {
                            None
                        } else {
                            Some((a.args[0], a.args[1]))
                        };
                    }
                    2 => {
                        if !monitor.cancelled {
                            monitor.started = true;
                            eprintln!("[Network] offline NWPathMonitor started; path unsatisfied");
                        }
                    }
                    3 => {
                        monitor.cancelled = true;
                        monitor.handler = None;
                    }
                    4 => return offline_snapshot(mem, a.all_regs[8]),
                    _ => unreachable!(),
                }
                StubOutcome::Return(0)
            }),
        );
    }
    reg.register(
        "$s7Network6NWPathV6statusAC6StatusOvg",
        stub_handler(|a, mem, _| {
            if mem
                .write_bytes(a.all_regs[8], &[UNSATISFIED as u8])
                .is_err()
            {
                return StubOutcome::Exit(134);
            }
            StubOutcome::Return(0)
        }),
    );
    for name in [
        "$s7Network6NWPathV17usesInterfaceTypeySbAA11NWInterfaceV0dE0OF",
        "$s7Network6NWPathV13isConstrainedSbvg",
    ] {
        reg.register(name, stub_handler(|_, _, _| StubOutcome::Return(0)));
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn metadata_has_separate_size_and_enum_witnesses() {
        let mut m = GuestMemory::new();
        m.map_region(BASE, 0x3000);
        install_value_metadata(&mut m, PATH, 8, false);
        install_value_metadata(&mut m, STATUS, 1, true);
        assert_eq!(m.read_u64(PATH + 0x1040).unwrap(), 8);
        assert_eq!(m.read_u64(STATUS + 0x1040).unwrap(), 1);
        assert_eq!(m.read_u64(STATUS + 0x1068).unwrap(), STATUS + 0x2018);
    }
    #[test]
    fn exact_status_equatable_witness_has_code_and_rejects_mismatches() {
        use wineglass_runtime::stubs::StubArgs;
        let mut m = GuestMemory::new();
        m.map_region(BASE, 0x3000);
        let d = 0x71230000;
        let a = StubArgs {
            name: "swift_getWitnessTable",
            args: [d, STATUS, 0, 0, 0, 0, 0, 0],
            fp: [0; 8],
            call_site: 0,
            guest_pc: 0,
            on_main_thread: true,
            sp: 0,
            all_regs: [0; 31],
            addr_names: Arc::new(HashMap::from([(d, STATUS_EQ_DESCRIPTOR.into())])),
        };
        install_value_metadata(&mut m, STATUS, 1, true);
        assert_eq!(status_equatable(&a, &m, d, STATUS), None);
        install_status_equatable(&a, &mut m).unwrap();
        assert_eq!(status_equatable(&a, &m, d, STATUS), Some(STATUS_EQ_TABLE));
        assert_eq!(
            super::super::swift_witness::lookup(&a, &m),
            StubOutcome::Return(STATUS_EQ_TABLE)
        );
        assert_eq!(status_equatable(&a, &m, d, PATH), None);
        assert_eq!(status_equatable(&a, &m, d + 8, STATUS), None);
        m.write_u32(STATUS_EQ_CODE, 0).unwrap();
        assert_eq!(status_equatable(&a, &m, d, STATUS), None);
    }
    #[test]
    fn offline_notification_is_once_and_cancelled_is_not_delivered() {
        let mut m = GuestMemory::new();
        m.map_region(BASE, 0x3000);
        let mut g = FrameworkState::new();
        g.swift_network.monitors.insert(
            1,
            Monitor {
                handler: Some((0x1000, 0x2000)),
                started: true,
                ..Default::default()
            },
        );
        g.swift_network.monitors.insert(
            2,
            Monitor {
                handler: Some((0x3000, 0x4000)),
                started: true,
                cancelled: true,
                ..Default::default()
            },
        );
        assert_eq!(
            g.take_swift_path_work(&mut m),
            vec![(TRAMPOLINE, [SNAPSHOT, 0x2000, 0x1000])]
        );
        assert!(g.take_swift_path_work(&mut m).is_empty());
    }
}
