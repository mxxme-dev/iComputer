//! Pure Darwin clock adapters; neither queues nor blocks guest work.
use super::*;
use std::time::{SystemTime, UNIX_EPOCH};

const NOW: u64 = 0;
const FOREVER: u64 = u64::MAX;
const CONTINUOUS_TAG: u64 = 1 << 63;
const WALL_CLOCK_BIT: u64 = 1 << 62;
const WALL_NOW: u64 = !1;
const MAX_TICKS: u64 = WALL_CLOCK_BIT - 1;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Clock {
    Uptime,
    Continuous,
    Wall,
}

fn adjust_dispatch_time(when: u64, delta: i64, now: impl FnOnce(Clock) -> u64) -> u64 {
    if when == FOREVER {
        return FOREVER;
    }

    // Darwin GCD uses raw positive uptime ticks, tagged continuous ticks,
    // or negated wall-clock nanoseconds. Its three "now" sentinels are not
    // concrete deadlines. This guest's mach_timebase_info reports 1:1.
    let (clock, base) = match when {
        NOW => (Clock::Uptime, now(Clock::Uptime).max(1)),
        CONTINUOUS_TAG => (Clock::Continuous, now(Clock::Continuous).max(1)),
        WALL_NOW => (Clock::Wall, now(Clock::Wall)),
        value if value & CONTINUOUS_TAG == 0 => (Clock::Uptime, value),
        value if value & WALL_CLOCK_BIT == 0 => (Clock::Continuous, value & !CONTINUOUS_TAG),
        value => (Clock::Wall, value.wrapping_neg()),
    };
    if base > MAX_TICKS {
        return FOREVER;
    }

    let target = i128::from(base) + i128::from(delta);
    if target >= i128::from(MAX_TICKS) {
        return FOREVER;
    }
    match clock {
        Clock::Uptime => target.max(1) as u64,
        Clock::Continuous => CONTINUOUS_TAG | (target.max(1) as u64),
        Clock::Wall => {
            if target < 1 {
                WALL_NOW
            } else {
                (target as u64).wrapping_neg()
            }
        }
    }
}

fn host_clock(which: Clock) -> u64 {
    match which {
        // The current runtime provides a single host monotonic clock source
        // for its 1:1 guest mach timebase. Preserve the encoded domain, but
        // do not claim a separate suspend-aware clock or scheduler yet.
        Clock::Uptime | Clock::Continuous => wineglass_host::monotonic_nanos(),
        Clock::Wall => SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |time| time.as_nanos().min(u128::from(u64::MAX)) as u64),
    }
}

// Decode the same GCD absolute-time domain emitted by dispatch_time.
// A finite past deadline and all three NOW sentinels are immediate. FOREVER
// is not a finite duration; scheduler waits with no timeout in that case.
fn dispatch_wait_remaining_at(
    when: u64,
    now: impl FnOnce(Clock) -> u64,
) -> Option<std::time::Duration> {
    if when == FOREVER {
        return None;
    }
    if matches!(when, NOW | CONTINUOUS_TAG | WALL_NOW) {
        return Some(std::time::Duration::ZERO);
    }
    let (clock, target) = if when & CONTINUOUS_TAG == 0 {
        (Clock::Uptime, when)
    } else if when & WALL_CLOCK_BIT == 0 {
        (Clock::Continuous, when & !CONTINUOUS_TAG)
    } else {
        (Clock::Wall, when.wrapping_neg())
    };
    Some(std::time::Duration::from_nanos(
        target.saturating_sub(now(clock)),
    ))
}
pub(crate) fn dispatch_wait_remaining(when: u64) -> Option<std::time::Duration> {
    dispatch_wait_remaining_at(when, host_clock)
}

fn time_difference(later: u64, earlier: u64) -> f64 {
    // Darwin AArch64 time_t is a signed LP64 long. Widen before subtracting:
    // converting the two operands first can lose small differences.
    (i128::from(later as i64) - i128::from(earlier as i64)) as f64
}

