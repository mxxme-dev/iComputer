//! Small two-way cache of raw ARM64 instruction words.
//! Replacing an index never invalidates another guest page at that index.

use super::PAGE_SIZE;
use std::sync::atomic::{AtomicU64, Ordering};

// Stamps must never alias after a page is refilled OR a Machine's public
// GuestMemory is replaced. Allocate globally unique values lazily, only
// when the decoded-block experiment asks for validation. On exhaustion
// refuse stamping permanently; exact comparison remains authoritative.
static NEXT_GENERATION: AtomicU64 = AtomicU64::new(1);

fn fresh_generation() -> Option<u64> {
    let mut old = NEXT_GENERATION.load(Ordering::Relaxed);
    loop {
        let next = old.checked_add(1)?;
        match NEXT_GENERATION.compare_exchange_weak(old, next, Ordering::Relaxed, Ordering::Relaxed)
        {
            Ok(_) => return Some(old),
            Err(current) => old = current,
        }
    }
}

// Unity interleaves code across many images. Keep the two-way policy but
// allocate payloads lazily, bounded at 2 MiB for a full machine.
pub(super) const SETS: usize = 256;
// Page tags are guest addresses divided by PAGE_SIZE, so this is unreachable.
const EMPTY: u64 = u64::MAX;
const WORDS_PER_PAGE: usize = PAGE_SIZE as usize / 4;

#[derive(Debug)]
struct CachedPage {
    tag: u64,
    words: Option<Box<[u32; WORDS_PER_PAGE]>>,
}
impl Default for CachedPage {
    fn default() -> Self {
        Self {
            tag: EMPTY,
            words: None,
        }
    }
}
#[derive(Debug, Default)]
struct Set {
    recent: CachedPage,
    other: CachedPage,
}

// Optional sidecar keeps the normal hot raw-page cache layout identical.
// A pair holds stamped tags in most-recent request order; a filled tag
// always invalidates its old stamp even if it had previously been evicted.
#[derive(Clone, Copy, Debug, Default)]
struct StampSet {
    recent: (u64, u64),
    other: (u64, u64),
}

impl StampSet {
    fn forget(&mut self, tag: u64) {
        for entry in [&mut self.recent, &mut self.other] {
            if entry.0 == tag {
                entry.1 = 0;
            }
        }
    }

    fn generation(&mut self, tag: u64) -> Option<u64> {
        if self.recent.0 == tag && self.recent.1 != 0 {
            return Some(self.recent.1);
        }
        if self.other.0 == tag && self.other.1 != 0 {
            std::mem::swap(&mut self.recent, &mut self.other);
            return Some(self.recent.1);
        }
        let stamp = fresh_generation()?;
        self.other = self.recent;
        self.recent = (tag, stamp);
        Some(stamp)
    }
}

#[derive(Debug)]
pub(super) struct CodeCache(Box<[Set]>, Option<Box<[StampSet]>>);
impl Default for CodeCache {
    fn default() -> Self {
        Self(
            std::iter::repeat_with(Set::default).take(SETS).collect(),
            None,
        )
    }
}
impl CodeCache {
    #[inline]
    pub(super) fn get(&mut self, tag: u64, index: usize) -> Option<u32> {
        let set = &mut self.0[tag as usize & (SETS - 1)];
        if set.recent.tag != tag {
            if set.other.tag != tag {
                return None;
            }
            std::mem::swap(&mut set.recent, &mut set.other);
        }
        Some(set.recent.words.as_ref()?[index])
    }
    pub(super) fn fill(&mut self, tag: u64, index: usize, bytes: &[u8; PAGE_SIZE as usize]) -> u32 {
        let set = &mut self.0[tag as usize & (SETS - 1)];
        if set.recent.tag != EMPTY {
            std::mem::swap(&mut set.recent, &mut set.other);
        }
        let page = &mut set.recent;
        let words = page
            .words
            .get_or_insert_with(|| Box::new([0; WORDS_PER_PAGE]));
        for (word, input) in words.iter_mut().zip(bytes.chunks_exact(4)) {
            *word = u32::from_le_bytes(input.try_into().unwrap());
        }
        page.tag = tag;
        // Only fills can make a tag resident again after eviction or owner
        // revocation. Forget its old stamp before the raw word is returned.
        if let Some(stamps) = &mut self.1 {
            stamps[tag as usize & (SETS - 1)].forget(tag);
        }
        words[index]
    }
    /// Stamp the most recently fetched fully mapped/materialized code page.
    /// A miss is conservative: callers must compare bytes instead. The
    /// immediately preceding aligned instruction fetch makes hits O(1).
    #[inline]
    pub(super) fn recent_generation(&mut self, tag: u64) -> Option<u64> {
        let index = tag as usize & (SETS - 1);
        if self.0[index].recent.tag != tag {
            return None;
        }
        let stamps = self
            .1
            .get_or_insert_with(|| vec![StampSet::default(); SETS].into_boxed_slice());
        stamps[index].generation(tag)
    }

    #[inline]
    pub(super) fn invalidate(&mut self, tag: u64) {
        let set = &mut self.0[tag as usize & (SETS - 1)];
        if set.recent.tag == tag {
            set.recent.tag = EMPTY;
            std::mem::swap(&mut set.recent, &mut set.other);
        } else if set.other.tag == tag {
            set.other.tag = EMPTY;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn code_cache_retains_most_recent_way_and_reuses_decode_storage() {
        let mut cache = CodeCache::default();
        let a = 1;
        let b = a + SETS as u64;
        let c = b + SETS as u64;
        let mut bytes = [0; PAGE_SIZE as usize];
        bytes[..4].copy_from_slice(&0x1122_3344u32.to_le_bytes());
        assert_eq!(cache.fill(a, 0, &bytes), 0x1122_3344);
        bytes[..4].copy_from_slice(&0x5566_7788u32.to_le_bytes());
        assert_eq!(cache.fill(b, 0, &bytes), 0x5566_7788);
        assert_eq!(cache.get(a, 0), Some(0x1122_3344));
        let displaced = cache.0[1].other.words.as_ref().unwrap().as_ptr();
        bytes[..4].copy_from_slice(&0x99aa_bbccu32.to_le_bytes());
        assert_eq!(cache.fill(c, 0, &bytes), 0x99aa_bbcc);
        assert_eq!(
            cache.0[1].recent.words.as_ref().unwrap().as_ptr(),
            displaced
        );
        assert_eq!(cache.get(b, 0), None);
        assert_eq!(cache.get(a, 0), Some(0x1122_3344));
        assert_eq!(cache.get(c, 0), Some(0x99aa_bbcc));
    }
}
