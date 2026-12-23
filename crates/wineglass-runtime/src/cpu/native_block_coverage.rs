//! Opt-in accounting for the existing verified NativeBlock path.
//!
//! Only visits to the registered entry update counters. No per-hit output,
//! clock queries, allocation, or guest-memory reads in the interpreter loop.
use std::time::{Duration, Instant};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Counts {
    fused_calls: u64,
    fused_steps: u64,
    declined: u64,
    budget_skips: u64,
    worker_skips: u64,
    // Remaining room in guest instructions: 0..15,16..31,...,240+.
    room_bins: [u64; 16],
}

#[derive(Default)]
pub(super) struct Coverage {
    entry: Option<(u64, u32)>,
    counts: Counts,
    previous: Counts,
    previous_steps: u64,
    last_report: Option<Instant>,
}

impl Coverage {
    #[inline]
    fn select(&mut self, entry: u64, bound: u32) {
        if self.entry != Some((entry, bound)) {
            *self = Self {
                entry: Some((entry, bound)),
                ..Default::default()
            };
        }
    }

    #[inline]
    pub(super) fn attempted(&mut self, entry: u64, bound: u32, result: Option<u32>) {
        self.select(entry, bound);
        if let Some(n) = result {
            self.counts.fused_calls = self.counts.fused_calls.saturating_add(1);
            self.counts.fused_steps = self.counts.fused_steps.saturating_add(u64::from(n));
        } else {
            self.counts.declined = self.counts.declined.saturating_add(1);
        }
    }

    #[inline]
    pub(super) fn budget_skip(&mut self, entry: u64, bound: u32, remaining: u32) {
        self.select(entry, bound);
        self.counts.budget_skips = self.counts.budget_skips.saturating_add(1);
        let bin = (remaining / 16).min(15) as usize;
        self.counts.room_bins[bin] = self.counts.room_bins[bin].saturating_add(1);
    }

    #[inline]
    pub(super) fn worker_skip(&mut self, entry: u64, bound: u32) {
        self.select(entry, bound);
        self.counts.worker_skips = self.counts.worker_skips.saturating_add(1);
    }

    pub(super) fn report(&mut self, steps: u64, force: bool) -> Option<String> {
        let (entry, bound) = self.entry?;
        if self.counts == self.previous {
            return None;
        }
        let now = Instant::now();
        if !force
            && self
                .last_report
                .is_some_and(|last| now.duration_since(last) < Duration::from_secs(5))
        {
            return None;
        }
        let c = self.counts;
        let p = self.previous;
        self.previous = c;
        let delta_guest = steps.saturating_sub(self.previous_steps);
        self.previous_steps = steps;
        self.last_report = Some(now);
        // Declines are genuine callback None results, whereas budget skips
        // never invoked the callback. These are entry visits, not an estimate
        // of how many search records a fused batch examined.
        Some(format!(
            "entry={entry:#x} bound={bound} fused_calls={} fused_retired={} declined={} budget_skips={} worker_skips={} budget_room_bins_16={:?} delta_fused_calls={} delta_fused_retired={} delta_declined={} delta_budget_skips={} delta_guest_steps={delta_guest} guest_steps={steps}",
            c.fused_calls,c.fused_steps,c.declined,c.budget_skips,c.worker_skips,c.room_bins,
            c.fused_calls-p.fused_calls,c.fused_steps-p.fused_steps,c.declined-p.declined,c.budget_skips-p.budget_skips,
        ))
    }
}

#[cfg(test)]
mod tests {

    use crate::{CpuState, GuestMemory, Machine, StubRegistry};

    fn fixture() -> Machine {
        let mut mem = GuestMemory::new();
        mem.map_region(0x1000, 0x1000);
        mem.write_u32(0x1000, 0x9100_0400).unwrap();
        mem.write_u32(0x1004, 0x17ff_ffff).unwrap();
        let mut m = Machine::new(CpuState::new(0x1000, 0), mem, StubRegistry::new(), vec![]);
        m.fast_instruction_slice = true;
        m
    }

    fn translated(cpu: &mut CpuState, _: &GuestMemory) -> Option<u32> {
        cpu.x[0] = cpu.x[0].wrapping_add(1);
        Some(2)
    }

    #[test]
    fn aggregate_counts_are_exact_and_reporting_does_not_change_execution() {
        let (mut a, mut b) = (fixture(), fixture());
        b.native_block_coverage = Some(Box::default());
        for m in [&mut a, &mut b] {
            m.native_block = Some((0x1000, 2, translated));
        }
        for q in [1, 1, 6] {
            assert_eq!(
                a.try_unobserved_core::<false>(q),
                b.try_unobserved_core::<false>(q)
            );
            assert_eq!(format!("{:?}", a.cpu), format!("{:?}", b.cpu));
            assert_eq!(a.steps, b.steps);
        }
        let cov = b.native_block_coverage.as_mut().unwrap();
        assert_eq!(cov.counts.fused_calls, 3);
        assert_eq!(cov.counts.fused_steps, 6);
        assert_eq!(cov.counts.budget_skips, 1);
        assert_eq!(cov.counts.room_bins[0], 1);
        assert_eq!(cov.counts.declined, 0);
        let first = cov.report(b.steps, false).unwrap();
        assert!(first.contains("fused_calls=3 fused_retired=6 declined=0 budget_skips=1"));
        assert!(cov.report(b.steps, true).is_none());
        for m in [&mut a, &mut b] {
            m.native_block = Some((0x1000, 2, |_, _| None));
        }
        assert_eq!(
            a.try_unobserved_core::<false>(2),
            b.try_unobserved_core::<false>(2)
        );
        assert_eq!(
            a.try_unobserved_core::<true>(2),
            b.try_unobserved_core::<true>(2)
        );
        assert_eq!(format!("{:?}", a.cpu), format!("{:?}", b.cpu));
        assert_eq!(a.steps, b.steps);
        let cov = b.native_block_coverage.as_mut().unwrap();
        assert_eq!(cov.counts.declined, 1);
        assert_eq!(cov.counts.worker_skips, 1);
        assert!(cov.report(b.steps, false).is_none()); // throttled
        let final_report = cov.report(b.steps, true).unwrap();
        assert!(final_report.contains("delta_declined=1 delta_budget_skips=0"));
        assert!(final_report.contains("worker_skips=1"));
    }
}
