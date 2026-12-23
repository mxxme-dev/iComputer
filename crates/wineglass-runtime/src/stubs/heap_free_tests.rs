//! Differential proof against the original VecDeque allocator. The reference
//! intentionally preserves its exact first-fit/split/reclaim ordering.
use super::{HeapState, HEAP_BASE, HEAP_SIZE};
struct ReferenceHeap {
    bump: u64,
    freed: std::collections::VecDeque<(u64, u64)>,
    // May be stale above the true maximum; never lower. Tighten after a miss.
    free_upper_bound: u64,
    live: std::collections::HashMap<u64, u64>,
}
impl ReferenceHeap {
    pub fn new() -> Self {
        Self {
            // Keep general allocations clear of framework metadata and objects.
            bump: HEAP_BASE + 0x10_0000,
            freed: std::collections::VecDeque::new(),
            free_upper_bound: 0,
            live: std::collections::HashMap::new(),
        }
    }
    fn round16(n: u64) -> u64 {
        ((n.max(1)) + 15) & !15u64
    }
    fn push_free(&mut self, ptr: u64, size: u64) {
        self.free_upper_bound = self.free_upper_bound.max(size);
        self.freed.push_back((ptr, size));
    }

    fn first_fit(&mut self, want: u64) -> Option<usize> {
        if self.free_upper_bound < want {
            return None;
        }
        let mut largest = 0;
        let pos = self.freed.iter().position(|&(_, size)| {
            largest = largest.max(size);
            size >= want
        });
        if pos.is_none() {
            self.free_upper_bound = largest;
        }
        pos
    }

    fn alloc_aligned(&mut self, size: u64, align: u64) -> u64 {
        if align <= 16 {
            return self.alloc(size);
        }
        if size > HEAP_SIZE || align > HEAP_SIZE {
            return 0;
        }
        let need = Self::round16(size);
        let raw = self.alloc(need + align - 16);
        if raw == 0 {
            return 0;
        }
        let ptr = (raw + align - 1) & !(align - 1);
        let end = raw + need + align - 16;
        self.live.remove(&raw);
        if ptr > raw {
            self.push_free(raw, ptr - raw);
        }
        if ptr + need < end {
            self.push_free(ptr + need, end - ptr - need);
        }
        self.live.insert(ptr, size);
        ptr
    }
    // Keep FIFO first-fit on the hot path. At the high-water mark, combine
    // adjacent holes and return the free tail to the bump allocator. Never
    // relocate a live guest allocation: native code can hold interior pointers.
    fn reclaim_free_ranges(&mut self) {
        let spans = self.freed.make_contiguous();
        spans.sort_unstable_by_key(|&(base, _)| base);
        let mut count = 0;
        for i in 0..spans.len() {
            let (base, len) = spans[i];
            if count > 0 && spans[count - 1].0 + spans[count - 1].1 == base {
                spans[count - 1].1 += len;
            } else {
                spans[count] = (base, len);
                count += 1;
            }
        }
        self.freed.truncate(count);
        if let Some(&(base, len)) = self.freed.back() {
            if base + len == self.bump {
                self.bump = base;
                self.freed.pop_back();
            }
        }
        self.free_upper_bound = self.freed.iter().map(|&(_, n)| n).max().unwrap_or(0);
    }

    pub fn alloc(&mut self, size: u64) -> u64 {
        if size > HEAP_SIZE {
            return 0;
        }
        let want = Self::round16(size);
        let limit = HEAP_BASE + HEAP_SIZE - 0x3000;
        let mut fit = self.first_fit(want);
        if fit.is_none() && want > limit - self.bump && !self.freed.is_empty() {
            self.reclaim_free_ranges();
            fit = self.first_fit(want);
        }
        let ptr = if let Some(pos) = fit {
            let (ptr, sz) = self.freed.remove(pos).expect("first-fit index");
            if sz > want {
                self.push_free(ptr + want, sz - want);
            }
            ptr
        } else {
            if want > limit - self.bump {
                return 0;
            }
            let ptr = self.bump;
            self.bump += want;
            ptr
        };
        self.live.insert(ptr, size);
        ptr
    }
    pub fn free(&mut self, ptr: u64) {
        if let Some(sz) = self.live.remove(&ptr) {
            self.push_free(ptr, Self::round16(sz));
        }
    }
}

