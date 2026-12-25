//! Main-queue dispatch work using the existing guest run-loop executor.
use super::{metal, ButtonAction, FrameworkState};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use wineglass_runtime::stubs::{stub_handler, StubOutcome, StubRegistry};

const CONTINUOUS_TAG: u64 = 1 << 63;
const WALL_CLOCK_BIT: u64 = 1 << 62;
const WALL_NOW: u64 = !1;
const FOREVER: u64 = u64::MAX;

// Match the Darwin encoding used by the runtime's dispatch_time adapter.
// The guest timebase is 1:1 nanoseconds. Both clocks use its monotonic source.
fn delay(when: u64, mono: u64, wall: u64) -> Option<Duration> {
    let n = match when {
        FOREVER => return None,
        0 | CONTINUOUS_TAG | WALL_NOW => 0,
        v if v & CONTINUOUS_TAG == 0 => v.saturating_sub(mono),
        v if v & WALL_CLOCK_BIT == 0 => (v & !CONTINUOUS_TAG).saturating_sub(mono),
        v => v.wrapping_neg().saturating_sub(wall),
    };
    Some(Duration::from_nanos(n))
}

// Darwin dispatch_get_main_queue returns the address of _dispatch_main_q.
// Swift's DispatchQueue.main shares that identity. Return only the loader's
// exact resolved symbol, not a synthetic queue. Prefer its Mach-O spelling.
pub(super) fn queue_identity(addr_names: &std::collections::HashMap<u64, String>) -> u64 {
    for name in ["__dispatch_main_q", "_dispatch_main_q", "dispatch_main_q"] {
        if let Some(addr) = addr_names
            .iter()
            .filter_map(|(&addr, symbol)| {
                (symbol == name && addr != 0 && addr & 7 == 0).then_some(addr)
            })
            .min()
        {
            return addr;
        }
    }
    0
}

