//! Conservative positive proof cache for complete low guest pages.
//!
//! This records *coverage by one original mapping*, never the union of
//! adjacent or overlapping partial mappings. Backing storage and access
//! semantics remain in GuestMemory. Only positive proofs bypass the
//! existing interval lookup; false negatives are harmless.
use super::PAGE_SIZE;

const LIMIT: u64 = 8 << 30;
const PAGES: usize = (LIMIT / PAGE_SIZE) as usize;
const WORDS: usize = PAGES / 64;
const _: () = assert!(PAGES % 64 == 0);

#[derive(Debug, Default)]
pub(super) struct WholePageCoverage {
    bits: Option<Box<[u64; WORDS]>>,
}

impl WholePageCoverage {
    /// Add only pages whose complete 4 KiB span is covered by this single
    /// original interval. Saturated/high endpoints are clipped before rounding.
    pub(super) fn admit_region(&mut self, start: u64, end: u64) {
        let start = start.min(LIMIT);
        let end = end.min(LIMIT);
        let first = ((start + PAGE_SIZE - 1) / PAGE_SIZE) as usize;
        let last = (end / PAGE_SIZE) as usize;
        if first >= last {
            return;
        }
        let bits = self.bits.get_or_insert_with(|| {
            vec![0u64; WORDS]
                .into_boxed_slice()
                .try_into()
                .ok()
                .unwrap()
        });
        Self::range(bits, first, last, true);
    }

    /// The current runtime only revokes page-aligned scratch spans. Clearing
    /// a bit even if another overlapping owner remains is conservative.
    /// Surviving pages outside the removed span still have their original
    /// covering interval or its page-aligned prefix/suffix.
    pub(super) fn revoke_pages(&mut self, start: u64, end: u64) {
        debug_assert_eq!((start | end) & (PAGE_SIZE - 1), 0);
        let first = (start.min(LIMIT) / PAGE_SIZE) as usize;
        let last = (end.min(LIMIT) / PAGE_SIZE) as usize;
        if first < last {
            if let Some(bits) = self.bits.as_mut() {
                Self::range(bits, first, last, false);
            }
        }
    }

    #[inline]
    fn range(bits: &mut [u64; WORDS], first: usize, last: usize, add: bool) {
        debug_assert!(first < last && last <= PAGES);
        let lo = first / 64;
        let hi = (last - 1) / 64;
        let lower = u64::MAX << (first % 64);
        let upper = u64::MAX >> (63 - ((last - 1) % 64));
        let apply = |word: &mut u64, mask: u64| {
            if add {
                *word |= mask;
            } else {
                *word &= !mask;
            }
        };
        if lo == hi {
            apply(&mut bits[lo], lower & upper);
        } else {
            apply(&mut bits[lo], lower);
            bits[lo + 1..hi].fill(if add { u64::MAX } else { 0 });
            apply(&mut bits[hi], upper);
        }
    }