fn assert_state(old: &ReferenceHeap, new: &HeapState) {
    assert_eq!(old.bump, new.bump);
    assert_eq!(old.live, new.live);
    assert_eq!(
        old.freed.iter().copied().collect::<Vec<_>>(),
        new.freed.snapshot()
    );
    assert_eq!(
        old.freed.iter().map(|&(_, n)| n).sum::<u64>(),
        new.freed.total_size()
    );
}

#[test]
fn heap_index_random_fifo_alignment_and_pressure_parity() {
    for seed in [1u64, 3, 7, 17, 99, 1919] {
        for pressure in [false, true] {
            let (mut old, mut new) = (ReferenceHeap::new(), HeapState::new());
            let mut rng = seed;
            let mut random = || {
                rng = rng.wrapping_mul(6364136223846793005).wrapping_add(1);
                rng >> 32
            };
            let n = if pressure { 128 } else { 320 };
            let mut pointers = vec![None; n];
            for i in 0..n + 4000 {
                let slot = if i < n { i } else { random() as usize % n };
                if let Some(ptr) = pointers[slot].take() {
                    old.free(ptr);
                    new.free(ptr);
                } else {
                    let r = random();
                    let size = if r % 37 == 0 {
                        0
                    } else if r % 127 == 0 {
                        HEAP_SIZE + 1
                    } else if pressure {
                        (r % 256) * 65536 + 1
                    } else {
                        (r % 8192) + 1
                    };
                    let align = 1 << (4 + r % 5);
                    let a = old.alloc_aligned(size, align);
                    let b = new.alloc_aligned(size, align);
                    assert_eq!(a, b, "seed={seed} pressure={pressure} op={i}");
                    pointers[slot] = Some(a);
                }
                if i % 19 == 0 {
                    assert_state(&old, &new);
                }
            }
            for ptr in pointers.into_iter().flatten() {
                old.free(ptr);
                new.free(ptr);
            }
            assert_state(&old, &new);
        }
    }
}

#[test]
fn heap_index_fifo_compaction_demote_and_dirty_reclaim_parity() {
    let (mut old, mut new) = (ReferenceHeap::new(), HeapState::new());
    let mut pointers = Vec::new();
    for i in 0..600 {
        let size = 16 + (i % 13) * 16;
        let a = old.alloc(size);
        assert_eq!(a, new.alloc(size));
        pointers.push(a);
    }
    for &p in &pointers {
        old.free(p);
        new.free(p);
    }
    for i in 0..600 {
        let a = old.alloc(16);
        assert_eq!(a, new.alloc(16));
        if i % 17 == 0 {
            assert_state(&old, &new);
        }
    }
    assert_state(&old, &new);

    let (mut old, mut new) = (ReferenceHeap::new(), HeapState::new());
    let mut holes = Vec::new();
    for _ in 0..150 {
        let p = old.alloc(32);
        assert_eq!(p, new.alloc(32));
        holes.push(p);
    }
    let chunk = 9 * 1024 * 1024;
    let mut large = Vec::new();
    for _ in 0..3 {
        let p = old.alloc(chunk);
        assert_eq!(p, new.alloc(chunk));
        large.push(p);
    }
    let guard = old.alloc(16);
    assert_eq!(guard, new.alloc(16));
    let tail = old.alloc(HEAP_BASE + HEAP_SIZE - 0x3000 - old.bump);
    assert_eq!(tail, new.alloc(HEAP_BASE + HEAP_SIZE - 0x3000 - new.bump));
    for p in holes
        .into_iter()
        .chain([large[2], large[0], large[1], 0, 0xdeadbeef])
    {
        old.free(p);
        new.free(p);
    }
    // Reclaim succeeds, then repeated exhaustion requests have no mutation.
    let wanted = 26_214_423;
    let p = old.alloc(wanted);
    assert_eq!(p, new.alloc(wanted));
    assert_ne!(p, 0);
    for _ in 0..20 {
        assert_eq!(old.alloc(chunk), new.alloc(chunk));
        assert_state(&old, &new);
    }
    // New free/split and aligned allocation mark reclaim dirty again.
    old.free(p);
    new.free(p);
    let p = old.alloc_aligned(1024, 256);
    assert_eq!(p, new.alloc_aligned(1024, 256));
    old.free(p);
    new.free(p);
    old.free(tail);
    new.free(tail);
    let a = old.alloc(4096);
    assert_eq!(a, new.alloc(4096)); // bump may grow after tail reclaim
    assert_state(&old, &new);
}
