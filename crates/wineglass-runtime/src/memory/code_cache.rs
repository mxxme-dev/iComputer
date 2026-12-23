//! Small two-way cache of raw ARM64 instruction words.
//! Replacing an index never invalidates another guest page at that index.

use super::PAGE_SIZE;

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

#[derive(Debug)]
pub(super) struct CodeCache(Box<[Set]>);
impl Default for CodeCache {
    fn default() -> Self {
        Self(std::iter::repeat_with(Set::default).take(SETS).collect())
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
        words[index]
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