    /// A strictly positive whole-page proof for a nonempty operand wholly
    /// inside that one page. No assumptions about residency, allocation,
    /// R/W permissions, or any adjacent page.
    #[inline]
    pub(super) fn proves(&self, addr: u64, len: u64) -> bool {
        if len == 0 || addr >= LIMIT || len > PAGE_SIZE - (addr & (PAGE_SIZE - 1)) {
            return false;
        }
        let page = (addr / PAGE_SIZE) as usize;
        self.bits
            .as_ref()
            .is_some_and(|bits| bits[page / 64] & (1u64 << (page % 64)) != 0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn complete_owner_and_bit_word_boundaries() {
        let mut p = WholePageCoverage::default();
        p.admit_region(0x1000, 0x1800);
        p.admit_region(0x1800, 0x2000);
        assert!(!p.proves(0x1000, 1));
        assert!(!p.proves(0x1800, 8));
        p.admit_region(0x1000, 0x2000);
        assert!(p.proves(0x1ff8, 8));
        assert!(!p.proves(0x1ff8, 9));
        assert!(!p.proves(0x1000, 0));
        p.admit_region(62 * PAGE_SIZE + 1, 131 * PAGE_SIZE + 5);
        for page in 62..132 {
            assert_eq!(p.proves(page * PAGE_SIZE, 1), (63..131).contains(&page));
        }
        p.revoke_pages(64 * PAGE_SIZE, 128 * PAGE_SIZE);
        assert!(p.proves(63 * PAGE_SIZE, 1));
        assert!(!p.proves(64 * PAGE_SIZE, 1));
        assert!(!p.proves(127 * PAGE_SIZE, 1));
        assert!(p.proves(128 * PAGE_SIZE, 1));
    }

    #[test]
    fn clipped_low_limit_and_overflow_never_authorize() {
        let mut p = WholePageCoverage::default();
        p.admit_region(LIMIT - PAGE_SIZE, u64::MAX);
        assert!(p.proves(LIMIT - 8, 8));
        assert!(!p.proves(LIMIT - 8, 9));
        assert!(!p.proves(LIMIT, 1));
        assert!(!p.proves(u64::MAX - 3, 8));
        p.revoke_pages(LIMIT - PAGE_SIZE, LIMIT + PAGE_SIZE);
        assert!(!p.proves(LIMIT - 8, 8));
        // Partial first/last page and an invalid interval produce no bit.
        p.admit_region(LIMIT - PAGE_SIZE + 1, LIMIT);
        p.admit_region(LIMIT, LIMIT - 1);
        assert!(!p.proves(LIMIT - 4, 4));
    }

    fn rnd(s: &mut u64) -> u64 {
        *s ^= *s << 13;
        *s ^= *s >> 7;
        *s ^= *s << 17;
        *s
    }

    #[test]
    fn randomized_proofs_are_subset_of_single_original_owner() {
        let mut p = WholePageCoverage::default();
        let mut owners = Vec::<(u64, u64)>::new();
        let mut seed = 0x2c68b5ad51f09117u64;
        for i in 0..8000 {
            let r = rnd(&mut seed);
            if i % 4 == 0 && !owners.is_empty() {
                // Model a page-aligned revoke wholly inside one owner,
                // preserving other overlapping intervals.
                let at = r as usize % owners.len();
                let (lo, hi) = owners[at];
                let first = ((lo + PAGE_SIZE - 1) / PAGE_SIZE) * PAGE_SIZE;
                let last = (hi / PAGE_SIZE) * PAGE_SIZE;
                if first < last {
                    let start = first + (rnd(&mut seed) % ((last - first) / PAGE_SIZE)) * PAGE_SIZE;
                    let end = start + PAGE_SIZE;
                    owners.swap_remove(at);
                    if lo < start {
                        owners.push((lo, start));
                    }
                    if end < hi {
                        owners.push((end, hi));
                    }
                    p.revoke_pages(start, end);
                }
            } else {
                let base = (r % 512) * PAGE_SIZE;
                let off = if i % 3 == 0 {
                    0
                } else {
                    rnd(&mut seed) % PAGE_SIZE
                };
                let start = base + off;
                let end = start + (rnd(&mut seed) % (9 * PAGE_SIZE)) + 1;
                owners.push((start, end));
                p.admit_region(start, end);
            }
            for _ in 0..12 {
                let addr = rnd(&mut seed) % (520 * PAGE_SIZE);
                let len = match rnd(&mut seed) % 8 {
                    0 => 0,
                    1 => 1,
                    2 => 2,
                    3 => 4,
                    4 => 8,
                    5 => 16,
                    6 => 32,
                    _ => PAGE_SIZE,
                };
                let canonical = addr
                    .checked_add(len)
                    .is_some_and(|end| owners.iter().any(|&(lo, hi)| addr >= lo && end <= hi));
                assert!(!p.proves(addr, len) || canonical, "addr={addr:x} len={len}");
            }
        }
    }
}
