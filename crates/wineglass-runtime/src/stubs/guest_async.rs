//! Bounded guest-local dispatch mailbox, with explicit serial/concurrent queue identities. Native adapters submit actual
//! guest entry points and transfer optional owned scratch; the guest scheduler
//! alone runs them on independent cooperative CPU/stack contexts.
use std::collections::{BTreeMap, BTreeSet, VecDeque};

const MAX_WORK: usize = 256;
const MAX_PER_QUEUE: usize = 64;

#[derive(Debug)]
pub struct GuestAsyncJob {
    pub queue: u64,
    pub entry: u64,
    pub argument: u64,
    /// A unique guest scratch allocation transferred to the scheduler. It is
    /// released once after the callback exits or its queue faults.
    pub scratch: Option<u64>,
}

#[derive(Default)]
pub struct GuestAsyncMailbox {
    pending: VecDeque<GuestAsyncJob>,
    occupied: BTreeMap<u64, usize>,
    concurrent: BTreeMap<u64, u16>,
    poisoned: BTreeSet<u64>,
}
impl GuestAsyncMailbox {
    /// The only concurrent identities are explicitly registered global queues.
    /// A numeric address alone never changes a private queue's scheduling policy.
    pub fn register_concurrent(&mut self, queue: u64, priority: u16) -> bool {
        if queue == 0
            || self.poisoned.contains(&queue)
            || self.occupied.contains_key(&queue)
            || self.pending.iter().any(|j| j.queue == queue)
        {
            return false;
        }
        match self.concurrent.get(&queue) {
            Some(&existing) => existing == priority,
            None => {
                self.concurrent.insert(queue, priority);
                true
            }
        }
    }
    pub(crate) fn concurrent_priority(&self, queue: u64) -> Option<u16> {
        self.concurrent.get(&queue).copied()
    }
    fn active_count(&self) -> usize {
        self.occupied.values().sum()
    }
    fn start(&mut self, queue: u64) {
        *self.occupied.entry(queue).or_default() += 1;
    }
    pub fn submit(&mut self, job: GuestAsyncJob) -> Result<(), GuestAsyncJob> {
        if job.queue == 0
            || job.entry == 0
            || job.entry & 3 != 0
            || self.poisoned.contains(&job.queue)
            || self.pending.len() + self.active_count() >= MAX_WORK
            || self.pending.iter().filter(|j| j.queue == job.queue).count() >= MAX_PER_QUEUE
        {
            return Err(job);
        }
        self.pending.push_back(job);
        Ok(())
    }
    /// Idle synchronous work may execute on the caller just as libdispatch's
    /// optimization permits, but it cannot overtake prior queued work or run
    /// concurrently with another operation on the serial queue.
    pub fn begin_sync(&mut self, queue: u64) -> bool {
        if queue == 0
            || self.active_count() >= MAX_WORK
            || self.poisoned.contains(&queue)
            || self.concurrent.contains_key(&queue)
            || self.pending.iter().any(|j| j.queue == queue)
            || self.occupied.contains_key(&queue)
        {
            return false;
        }
        self.start(queue);
        true
    }
    pub fn end_sync(&mut self, queue: u64) {
        self.complete(queue);
    }
    pub(crate) fn take_ready(&mut self) -> Option<GuestAsyncJob> {
        let at = self.pending.iter().position(|j| {
            self.concurrent.contains_key(&j.queue) || !self.occupied.contains_key(&j.queue)
        })?;
        let job = self.pending.remove(at)?;
        debug_assert!(!self.poisoned.contains(&job.queue));
        self.start(job.queue);
        Some(job)
    }
    pub(crate) fn complete(&mut self, queue: u64) {
        if let Some(count) = self.occupied.get_mut(&queue) {
            *count -= 1;
            if *count == 0 {
                self.occupied.remove(&queue);
            }
        }
    }
    /// Worker failure cannot fabricate completion or start later operations on
    /// that failed serial queue. Return its abandoned jobs for exact cleanup.
    pub(crate) fn abort_queue(&mut self, queue: u64) -> Vec<GuestAsyncJob> {
        self.occupied.remove(&queue);
        self.poisoned.insert(queue);
        let mut dropped = Vec::new();
        let mut i = 0;
        while i < self.pending.len() {
            if self.pending[i].queue == queue {
                dropped.push(self.pending.remove(i).unwrap());
            } else {
                i += 1;
            }
        }
        dropped
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn job(queue: u64, argument: u64) -> GuestAsyncJob {
        GuestAsyncJob {
            queue,
            entry: 0x1000,
            argument,
            scratch: None,
        }
    }
    #[test]
    fn certified_global_queue_starts_multiple_workers_without_weakening_serial() {
        let mut m = GuestAsyncMailbox::default();
        assert!(m.register_concurrent(9, 37));
        assert_eq!(m.concurrent_priority(9), Some(37));
        assert!(!m.register_concurrent(0, 37));
        m.submit(job(7, 1)).unwrap();
        m.submit(job(7, 2)).unwrap();
        m.submit(job(9, 3)).unwrap();
        m.submit(job(9, 4)).unwrap();
        assert_eq!(m.take_ready().unwrap().argument, 1);
        assert_eq!(m.take_ready().unwrap().argument, 3);
        assert_eq!(m.take_ready().unwrap().argument, 4);
        assert_eq!(m.active_count(), 3);
        assert!(m.take_ready().is_none());
        m.complete(9);
        assert_eq!(m.active_count(), 2);
        m.complete(9);
        m.complete(7);
        assert_eq!(m.take_ready().unwrap().argument, 2);
        m.complete(7);
        assert_eq!(m.active_count(), 0);
    }
    #[test]
    fn serial_mailbox_preserves_fifo_and_excludes_sync() {
        let mut m = GuestAsyncMailbox::default();
        assert!(m.begin_sync(7));
        m.submit(job(7, 1)).unwrap();
        m.submit(job(7, 2)).unwrap();
        m.submit(job(8, 3)).unwrap();
        let j = m.take_ready().unwrap();
        assert_eq!(j.argument, 3);
        assert!(m.take_ready().is_none());
        m.end_sync(7);
        assert_eq!(m.take_ready().unwrap().argument, 1);
        assert!(!m.begin_sync(7));
        assert!(m.take_ready().is_none());
        m.complete(7);
        assert_eq!(m.take_ready().unwrap().argument, 2);
        m.complete(7);
        assert!(m.begin_sync(7));
        m.end_sync(7);
        m.complete(8);
        for i in 0..MAX_PER_QUEUE {
            m.submit(job(7, i as u64)).unwrap();
        }
        assert!(m.submit(job(7, 99)).is_err());
        let abandoned = m.abort_queue(7);
        assert_eq!(abandoned.len(), MAX_PER_QUEUE);
        assert!(m.submit(job(7, 1)).is_err());
        assert!(!m.begin_sync(7));
    }
}
