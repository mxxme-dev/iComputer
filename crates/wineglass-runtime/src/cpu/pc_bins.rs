//! Optional scheduler-boundary samples. No instruction observers, guest memory
//! reads, clock queries in the hot loop, scheduling changes or host-stack samples.
use super::Machine;
use std::collections::BTreeMap;
use std::fmt::Write;
use std::time::Duration;

const STRIDE: u64 = 262139;
const CAP: usize = 4096;
const MAX_REPORTS: usize = 24;
const PERIOD: u64 = 32;
const MAX_PERIODIC: usize = 128;
const MAIN: usize = 0;
const WORKER: usize = 1;

#[derive(Default)]
pub(super) struct Sample {
    active: bool,
    reports: usize,
    batches: u64,
    periodic: bool,
    periodic_reports: usize,
    decoded_begin: Option<[u64; 3]>,
    leaf_begin: Option<[u64; 2]>,
    inline_bitset_begin: Option<[u64; 2]>,
    last: u64,
    totals: [u64; 2],
    next: [u64; 2],
    // Each site has been reached at the end of one already executed quantum.
    sites: Vec<(usize, u64)>,
    omitted: u64,
}

impl Sample {
    fn begin(&mut self, steps: u64) {
        self.batches = self.batches.wrapping_add(1);
        self.periodic = self.periodic_reports < MAX_PERIODIC && self.batches % PERIOD == 0;
        self.active = self.reports < MAX_REPORTS || self.periodic;
        self.last = steps;
        self.totals = [0; 2];
        self.next = [STRIDE; 2];
        self.sites.clear();
        self.omitted = 0;
    }

    #[inline]
    fn charge(&mut self, role: usize, steps: u64, pc: u64) {
        if !self.active {
            return;
        }
        let delta = steps.saturating_sub(self.last);
        self.last = steps;
        let n = self.totals[role].saturating_add(delta);
        self.totals[role] = n;
        if delta == 0 || n < self.next[role] {
            return;
        }
        let crossed = (n - self.next[role]) / STRIDE + 1;
        self.next[role] = self.next[role].saturating_add(crossed.saturating_mul(STRIDE));
        // A large fused operation only provides one real endpoint to observe.
        self.omitted = self.omitted.saturating_add(crossed - 1);
        if self.sites.len() < CAP {
            self.sites.push((role, pc & !255));
        } else {
            self.omitted = self.omitted.saturating_add(1);
        }
    }

    pub(super) fn main_boundary(&mut self, steps: u64, pc: u64) {
        self.charge(MAIN, steps, pc);
    }

    pub(super) fn worker_boundary(&mut self, steps: u64, pc: u64) {
        self.charge(WORKER, steps, pc);
    }

    fn finish(&mut self, steps: u64, elapsed: Duration) -> Option<String> {
        if !self.active {
            return None;
        }
        self.active = false;
        // The last partial main slice ended at callback return. Do not invent
        // a PC for it: the machine has restored its caller's registers.
        self.totals[MAIN] = self.totals[MAIN].saturating_add(steps.saturating_sub(self.last));
        let slow = elapsed >= Duration::from_secs(2) && self.reports < MAX_REPORTS;
        if !slow && !self.periodic {
            return None;
        }
        self.reports += usize::from(slow);
        self.periodic_reports += usize::from(self.periodic);
        let mut bins = BTreeMap::<(usize, u64), usize>::new();
        for &key in &self.sites {
            *bins.entry(key).or_default() += 1;
        }
        let mut ranked: Vec<_> = bins.into_iter().collect();
        ranked.sort_unstable_by_key(|&(key, n)| (std::cmp::Reverse(n), key));
        let mut out = format!(
            "wall_ms={:.1} main_steps={} worker_steps={} endpoint_samples={} omitted={} top256=",
            elapsed.as_secs_f64() * 1000.,
            self.totals[MAIN],
            self.totals[WORKER],
            self.sites.len(),
            self.omitted
        );
        for ((role, pc), count) in ranked.into_iter().take(10) {
            let _ = write!(
                out,
                "{}{pc:#x}:{count} ",
                if role == MAIN { "m@" } else { "w@" }
            );
        }
        out.push_str(if self.periodic {
            "sample=periodic"
        } else {
            "sample=slow"
        });
        Some(out)
    }
}

impl Machine {
    /// Called only on request, immediately before actual synchronous live callbacks.
    /// Returns true only for the bounded periodic samples. The launcher can
    /// bracket host rendering there without timing every instruction or frame.
    pub fn begin_callback_pc_bins(&mut self) -> bool {
        let bins = self.pc_bins.get_or_insert_with(Default::default);
        bins.begin(self.steps);
        bins.decoded_begin = self.decoded_blocks.as_ref().map(|cache| cache.snapshot());
        bins.leaf_begin = self.leaf_mask.as_ref().map(|cache| cache.snapshot());
        bins.inline_bitset_begin = self
            .fast_inline_bitset_compare
            .then_some([self.inline_bitset_calls, self.inline_bitset_steps]);
        bins.periodic
    }

