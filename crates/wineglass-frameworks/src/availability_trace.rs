//! Availability checks are extremely frequent in some Unity/IL2CPP apps.
//! Keep the first few and logarithmic counts per caller/platform while
//! preserving an opt-in exhaustive developer trace. The return value and
//! underlying availability behavior are unchanged.
use std::collections::HashMap;
const MAX_KEYS: usize = 64;
#[derive(Default)]
pub(super) struct Trace {
    calls: HashMap<(u64, u64), u64>,
    overflow: u64,
    verbose: bool,
}
impl Trace {
    pub(super) fn from_env() -> Self {
        Self {
            verbose: std::env::var_os("WINEGLASS_TRACE_AVAILABILITY").is_some(),
            ..Self::default()
        }
    }
    pub(super) fn sample(&mut self, site: u64, platform: u64) -> Option<u64> {
        let count = if self.calls.contains_key(&(site, platform)) || self.calls.len() < MAX_KEYS {
            self.calls.entry((site, platform)).or_default()
        } else {
            &mut self.overflow
        };
        *count = count.saturating_add(1);
        (self.verbose || *count <= 4 || count.is_power_of_two()).then_some(*count)
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn frequent_availability_check_keeps_first_and_logarithmic_diagnostics() {
        let mut t = Trace::default();
        let emitted = (0..51_328)
            .filter_map(|_| t.sample(0x122d3a05c, 1))
            .collect::<Vec<_>>();
        assert_eq!(&emitted[..5], &[1, 2, 3, 4, 8]);
        assert_eq!(emitted.last(), Some(&32768));
        assert_eq!(emitted.len(), 17);
        assert_eq!(t.sample(0x122d3a05c, 2), Some(1));
        assert_eq!(t.sample(0x120000000, 1), Some(1));
    }
    #[test]
    fn developer_verbose_and_untrusted_call_sites_are_bounded() {
        let mut t = Trace {
            verbose: true,
            ..Trace::default()
        };
        for i in 1..100 {
            assert_eq!(t.sample(0x10000, 1), Some(i));
        }
        for i in 0..1000 {
            assert!(t.sample(i, 2).is_some());
        }
        assert_eq!(t.calls.len(), MAX_KEYS);
        assert_eq!(t.overflow, 937);
    }
}