pub(super) fn install(reg: &mut StubRegistry) {
    reg.register(
        "dispatch_time",
        stub_handler(|a, _, _| {
            StubOutcome::Return(adjust_dispatch_time(
                a.args[0],
                a.args[1] as i64,
                host_clock,
            ))
        }),
    );
    // QuartzCore media time uses the same host monotonic timebase as
    // mach_absolute_time (1:1 nanoseconds), converted to seconds. The
    // AArch64 CFTimeInterval is a Double returned in d0, not x0.
    reg.register(
        "CACurrentMediaTime",
        stub_handler(|_, _, _| {
            let seconds =
                std::time::Duration::from_nanos(wineglass_host::monotonic_nanos()).as_secs_f64();
            StubOutcome::ReturnFloat(seconds.to_bits())
        }),
    );
    reg.register(
        "difftime",
        stub_handler(|a, _, _| {
            StubOutcome::ReturnFloat(time_difference(a.args[0], a.args[1]).to_bits())
        }),
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::memory::GuestMemory;

    #[test]
    fn finite_dispatch_deadlines_decode_actual_clock_domains() {
        use std::time::Duration;
        let now = |clock| match clock {
            Clock::Uptime => 500,
            Clock::Continuous => 750,
            Clock::Wall => 1000,
        };
        assert_eq!(dispatch_wait_remaining_at(FOREVER, now), None);
        for when in [NOW, CONTINUOUS_TAG, WALL_NOW, 499, 1000u64.wrapping_neg()] {
            assert_eq!(dispatch_wait_remaining_at(when, now), Some(Duration::ZERO));
        }
        assert_eq!(
            dispatch_wait_remaining_at(620, now),
            Some(Duration::from_nanos(120))
        );
        assert_eq!(
            dispatch_wait_remaining_at(CONTINUOUS_TAG | 850, now),
            Some(Duration::from_nanos(100))
        );
        assert_eq!(
            dispatch_wait_remaining_at(1270u64.wrapping_neg(), now),
            Some(Duration::from_nanos(270))
        );
    }

    #[test]
    fn applies_signed_nanoseconds_and_uses_the_matching_now_clock() {
        let clock = |which| match which {
            Clock::Uptime => 500,
            Clock::Continuous => 750,
            Clock::Wall => 1000,
        };
        assert_eq!(adjust_dispatch_time(NOW, 123, clock), 623);
        assert_eq!(adjust_dispatch_time(623, -100, |_| unreachable!()), 523);
        assert_eq!(
            adjust_dispatch_time(CONTINUOUS_TAG, 75, clock),
            CONTINUOUS_TAG | 825
        );
        let wall = adjust_dispatch_time(WALL_NOW, 250, clock);
        assert_eq!(wall, 1250u64.wrapping_neg());
        assert_eq!(
            adjust_dispatch_time(wall, -100, |_| unreachable!()),
            1150u64.wrapping_neg()
        );
    }

    #[test]
    fn keeps_forever_and_handles_limits_without_wrapping_into_another_clock() {
        let unused = |_| unreachable!();
        assert_eq!(adjust_dispatch_time(FOREVER, i64::MIN, unused), FOREVER);
        assert_eq!(adjust_dispatch_time(MAX_TICKS - 1, 1, unused), FOREVER);
        assert_eq!(adjust_dispatch_time(MAX_TICKS + 1, -2, unused), FOREVER);
        assert_eq!(adjust_dispatch_time(120, i64::MAX, unused), FOREVER);
        assert_eq!(adjust_dispatch_time(120, i64::MIN, unused), 1);
        assert_eq!(
            adjust_dispatch_time(CONTINUOUS_TAG | 120, -120, unused),
            CONTINUOUS_TAG | 1
        );
        assert_eq!(
            adjust_dispatch_time(120u64.wrapping_neg(), -121, unused),
            WALL_NOW
        );
        assert_eq!(adjust_dispatch_time(NOW, 0, |_| 0), 1);
    }

    #[test]
    fn signed_time_t_is_subtracted_before_rounding_to_float() {
        assert_eq!(time_difference((-100i64) as u64, (-40i64) as u64), -60.0);
        assert_eq!(
            time_difference(9_007_199_254_740_993, 9_007_199_254_740_992),
            1.0
        );
        assert_eq!(
            time_difference(i64::MAX as u64, i64::MIN as u64),
            18_446_744_073_709_551_616.0
        );
    }

    #[test]
    fn writes_difftime_to_scalar_fp_and_dispatch_deadline_to_integer_return() {
        let mut reg = StubRegistry::new();
        install(&mut reg);
        let mut mem = GuestMemory::new();
        assert_eq!(
            reg.dispatch("_difftime", [40, 100, 0, 0, 0, 0, 0, 0], 0, 0, 0, &mut mem),
            Some(StubOutcome::ReturnFloat((-60.0f64).to_bits()))
        );
        assert_eq!(
            reg.dispatch(
                "_dispatch_time",
                [100, (-60i64) as u64, 0, 0, 0, 0, 0, 0],
                0,
                0,
                0,
                &mut mem
            ),
            Some(StubOutcome::Return(40))
        );
    }
    #[test]
    fn current_media_time_uses_real_mach_timebase_and_returns_double() {
        use std::time::Duration;
        let seconds = |n: u64| Duration::from_nanos(n).as_secs_f64();
        let mut reg = StubRegistry::with_builtins();
        let mut mem = GuestMemory::new();
        let mach = |reg: &mut StubRegistry, mem: &mut GuestMemory| {
            let Some(StubOutcome::Return(ns)) =
                reg.dispatch("_mach_absolute_time", [0; 8], 0, 0, 0, mem)
            else {
                panic!("mach time unavailable")
            };
            seconds(ns)
        };
        let media = |reg: &mut StubRegistry, mem: &mut GuestMemory| {
            let Some(StubOutcome::ReturnFloat(bits)) =
                reg.dispatch("_CACurrentMediaTime", [0; 8], 0, 0, 0, mem)
            else {
                panic!("media time was not returned as a Double")
            };
            f64::from_bits(bits)
        };
        let before = mach(&mut reg, &mut mem);
        let first = media(&mut reg, &mut mem);
        let after = mach(&mut reg, &mut mem);
        assert!(first.is_finite() && before <= first && first <= after);
        std::thread::sleep(Duration::from_millis(2));
        let second = media(&mut reg, &mut mem);
        assert!(second > first && second <= mach(&mut reg, &mut mem));
        // Exercise the AArch64 import dispatcher itself; d0 changes while
        // x0 stays intact and control returns to the guest LR.
        const STUB: u64 = 0x2000;
        let mut cpu = crate::CpuState::new(STUB, 0);
        cpu.x[0] = 0x1234;
        cpu.x[30] = crate::cpu::EXIT_SENTINEL;
        cpu.fp[0] = f64::NAN.to_bits();
        let mut machine = crate::Machine::new(
            cpu,
            mem,
            reg,
            vec![ResolvedImport {
                name: "_CACurrentMediaTime".into(),
                library: Some("/System/Library/Frameworks/QuartzCore.framework/QuartzCore".into()),
                stub_addr: STUB,
                known: true,
            }],
        );
        let lower = seconds(wineglass_host::monotonic_nanos());
        machine.run(8).unwrap();
        let upper = seconds(wineglass_host::monotonic_nanos());
        let result = f64::from_bits(machine.cpu.fp[0]);
        assert!(lower <= result && result <= upper);
        assert_eq!(machine.cpu.x[0], 0x1234);
        assert_eq!(machine.cpu.pc, crate::cpu::EXIT_SENTINEL);
    }
}
