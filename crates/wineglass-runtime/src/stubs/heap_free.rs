//! FIFO first-fit index. Small lists retain the original VecDeque scan. Large
//! lists maintain a max-size tree over append-only, order-preserving slots.
//! Every internal node is the maximum free span in its children; the first
//! adequate leaf is therefore exactly the original FIFO first fit, never best
//! fit or address order. Stable compaction bounds tombstone overhead.
use std::collections::VecDeque;
const PROMOTE: usize = 128;
const DEMOTE: usize = 64;
pub(super) enum FreeList {
    Small(VecDeque<(u64, u64)>),
    Large(Indexed),
}
// Ordered slots never move except a stable compaction. Zero size denotes a
// removed slot; every real free span has positive length.
pub(super) struct Indexed {
    slots: Vec<(u64, u64)>,
    tree: Vec<u64>,
    capacity: usize,
    live: usize,
}
impl Indexed {
    fn from_slots(slots: Vec<(u64, u64)>) -> Self {
        let live = slots.len();
        let capacity = live.max(PROMOTE).next_power_of_two();
        let mut result = Self {
            slots,
            tree: vec![0; 2 * capacity],
            capacity,
            live,
        };
        result.rebuild();
        result
    }
    fn rebuild(&mut self) {
        let cap = self.capacity;
        self.tree.resize(2 * cap, 0);
        for (i, &(_, size)) in self.slots.iter().enumerate() {
            self.tree[cap + i] = size;
        }
        self.tree[cap + self.slots.len()..].fill(0);
        for node in (1..cap).rev() {
            self.tree[node] = self.tree[node * 2].max(self.tree[node * 2 + 1]);
        }
    }
    #[inline]
    fn update(&mut self, i: usize, size: u64) {
        let mut k = self.capacity + i;
        self.tree[k] = size;
        while k > 1 {
            k /= 2;
            let max = self.tree[2 * k].max(self.tree[2 * k + 1]);
            if self.tree[k] == max {
                break;
            }
            self.tree[k] = max;
        }
    }
    #[inline]
    pub(super) fn max(&self) -> u64 {
        self.tree[1]
    }
    pub(super) fn first_fit(&self, want: u64) -> Option<usize> {
        if self.max() < want {
            return None;
        }
        let mut node = 1;
        while node < self.capacity {
            node *= 2;
            if self.tree[node] < want {
                node += 1;
            }
        }
        Some(node - self.capacity)
    }
    fn push(&mut self, ptr: u64, size: u64) {
        debug_assert_ne!(size, 0);
        let i = self.slots.len();
        self.slots.push((ptr, size));
        self.live += 1;
        if i == self.capacity {
            self.capacity *= 2;
            self.rebuild();
        } else {
            self.update(i, size);
        }
    }
    fn remove(&mut self, i: usize) -> Option<(u64, u64)> {
        let span = *self.slots.get(i)?;
        if span.1 == 0 {
            return None;
        }
        self.slots[i].1 = 0;
        self.live -= 1;
        self.update(i, 0);
        Some(span)
    }
    fn compact(&mut self) {
        self.slots.retain(|&(_, size)| size != 0);
        self.capacity = self.slots.len().max(PROMOTE).next_power_of_two();
        self.rebuild();
    }
}
impl FreeList {
    pub(super) fn total_size(&self) -> u64 {
        match self {
            Self::Small(q) => q.iter().map(|&(_, n)| n).sum(),
            Self::Large(q) => q.slots.iter().map(|&(_, n)| n).sum(),
        }
    }

    pub(super) fn new() -> Self {
        Self::Small(VecDeque::new())
    }
    pub(super) fn is_empty(&self) -> bool {
        match self {
            Self::Small(q) => q.is_empty(),
            Self::Large(q) => q.live == 0,
        }
    }
    pub(super) fn push_back(&mut self, span: (u64, u64)) {
        match self {
            Self::Small(q) => {
                q.push_back(span);
                if q.len() >= PROMOTE {
                    *self =
                        Self::Large(Indexed::from_slots(std::mem::take(q).into_iter().collect()));
                }
            }
            Self::Large(q) => q.push(span.0, span.1),
        }
    }
    pub(super) fn remove(&mut self, i: usize) -> Option<(u64, u64)> {
        match self {
            Self::Small(q) => q.remove(i),
            Self::Large(q) => {
                let item = q.remove(i)?;
                if q.live <= DEMOTE {
                    let v = std::mem::take(&mut q.slots);
                    *self = Self::Small(v.into_iter().filter(|&(_, s)| s != 0).collect());
                } else if q.slots.len() > q.live.saturating_mul(2).saturating_add(PROMOTE) {
                    q.compact();
                }
                Some(item)
            }
        }
    }
    #[cfg(test)]
    pub(super) fn snapshot(&self) -> Vec<(u64, u64)> {
        match self {
            Self::Small(q) => q.iter().copied().collect(),
            Self::Large(q) => q.slots.iter().copied().filter(|&(_, s)| s != 0).collect(),
        }
    }
    pub(super) fn reclaim(&mut self, bump: &mut u64) -> u64 {
        fn merge(spans: &mut [(u64, u64)]) -> usize {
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
            count
        }
        match self {
            Self::Small(q) => {
                let count = merge(q.make_contiguous());
                q.truncate(count);
                if let Some(&(base, len)) = q.back() {
                    if base + len == *bump {
                        *bump = base;
                        q.pop_back();
                    }
                }
                q.iter().map(|&(_, n)| n).max().unwrap_or(0)
            }
            Self::Large(q) => {
                q.slots.retain(|&(_, size)| size != 0);
                let count = merge(&mut q.slots);
                q.slots.truncate(count);
                if let Some(&(base, len)) = q.slots.last() {
                    if base + len == *bump {
                        *bump = base;
                        q.slots.pop();
                    }
                }
                q.live = q.slots.len();
                if q.live <= DEMOTE {
                    let v = std::mem::take(&mut q.slots);
                    let max = v.iter().map(|&(_, n)| n).max().unwrap_or(0);
                    *self = Self::Small(v.into());
                    max
                } else {
                    q.capacity = q.live.max(PROMOTE).next_power_of_two();
                    q.rebuild();
                    q.max()
                }
            }
        }
    }
}
