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

pub(super) fn install(registry: &mut StubRegistry, state: &Arc<Mutex<FrameworkState>>) {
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