    pub fn finish_callback_pc_bins(&mut self, elapsed: Duration) -> Option<String> {
        let bins = self.pc_bins.as_deref_mut()?;
        let mut line = bins.finish(self.steps, elapsed)?;
        if let (Some(start), Some(cache)) = (bins.decoded_begin, self.decoded_blocks.as_ref()) {
            let end = cache.snapshot();
            let retired = end[0].saturating_sub(start[0]);
            let total = bins.totals[MAIN].saturating_add(bins.totals[WORKER]);
            let portion = if total == 0 {
                0.
            } else {
                100. * retired as f64 / total as f64
            };
            let _ = write!(line, " decoded_steps={retired} decoded_pct={portion:.1} decoded_validated_hits={} decoded_compiles={}",end[1].saturating_sub(start[1]),end[2].saturating_sub(start[2]));
        }
        if let (Some(start), Some(cache)) = (bins.leaf_begin, self.leaf_mask.as_ref()) {
            let end = cache.snapshot();
            let retired = end[1].saturating_sub(start[1]);
            let total = bins.totals[MAIN].saturating_add(bins.totals[WORKER]);
            let portion = if total == 0 {
                0.
            } else {
                100. * retired as f64 / total as f64
            };
            let _ = write!(
                line,
                " leaf_mask_calls={} leaf_mask_steps={retired} leaf_mask_pct={portion:.1}",
                end[0].saturating_sub(start[0])
            );
        }
        if let Some(start) = bins.inline_bitset_begin {
            let calls = self.inline_bitset_calls.saturating_sub(start[0]);
            let steps = self.inline_bitset_steps.saturating_sub(start[1]);
            let _ = write!(
                line,
                " inline_bitset_calls={calls} inline_bitset_steps={steps}"
            );
        }
        Some(line)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{CpuState, GuestMemory, StubRegistry};

    #[test]
    fn partitions_main_and_worker_steps_without_fake_endpoint_samples() {
        let mut s = Sample::default();
        s.begin(7);
        s.main_boundary(7 + STRIDE, 0x1247);
        s.worker_boundary(7 + 2 * STRIDE, 0x3448);
        let r = s
            .finish(7 + 2 * STRIDE + 3, Duration::from_secs(3))
            .unwrap();
        assert_eq!(s.totals, [STRIDE + 3, STRIDE]);
        assert!(r.contains("m@0x1200:1") && r.contains("w@0x3400:1"));
        assert!(r.contains("endpoint_samples=2 omitted=0"));
        s.begin(0);
        for i in 0..(CAP as u64 + 9) {
            s.main_boundary((i + 1) * STRIDE, i * 256);
        }
        assert_eq!(s.sites.len(), CAP);
        assert_eq!(s.omitted, 9);
        assert!(s
            .finish(STRIDE * (CAP as u64 + 9), Duration::from_millis(10))
            .is_none());
    }

    #[test]
    fn ordinary_samples_have_a_separate_budget_and_keep_role_counts() {
        let mut s = Sample::default();
        for n in 1..=PERIOD {
            s.begin(100);
            s.main_boundary(300, 0x1000);
            s.worker_boundary(550, 0x2000);
            let result = s.finish(600, Duration::from_millis(330));
            if n < PERIOD {
                assert!(result.is_none());
            } else {
                let report = result.unwrap();
                assert!(report.contains("main_steps=250 worker_steps=250"));
                assert!(report.contains("sample=periodic"));
            }
        }
        assert_eq!((s.reports, s.periodic_reports), (0, 1));
        s.reports = MAX_REPORTS;
        for _ in 1..PERIOD {
            s.begin(0);
            assert!(!s.active);
        }
        s.begin(0);
        assert!(s.active && s.periodic);
        assert!(s
            .finish(17, Duration::from_millis(5))
            .unwrap()
            .contains("main_steps=17"));
        s.periodic_reports = MAX_PERIODIC;
        for _ in 0..=PERIOD {
            s.begin(0);
            assert!(!s.active && !s.periodic);
        }
    }

    #[test]
    fn fast_guest_loop_same_steps_memory_and_result_with_sampling() {
        fn run(sample: bool) -> (i64, u64, u64) {
            let mut mem = GuestMemory::new();
            mem.map_region(0x1000, 0x1000);
            mem.map_region(0x2000, 0x1000);
            for (i, w) in [0xf100_0400u32, 0x54ff_ffe1, 0xf900_0020, 0xd65f_03c0]
                .into_iter()
                .enumerate()
            {
                mem.write_u32(0x1000 + i as u64 * 4, w).unwrap();
            }
            mem.write_u64(0x2000, 777).unwrap();
            let mut m = Machine::new(CpuState::new(0x1000, 0), mem, StubRegistry::new(), vec![]);
            m.fast_instruction_slice = true;
            if sample {
                m.begin_callback_pc_bins();
            }
            let code = m
                .call_guest_callback(0x1000, &[270000, 0x2000], &[], 600000)
                .unwrap();
            if sample {
                assert!(m
                    .finish_callback_pc_bins(Duration::from_secs(2))
                    .unwrap()
                    .contains("m@0x1000:"));
                assert!(m.display_profile.is_none() && m.instruction_observer.is_none());
            }
            (code, m.steps, m.memory.read_u64(0x2000).unwrap())
        }
        assert_eq!(run(false), run(true));
        assert_eq!(run(true), (0, 540002, 0));
    }
}