pub(super) fn install(registry: &mut StubRegistry, state: &Arc<Mutex<FrameworkState>>) {
    let main = stub_handler(|a, _, _| StubOutcome::Return(queue_identity(&a.addr_names)));
    registry.register("$sSo17OS_dispatch_queueC8DispatchE4mainABvgZ", main.clone());
    registry.register("dispatch_get_main_queue", main);
    for name in ["dispatch_async", "dispatch_after"] {
        let st = state.clone();
        let after = name == "dispatch_after";
        registry.register(
            name,
            stub_handler(move |a, mem, _| {
                let (when, queue, block) = if after {
                    (a.args[0], a.args[1], a.args[2])
                } else {
                    (0, a.args[0], a.args[1])
                };
                if !a.addr_names.get(&queue).is_some_and(|s| s.trim_start_matches('_') == "dispatch_main_q") {
                    if after {
                        eprintln!("[wineglass:dispatch] dispatch_after on unsupported queue {queue:#x}");
                    }
                    return StubOutcome::Return(0);
                }
                let wall = SystemTime::now().duration_since(UNIX_EPOCH)
                    .map_or(0, |time| time.as_nanos().min(u128::from(u64::MAX)) as u64);
                let Some(wait) = delay(when, wineglass_host::monotonic_nanos(), wall) else {
                    return StubOutcome::Return(0);
                };
                let Some(due) = Instant::now().checked_add(wait) else {
                    return StubOutcome::Return(0);
                };
                let mut g = st.lock().unwrap();
                if g.pending_main.len() >= 256 {
                    eprintln!("[wineglass:dispatch] main queue capacity reached");
                    return StubOutcome::Return(0);
                }
                let Some((imp, bytes)) = metal::copy_callback(mem, block) else {
                    if after {
                        eprintln!("[wineglass:dispatch] invalid dispatch_after block {block:#x}");
                    }
                    return StubOutcome::Return(0);
                };
                if after && std::env::var_os("WINEGLASS_TRACE_THREAD_STARTUP").as_deref() == Some(std::ffi::OsStr::new("1")) {
                    eprintln!("[wineglass:dispatch] queued dispatch_after main callback {imp:#x}, delay_ms={}", wait.as_millis());
                }
                g.pending_main.push_back((
                    due,
                    ButtonAction { sender: 0, target: 0, selector: 0, imp },
                    Some(bytes),
                ));
                StubOutcome::Return(0)
            }),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn swift_and_c_main_queue_getters_share_real_dispatch_identity() {
        use wineglass_runtime::{GuestMemory, ResolvedImport};
        let state = Arc::new(Mutex::new(FrameworkState::new()));
        let mut reg = StubRegistry::new();
        crate::install_framework_stubs(&mut reg, state.clone());
        let mut mem = GuestMemory::new();
        let symbols = [
            "$sSo17OS_dispatch_queueC8DispatchE4mainABvgZ",
            "_$sSo17OS_dispatch_queueC8DispatchE4mainABvgZ",
            "dispatch_get_main_queue",
            "_dispatch_get_main_queue",
        ];
        let get = |reg: &mut StubRegistry, mem: &mut GuestMemory, name: &str| {
            reg.dispatch(name, [0; 8], 0, 0, 0, mem)
        };
        for name in symbols {
            assert_eq!(get(&mut reg, &mut mem, name), Some(StubOutcome::Return(0)));
        }
        reg.set_resolved_imports(&[
            ResolvedImport {
                name: "__dispatch_main_q".into(),
                library: None,
                stub_addr: 0x9000,
                known: true,
            },
            ResolvedImport {
                name: "_dispatch_main_q".into(),
                library: None,
                stub_addr: 0x9010,
                known: true,
            },
            ResolvedImport {
                name: "__dispatch_main_q_suffix".into(),
                library: None,
                stub_addr: 0x8000,
                known: true,
            },
        ]);
        for name in symbols {
            assert_eq!(
                get(&mut reg, &mut mem, name),
                Some(StubOutcome::Return(0x9000))
            );
        }
        // The returned identity works with the existing main run-loop queue.
        mem.map_region(0x1000, 0x1000);
        mem.write_u64(0x1110, 0x2000).unwrap();
        mem.write_u64(0x1118, 0x1200).unwrap();
        mem.write_u64(0x1208, 32).unwrap();
        assert_eq!(
            reg.dispatch(
                "dispatch_async",
                [0x9000, 0x1100, 0, 0, 0, 0, 0, 0],
                0,
                0,
                0,
                &mut mem
            ),
            Some(StubOutcome::Return(0))
        );
        let task = state.lock().unwrap().take_main_work();
        assert_eq!(task.len(), 1);
        assert_eq!(task[0].0.imp, 0x2000);
        reg.set_resolved_imports(&[ResolvedImport {
            name: "_dispatch_main_q".into(),
            library: None,
            stub_addr: 0x9010,
            known: true,
        }]);
        for name in symbols {
            assert_eq!(
                get(&mut reg, &mut mem, name),
                Some(StubOutcome::Return(0x9010))
            );
        }
        reg.set_resolved_imports(&[ResolvedImport {
            name: "dispatch_main_q".into(),
            library: None,
            stub_addr: 0x9003,
            known: true,
        }]);
        for name in symbols {
            assert_eq!(get(&mut reg, &mut mem, name), Some(StubOutcome::Return(0)));
        }
    }

    #[test]
    fn dispatch_main_deadlines_preserve_encoding_and_past_times() {
        assert_eq!(delay(0, 100, 1000), Some(Duration::ZERO));
        assert_eq!(delay(150, 100, 1000), Some(Duration::from_nanos(50)));
        assert_eq!(delay(50, 100, 1000), Some(Duration::ZERO));
        assert_eq!(
            delay(CONTINUOUS_TAG | 175, 100, 1000),
            Some(Duration::from_nanos(75))
        );
        assert_eq!(
            delay(1050u64.wrapping_neg(), 100, 1000),
            Some(Duration::from_nanos(50))
        );
        assert_eq!(delay(WALL_NOW, 100, 1000), Some(Duration::ZERO));
        assert_eq!(delay(FOREVER, 100, 1000), None);
    }
}
