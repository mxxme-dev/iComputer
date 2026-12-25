//! Cooperative guest pthreads. CPU contexts and stacks are private; guest memory and
//! imports are shared. Blocking operations park the current context instead of blocking
//! the host/UI thread. This is not a host pthread or real-time scheduling implementation.
mod guest_wait;
mod mach_semaphore;
mod sleep;
mod unfair_lock;
#[cfg(test)]
mod worker_slice_tests;

use super::{CpuState, ExecError, Machine, EXIT_SENTINEL};
use crate::stubs::{pthread_attrs, GuestAsyncJob, StubOutcome};
use std::collections::{BTreeMap, BTreeSet, VecDeque};

const MAIN: u64 = 1;
const EAGAIN: u64 = 35;
const EBUSY: u64 = 16;
const EDEADLK: u64 = 11;
const EINVAL: u64 = 22;
const EPERM: u64 = 1;
const ESRCH: u64 = 3;
const ENOTSUP: u64 = 45;
const MAX_THREADS: usize = 64;
const MAX_TLS_KEYS: u64 = 128;
const TLS_DESTRUCTOR_PASSES: u8 = 4;
const SLICE: usize = 2048;
const PRIORITY_BURST: u8 = 3;
const DEFAULT_GUEST_PRIORITY: u16 = 31;

#[derive(Clone, Copy, Default)]
struct Lock {
    kind: u32,
    owner: u64,
    depth: u32,
}

#[derive(Clone, Copy)]
enum Wait {
    Mutex(u64),
    ObjcMonitor(u64),
    UnfairLock(u64),
    Semaphore(u32),
    TimedSemaphore {
        name: u32,
        deadline: u64,
    },
    Sleep(std::time::Instant),
    Stub,
    Condition {
        condition: u64,
        mutex: u64,
    },
    Join {
        thread: u64,
        completion: JoinCompletion,
    },
}

impl Wait {
    fn semaphore_name(self) -> Option<u32> {
        match self {
            Wait::Semaphore(name) | Wait::TimedSemaphore { name, .. } => Some(name),
            _ => None,
        }
    }
}

#[derive(Clone, Copy)]
enum JoinCompletion {
    PthreadResult(u64),
    ClearLibcppHandle(u64),
}

#[derive(Clone, Copy)]
enum TlsDestructor {
    None,
    Guest(u64),
    Libcpp,
}

// Darwin bsdthread_create uses the low 16 bits of the requested priority
// and sets fixed rather than time-sharing scheduling for FIFO/RR. Model
// this as a guest scheduling preference, not host realtime/preemption.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct Schedule {
    priority: u16,
    fixed: bool,
}

impl Schedule {
    fn from_attrs(attrs: pthread_attrs::PthreadAttrs) -> Self {
        match attrs.priority {
            Some(priority) => Self {
                priority: priority as u16,
                fixed: attrs.policy != pthread_attrs::SCHED_OTHER,
            },
            None => Self {
                priority: DEFAULT_GUEST_PRIORITY,
                fixed: false,
            },
        }
    }
}

struct Worker {
    cpu: Option<CpuState>,
    entry: u64,
    schedule: Schedule,
    stack: u64,
    stack_top: u64,
    detached: bool,
    result: Option<u64>,
    exiting: Option<u64>,
    tls_pass: u8,
    tls_seen: BTreeSet<u64>,
}

mod wait_queue {
    use super::{VecDeque, Wait, MAIN};
    use std::ops::Deref;

    #[derive(Default)]
    pub(super) struct WaitQueue {
        entries: VecDeque<(u64, Wait)>,
        // Consulted at guest instruction cadence; update only on mutation.
        pub(super) main_blocked: bool,
        pub(super) generation: u64,
    }

    impl Deref for WaitQueue {
        type Target = VecDeque<(u64, Wait)>;

        fn deref(&self) -> &Self::Target {
            &self.entries
        }
    }

    impl WaitQueue {
        pub(super) fn push_back(&mut self, entry: (u64, Wait)) {
            if entry.0 == MAIN {
                debug_assert!(!self.main_blocked);
                self.main_blocked = true;
            }
            self.entries.push_back(entry);
            self.generation = self.generation.wrapping_add(1);
        }

        pub(super) fn remove(&mut self, index: usize) -> Option<(u64, Wait)> {
            let entry = self.entries.remove(index)?;
            self.generation = self.generation.wrapping_add(1);
            if entry.0 == MAIN {
                self.main_blocked = false;
            }
            Some(entry)
        }

        pub(super) fn discard_thread(&mut self, id: u64) {
            self.entries.retain(|&(thread, _)| thread != id);
            self.generation = self.generation.wrapping_add(1);
            if id == MAIN {
                self.main_blocked = false;
            }
        }
    }
}

pub(super) struct Threads {
    active: u64,
    main_stack: (u64, u64),
    next_id: u64,
    addressable: bool,
    workers: BTreeMap<u64, Worker>,
    dispatch_workers: BTreeMap<u64, GuestAsyncJob>,
    ready: VecDeque<u64>,
    stub_waits: BTreeMap<u64, guest_wait::ActiveWait>,
    priority_burst: u8,
    blocked: wait_queue::WaitQueue,
    semaphores: mach_semaphore::Semaphores,
    locks: BTreeMap<u64, Lock>,
    objc_monitors: BTreeMap<u64, Lock>,
    unfair_locks: unfair_lock::UnfairLocks,
    // Guest-only send-right names below the semaphore namespace (0x1000+).
    thread_ports: BTreeMap<u32, (Option<u64>, u32)>,
    worker_yield_requested: bool,
    legacy_sched_yield: bool,
    destroyed_locks: BTreeSet<u64>,
    conditions: BTreeSet<u64>,
    names: BTreeMap<u64, String>,
    cancellation_disabled: BTreeSet<u64>,
    tsd_bases: BTreeMap<u64, u64>,
    errno_slots: BTreeMap<u64, u64>,
    keys: BTreeMap<u64, TlsDestructor>,
    libcpp_key: Option<u64>,
    main_status: Option<u64>,
}

impl Default for Threads {
    fn default() -> Self {
        Self {
            active: MAIN,
            main_stack: (0, 0),
            next_id: MAIN + 1,
            addressable: false,
            workers: BTreeMap::new(),
            dispatch_workers: BTreeMap::new(),
            ready: VecDeque::new(),
            stub_waits: BTreeMap::new(),
            priority_burst: 0,
            blocked: wait_queue::WaitQueue::default(),
            semaphores: mach_semaphore::Semaphores::default(),
            locks: BTreeMap::new(),
            objc_monitors: BTreeMap::new(),
            unfair_locks: unfair_lock::UnfairLocks::default(),
            thread_ports: BTreeMap::new(),
            worker_yield_requested: false,
            legacy_sched_yield: std::env::var_os("WINEGLASS_LEGACY_SCHED_YIELD").as_deref()
                == Some(std::ffi::OsStr::new("1")),
            destroyed_locks: BTreeSet::new(),
            conditions: BTreeSet::new(),
            names: BTreeMap::new(),
            cancellation_disabled: BTreeSet::new(),
            tsd_bases: BTreeMap::new(),
            errno_slots: BTreeMap::new(),
            keys: BTreeMap::new(),
            libcpp_key: None,
            main_status: None,
        }
    }
}

impl Threads {
    fn next_ready(&mut self) -> Option<u64> {
        if self.ready.len() <= 1 || self.priority_burst >= PRIORITY_BURST {
            self.priority_burst = 0;
            return self.ready.pop_front();
        }
        let mut best = 0;
        for i in 1..self.ready.len() {
            if self.workers[&self.ready[i]].schedule > self.workers[&self.ready[best]].schedule {
                best = i;
            }
        }
        // Keep equal priorities FIFO. Force the oldest runnable thread
        // through periodically if a newer high-priority thread keeps winning.
        if best == 0 {
            self.priority_burst = 0;
            self.ready.pop_front()
        } else {
            self.priority_burst += 1;
            self.ready.remove(best)
        }
    }

    fn available_key(&self) -> Option<u64> {
        // Keep low system slots separate from dynamically allocated keys.
        (256..256 + MAX_TLS_KEYS).find(|key| !self.keys.contains_key(key))
    }

    pub(super) fn main_waiting(&self) -> bool {
        self.blocked.main_blocked
    }

    pub(super) fn on_main_thread(&self) -> bool {
        self.active == MAIN
    }

    pub(super) fn cxx_stack(&self) -> Option<std::ops::Range<u64>> {
        if self.active == MAIN {
            let (top, size) = self.main_stack;
            (size != 0).then_some(top.checked_sub(size)?..top)
        } else {
            let w = self.workers.get(&self.active)?;
            (w.result.is_none()).then_some(w.stack..w.stack_top)
        }
    }

    pub(super) fn current_id(&self) -> u64 {
        self.active
    }

    pub(super) fn discard_callback_wait(&mut self) {
        self.blocked.discard_thread(self.active);
        self.stub_waits.remove(&self.active);
        if self.active == MAIN {
            self.main_status = None;
        }
    }

    fn waiting(&self, id: u64) -> bool {
        if id == MAIN {
            self.main_waiting()
        } else {
            self.blocked.iter().any(|&(thread, _)| thread == id)
        }
    }

    fn park(&mut self, wait: Wait) {
        debug_assert!(!self.waiting(self.active));
        self.blocked.push_back((self.active, wait));
    }

    fn resume(&mut self, id: u64, status: Option<u64>) {
        if id == MAIN {
            self.main_status = status;
        } else if let Some(worker) = self.workers.get_mut(&id) {
            if let (Some(cpu), Some(status)) = (&mut worker.cpu, status) {
                cpu.x[0] = status;
            }
            self.ready.push_back(id);
        }
    }

    fn acquire_for(&mut self, mutex: u64, id: u64) {
        let lock = self
            .locks
            .get_mut(&mutex)
            .expect("an enqueued mutex cannot be destroyed");
        debug_assert_eq!(lock.owner, 0);
        lock.owner = id;
        lock.depth = 1;
        self.resume(id, None);
    }

    fn grant_next(&mut self, mutex: u64) {
        if let Some(index) = self
            .blocked
            .iter()
            .position(|&(_, wait)| matches!(wait, Wait::Mutex(addr) if addr == mutex))
        {
            let (id, _) = self.blocked.remove(index).unwrap();
            self.acquire_for(mutex, id);
        }
    }

    fn unlock(&mut self, mutex: u64) -> u64 {
        let Some(lock) = self.locks.get_mut(&mutex) else {
            return EINVAL;
        };
        if lock.owner != self.active {
            return EPERM;
        }
        lock.depth -= 1;
        if lock.depth == 0 {
            lock.owner = 0;
            self.grant_next(mutex);
        }
        0
    }

    fn mach_thread_self(&mut self) -> u64 {
        if let Some((&name, (_, refs))) = self
            .thread_ports
            .iter_mut()
            .find(|(_, (id, _))| *id == Some(self.active))
        {
            let Some(next) = refs.checked_add(1) else {
                return 0;
            };
            *refs = next;
            return u64::from(name);
        }
        let Some(name) = (0x200..0x1000).find(|name| !self.thread_ports.contains_key(name)) else {
            return 0;
        };
        self.thread_ports.insert(name, (Some(self.active), 1));
        u64::from(name)
    }

    fn retire_thread_identity(&mut self, id: u64) {
        // Outstanding send rights become dead names; a recycled pthread address
        // must never inherit an earlier thread's rights or monitor ownership.
        for (owner, _) in self.thread_ports.values_mut() {
            if *owner == Some(id) {
                *owner = None;
            }
        }
        for lock in self.objc_monitors.values_mut() {
            if lock.owner == id {
                lock.owner = u64::MAX;
            }
        }
        self.unfair_locks.retire_owner(id);
    }

    fn mach_port_deallocate(&mut self, task: u64, name: u64) -> u64 {
        if task != u64::from(crate::stubs::MACH_TASK_SELF_PORT) {
            return 4;
        } // KERN_INVALID_ARGUMENT
        let Ok(name) = u32::try_from(name) else {
            return 15;
        };
        // Only send rights acquired with mach_thread_self are modeled here.
        let Some((_, refs)) = self.thread_ports.get_mut(&name) else {
            return 15;
        }; // KERN_INVALID_NAME
        *refs -= 1;
        if *refs == 0 {
            self.thread_ports.remove(&name);
        }
        0
    }

    fn objc_sync_enter(&mut self, object: u64) -> Result<u64, ExecError> {
        if object == 0 {
            return Ok(0);
        } // @synchronized(nil) is a no-op.
        let lock = self.objc_monitors.entry(object).or_default();
        if lock.owner == 0 {
            lock.owner = self.active;
            lock.depth = 1;
        } else if lock.owner == self.active {
            lock.depth = lock
                .depth
                .checked_add(1)
                .ok_or(ExecError::Pthread("Objective-C monitor recursion overflow"))?;
        } else {
            self.park(Wait::ObjcMonitor(object));
        }
        Ok(0)
    }

    fn objc_sync_exit(&mut self, object: u64) -> u64 {
        if object == 0 {
            return 0;
        }
        let Some(lock) = self.objc_monitors.get_mut(&object) else {
            return u64::MAX;
        };
        if lock.owner != self.active {
            return u64::MAX;
        } // OBJC_SYNC_NOT_OWNING_THREAD_ERROR
        lock.depth -= 1;
        if lock.depth == 0 {
            if let Some(index) = self
                .blocked
                .iter()
                .position(|&(_, wait)| matches!(wait, Wait::ObjcMonitor(addr) if addr == object))
            {
                let (id, _) = self.blocked.remove(index).unwrap();
                lock.owner = id;
                lock.depth = 1;
                self.resume(id, None);
            } else {
                self.objc_monitors.remove(&object);
            }
        }
        0
    }

    fn signal(&mut self, condition: u64, broadcast: bool) {
        while let Some(index) = self.blocked.iter().position(|&(_, wait)| {
            matches!(wait, Wait::Condition { condition: address, .. } if address == condition)
        }) {
            let (id, Wait::Condition { mutex, .. }) = self.blocked.remove(index).unwrap() else {
                unreachable!()
            };
            if self.locks[&mutex].owner == 0 {
                self.acquire_for(mutex, id);
            } else {
                self.blocked.push_back((id, Wait::Mutex(mutex)));
            }
            if !broadcast {
                break;
            }
        }
    }

    fn joiner(&self, id: u64) -> Option<usize> {
        self.blocked
            .iter()
            .position(|&(_, wait)| matches!(wait, Wait::Join { thread, .. } if thread == id))
    }

    fn has_mutex_waiter(&self, addr: u64) -> bool {
        self.blocked.iter().any(|&(_, wait)| {
            matches!(wait, Wait::Mutex(mutex) | Wait::Condition { mutex, .. } if mutex == addr)
        })
    }

    fn has_condition_waiter(&self, addr: u64) -> bool {
        self.blocked.iter().any(
            |&(_, wait)| matches!(wait, Wait::Condition { condition, .. } if condition == addr),
        )
    }
}

impl Machine {
    pub(super) fn pthread_call(
        &mut self,
        op: &str,
        args: [u64; 8],
        return_pc: u64,
    ) -> Result<(), ExecError> {
        let op = op.trim_start_matches('_');
        let [a, mut b, c, d, ..] = args;
        let cxx = op.starts_with("ZN");
        let op = match op {
            "ZNSt3__115recursive_mutexC1Ev" | "ZNSt3__115recursive_mutexC2Ev" => {
                "cxx_recursive_mutex_init"
            }
            "ZNSt3__115recursive_mutex4lockEv" => "pthread_mutex_lock",
            "ZNSt3__115recursive_mutex6unlockEv" => "pthread_mutex_unlock",
            "ZNSt3__115recursive_mutexD1Ev" | "ZNSt3__115recursive_mutexD2Ev" => {
                "pthread_mutex_destroy"
            }
            "ZNSt3__15mutex4lockEv" => "pthread_mutex_lock",
            "ZNSt3__15mutex6unlockEv" => "pthread_mutex_unlock",
            "ZNSt3__15mutexD1Ev" => "pthread_mutex_destroy",
            "ZNSt3__118condition_variable10notify_oneEv" => "pthread_cond_signal",
            "ZNSt3__118condition_variable10notify_allEv" => "pthread_cond_broadcast",
            "ZNSt3__118condition_variableD1Ev" => "pthread_cond_destroy",
            "ZNSt3__118condition_variable4waitERNS_11unique_lockINS_5mutexEEE" => {
                if self.memory.read_bytes(
                    b.checked_add(8)
                        .ok_or(ExecError::Pthread("bad unique_lock"))?,
                    1,
                )?[0]
                    != 1
                {
                    return Err(ExecError::Pthread(
                        "condition_variable wait without an owned unique_lock",
                    ));
                }
                b = self.memory.read_u64(b)?;
                "pthread_cond_wait"
            }
            _ => op,
        };
        let active = self.threads.active;
        let status = match op {
            "sched_yield" => {
                if !self.threads.legacy_sched_yield {
                    if active == MAIN {
                        self.next_thread_slice = self.steps;
                    } else {
                        self.threads.worker_yield_requested = true;
                    }
                }
                0
            }
            "mach_thread_self" => self.threads.mach_thread_self(),
            "mach_port_deallocate" => self.threads.mach_port_deallocate(a, b),
            "objc_sync_enter" => self.threads.objc_sync_enter(a)?,
            "objc_sync_exit" => self.threads.objc_sync_exit(a),
            "os_unfair_lock_lock"
            | "os_unfair_lock_trylock"
            | "os_unfair_lock_unlock"
            | "wineglass_nslock_lock"
            | "wineglass_nslock_trylock"
            | "wineglass_nslock_unlock" => self.unfair_lock_call(op, a)?,
            "dispatch_retain" | "dispatch_release" => {
                self.dispatch_object_ref(a, op == "dispatch_retain")?
            }
            "$sSo21OS_dispatch_semaphoreC8DispatchE4waityyF" => {
                self.swift_dispatch_semaphore_call(true, self.cpu.x[20])?
            }
            "$sSo21OS_dispatch_semaphoreC8DispatchE6signalSiyF" => {
                self.swift_dispatch_semaphore_call(false, self.cpu.x[20])?
            }
            "dispatch_semaphore_create"
            | "dispatch_semaphore_wait"
            | "dispatch_semaphore_signal" => self.dispatch_semaphore_call(op, a, b),
            "semaphore_create" | "semaphore_destroy" | "semaphore_signal" | "semaphore_wait" => {
                self.mach_semaphore_call(op, a, b, c, d)
            }
            "usleep" => self.pthread_usleep(a as u32)?,
            "nanosleep" => self.pthread_nanosleep(a, b)?,
            "pthread_create" => self.pthread_create(a, b, c, d),
            "pthread_join" => self.pthread_join(a, JoinCompletion::PthreadResult(b)),
            "ZNSt3__16thread4joinEv" => {
                let handle = if a == 0 {
                    None
                } else {
                    self.memory.read_u64(a).ok()
                };
                let status = match handle {
                    Some(handle) if handle != 0 => {
                        self.pthread_join(handle, JoinCompletion::ClearLibcppHandle(a))
                    }
                    _ => EINVAL,
                };
                if status != 0 {
                    return Err(Self::cxx_join_error(status));
                }
                0
            }
            "pthread_detach" => {
                if self.threads.joiner(a).is_some() {
                    EINVAL
                } else if let Some(worker) = self.threads.workers.get_mut(&a) {
                    if worker.detached {
                        EINVAL
                    } else {
                        worker.detached = true;
                        if worker.result.is_some() {
                            self.threads.workers.remove(&a);
                            self.threads.names.remove(&a);
                        }
                        0
                    }
                } else {
                    ESRCH
                }
            }
            "pthread_key_create" => {
                let destructor = if b == 0 {
                    TlsDestructor::None
                } else {
                    TlsDestructor::Guest(b)
                };
                if a == 0
                    || !self.memory.is_mapped(a, 8)
                    || (b != 0
                        && (b % 4 != 0
                            || (!self.memory.is_mapped(b, 4) && self.stub_for_addr(b).is_none())))
                {
                    EINVAL
                } else if let Some(key) = self.threads.available_key() {
                    self.memory.write_u64(a, key)?;
                    self.threads.keys.insert(key, destructor);
                    0
                } else {
                    EAGAIN
                }
            }
            "pthread_key_delete" => {
                if matches!(
                    self.threads.keys.get(&a),
                    None | Some(TlsDestructor::Libcpp)
                ) {
                    EINVAL
                } else {
                    self.threads.keys.remove(&a);
                    for &base in self.threads.tsd_bases.values() {
                        self.memory.write_u64(base + a * 8, 0)?;
                    }
                    0
                }
            }
            "pthread_getspecific" => match self.threads.tsd_bases.get(&active) {
                Some(&base) if self.threads.keys.contains_key(&a) => {
                    self.memory.read_u64(base + a * 8)?
                }
                _ => 0,
            },
            "pthread_setspecific" => {
                if !self.threads.keys.contains_key(&a) {
                    EINVAL
                } else {
                    let base = self.pthread_tsd_base()?;
                    self.memory.write_u64(base + a * 8, b)?;
                    0
                }
            }
            // Darwin uses 1 for enabled (initial state) and 0 for disabled.
            // This tracks the state only. No cancellation requests are delivered.
            "pthread_setcancelstate" => {
                let state = a as u32;
                if state > 1 {
                    EINVAL
                } else {
                    let old = !self.threads.cancellation_disabled.contains(&active);
                    if b != 0 {
                        self.memory.write_u32(b, u32::from(old))?;
                    }
                    if state == 0 {
                        self.threads.cancellation_disabled.insert(active);
                    } else {
                        self.threads.cancellation_disabled.remove(&active);
                    }
                    0
                }
            }
            "pthread_self" => active,
            op @ ("pthread_get_stackaddr_np" | "pthread_get_stacksize_np") => {
                let (top, size) = if a == MAIN {
                    self.threads.main_stack
                } else if let Some(worker) =
                    self.threads.workers.get(&a).filter(|w| w.result.is_none())
                {
                    (worker.stack_top, worker.stack_top - worker.stack)
                } else {
                    (0, 0)
                };
                if op == "pthread_get_stackaddr_np" {
                    top
                } else {
                    size
                }
            }
            "pthread_equal" => u64::from(a == b),
            "pthread_threadid_np" => {
                let id = if a == 0 { active } else { a };
                if id != MAIN && !self.threads.workers.contains_key(&id) {
                    ESRCH
                } else if b == 0 || self.memory.write_u64(b, id).is_err() {
                    EINVAL
                } else {
                    0
                }
            }
            "pthread_setname_np" => {
                if a == 0 {
                    EINVAL
                } else {
                    match self.memory.read_cstring(a, 64) {
                        Ok(name) if name.len() < 64 => {
                            self.threads.names.insert(active, name);
                            0
                        }
                        Ok(_) => 34, // ERANGE: exceeds Darwin's 63-byte name limit.
                        Err(_) => EINVAL,
                    }
                }
            }
            "pthread_mutex_init" | "cxx_recursive_mutex_init" => {
                if a == 0 || !self.memory.is_mapped(a, 64) {
                    EINVAL
                } else if self
                    .threads
                    .locks
                    .get(&a)
                    .is_some_and(|lock| lock.owner != 0)
                    || self.threads.has_mutex_waiter(a)
                {
                    EBUSY
                } else {
                    let kind = if op == "cxx_recursive_mutex_init" {
                        Some(2)
                    } else if b == 0 {
                        Some(0)
                    } else {
                        self.memory.read_u32(b).ok()
                    };
                    if let Some(kind @ 0..=2) = kind {
                        self.threads.locks.insert(
                            a,
                            Lock {
                                kind,
                                ..Lock::default()
                            },
                        );
                        self.threads.destroyed_locks.remove(&a);
                        0
                    } else {
                        EINVAL
                    }
                }
            }
            "pthread_mutex_destroy" => {
                if !self.pthread_get_lock(a) {
                    EINVAL
                } else if self.threads.locks[&a].owner != 0 || self.threads.has_mutex_waiter(a) {
                    EBUSY
                } else {
                    self.threads.locks.remove(&a);
                    self.threads.destroyed_locks.insert(a);
                    0
                }
            }
            "pthread_mutex_lock" | "pthread_mutex_trylock" => {
                if !self.pthread_get_lock(a) {
                    EINVAL
                } else {
                    let lock = self.threads.locks.get_mut(&a).unwrap();
                    if lock.owner == 0 {
                        lock.owner = active;
                        lock.depth = 1;
                        0
                    } else if lock.owner == active && lock.kind == 2 {
                        if let Some(depth) = lock.depth.checked_add(1) {
                            lock.depth = depth;
                            0
                        } else {
                            EAGAIN
                        }
                    } else if op == "pthread_mutex_trylock" {
                        EBUSY
                    } else if lock.owner == active && lock.kind == 1 {
                        EDEADLK
                    } else {
                        self.threads.park(Wait::Mutex(a));
                        0
                    }
                }
            }
            "pthread_mutex_unlock" => {
                if self.pthread_get_lock(a) {
                    self.threads.unlock(a)
                } else {
                    EINVAL
                }
            }
            "pthread_cond_init" => {
                // Default process-private attributes only.
                if a == 0 || !self.memory.is_mapped(a, 48) {
                    EINVAL
                } else if b != 0 {
                    ENOTSUP
                } else if self.threads.has_condition_waiter(a) {
                    EBUSY
                } else {
                    self.threads.conditions.insert(a);
                    0
                }
            }
            "pthread_cond_destroy" => {
                if self.threads.has_condition_waiter(a) {
                    EBUSY
                } else if self.pthread_get_condition(a) {
                    self.threads.conditions.remove(&a);
                    self.memory.write_u64(a, 0)?;
                    0
                } else {
                    EINVAL
                }
            }
            "pthread_cond_signal" | "pthread_cond_broadcast" => {
                if self.pthread_get_condition(a) {
                    self.threads.signal(a, op == "pthread_cond_broadcast");
                    0
                } else {
                    EINVAL
                }
            }
            "pthread_cond_wait" => {
                if !self.pthread_get_condition(a) || !self.pthread_get_lock(b) {
                    EINVAL
                } else {
                    let lock = self.threads.locks[&b];
                    if lock.owner == active && lock.depth == 1 {
                        self.threads.park(Wait::Condition {
                            condition: a,
                            mutex: b,
                        });
                        self.threads.unlock(b)
                    } else if lock.owner == 0 && lock.kind == 0 {
                        // POSIX leaves this undefined. Some Darwin clients wait on
                        // a separate unlocked default mutex. Still park and acquire
                        // that mutex before returning, never pretend a signal arrived.
                        self.threads.park(Wait::Condition {
                            condition: a,
                            mutex: b,
                        });
                        0
                    } else {
                        EPERM
                    }
                }
            }
            _ => return Err(ExecError::Pthread("unimplemented pthread operation")),
        };
        if self.stubs.thread_startup_trace_enabled()
            && (op.starts_with("semaphore_") || matches!(op, "pthread_create" | "pthread_detach"))
        {
            let returned = !(op == "semaphore_wait" && self.threads.waiting(active));
            self.stubs
                .trace_thread_startup(op, returned.then_some(status));
        }
        if cxx && status != 0 {
            return Err(ExecError::Pthread(
                "libc++ synchronization operation failed",
            ));
        }
        self.cpu.x[0] = status;
        self.cpu.pc = return_pc;
        Ok(())
    }

    fn pthread_get_condition(&mut self, addr: u64) -> bool {
        if addr == 0 || !self.memory.is_mapped(addr, 48) {
            return false;
        }
        if self.threads.conditions.contains(&addr) {
            return true;
        }
        // Darwin's static PTHREAD_COND_INITIALIZER.
        if self.memory.read_u64(addr) == Ok(0x3cb0_b1bb) {
            self.threads.conditions.insert(addr);
            true
        } else {
            false
        }
    }

    fn pthread_get_lock(&mut self, addr: u64) -> bool {
        if addr == 0 || !self.memory.is_mapped(addr, 64) {
            return false;
        }
        if self.threads.locks.contains_key(&addr) {
            return true;
        }
        if self.threads.destroyed_locks.contains(&addr) {
            return false;
        }
        // Darwin static normal initializer. Accept the old runtime's zero-filled
        // representation too, but bind it to a real mutex the first time.
        if matches!(self.memory.read_u64(addr), Ok(0 | 0x32aa_aba7)) {
            self.threads.locks.insert(addr, Lock::default());
            true
        } else {
            false
        }
    }

    pub fn set_main_stack_bounds(&mut self, top: u64, size: u64) {
        self.threads.main_stack = (top, size);
    }

    /// Some Darwin runtimes store cleanup handlers at pthread_self() + 8.
    pub fn enable_addressable_workers(&mut self) {
        self.threads.addressable = true;
    }

    fn pthread_create(&mut self, out: u64, attr: u64, entry: u64, argument: u64) -> u64 {
        if out == 0
            || !self.memory.is_mapped(out, 8)
            || entry == 0
            || entry % 4 != 0
            || (!self.memory.is_mapped(entry, 4) && self.stub_for_addr(entry).is_none())
        {
            return EINVAL;
        }
        if self.threads.workers.len() >= MAX_THREADS {
            return EAGAIN;
        }
        let attrs = match pthread_attrs::read(&self.memory, attr) {
            Ok(attrs) => attrs,
            Err(status) => return status,
        };
        let Some(next_id) = self.threads.next_id.checked_add(1) else {
            return EAGAIN;
        };
        let extra = if self.threads.addressable { 4096 } else { 0 };
        let Some(stack) = self.memory.allocate_scratch(attrs.stack_size + extra) else {
            return EAGAIN;
        };
        let id = if self.threads.addressable {
            stack + attrs.stack_size
        } else {
            self.threads.next_id
        };
        if self.memory.write_u64(out, id).is_err() {
            self.memory.release_scratch(stack);
            return EINVAL;
        }
        let stack_top = (stack + attrs.stack_size) & !15;
        let mut cpu = CpuState::new(entry, stack_top);
        cpu.fp_environment = self.cpu.fp_environment;
        cpu.x[0] = argument;
        cpu.x[30] = EXIT_SENTINEL;
        self.threads.next_id = next_id;
        self.threads.workers.insert(
            id,
            Worker {
                cpu: Some(cpu),
                entry,
                schedule: Schedule::from_attrs(attrs),
                stack,
                stack_top,
                detached: attrs.detached,
                result: None,
                exiting: None,
                tls_pass: 0,
                tls_seen: BTreeSet::new(),
            },
        );
        self.threads.ready.push_back(id);
        0
    }

    fn cxx_join_error(status: u64) -> ExecError {
        match status {
            EDEADLK => ExecError::Pthread("std::thread::join deadlock or self-join"),
            ESRCH => ExecError::Pthread("std::thread::join target thread does not exist"),
            ENOTSUP => ExecError::Pthread("std::thread::join cannot join the main thread"),
            _ => ExecError::Pthread("std::thread::join invalid or non-joinable thread"),
        }
    }

    fn complete_join(&mut self, thread: u64, completion: JoinCompletion, value: u64) -> bool {
        match completion {
            JoinCompletion::PthreadResult(address) => {
                address == 0 || self.memory.write_u64(address, value).is_ok()
            }
            JoinCompletion::ClearLibcppHandle(address) => {
                // An invalidated or replaced handle must not be overwritten
                // by a completion belonging to an older thread.
                self.memory.read_u64(address).ok() == Some(thread)
                    && self.memory.write_u64(address, 0).is_ok()
            }
        }
    }

    fn pthread_join(&mut self, thread: u64, completion: JoinCompletion) -> u64 {
        if thread == self.threads.active {
            return EDEADLK;
        }
        if thread == MAIN {
            return ENOTSUP;
        }
        if let JoinCompletion::PthreadResult(result) = completion {
            if result != 0 && !self.memory.is_mapped(result, 8) {
                return EINVAL;
            }
        }
        let Some(worker) = self.threads.workers.get(&thread) else {
            return ESRCH;
        };
        if worker.detached || self.threads.joiner(thread).is_some() {
            return EINVAL;
        }
        if let Some(value) = worker.result {
            if !self.complete_join(thread, completion, value) {
                return EINVAL;
            }
            self.threads.workers.remove(&thread);
            self.threads.names.remove(&thread);
        } else {
            if matches!(completion, JoinCompletion::ClearLibcppHandle(_)) {
                let mut target = thread;
                for _ in 0..=self.threads.workers.len() {
                    if target == self.threads.active {
                        return EDEADLK;
                    }
                    match self.threads.blocked.iter().find(|&(id, _)| *id == target) {
                        Some((_, Wait::Join { thread, .. })) => target = *thread,
                        _ => break,
                    }
                }
            }
            self.threads.park(Wait::Join { thread, completion });
        }
        0
    }

    pub(super) fn pthread_tsd_base(&mut self) -> Result<u64, ExecError> {
        let id = self.threads.active;
        if let Some(&base) = self.threads.tsd_bases.get(&id) {
            return Ok(base);
        }
        let errno = self.pthread_errno_address()?;
        let base = self
            .memory
            .allocate_scratch(8192)
            .ok_or(ExecError::Pthread("cannot allocate guest TSD"))?;
        self.memory.write_u64(base, id)?;
        self.memory.write_u64(base + 8, errno)?;
        self.threads.tsd_bases.insert(id, base);
        Ok(base)
    }

    pub(super) fn pthread_errno_address(&mut self) -> Result<u64, ExecError> {
        let id = self.threads.active;
        if let Some(&address) = self.threads.errno_slots.get(&id) {
            return Ok(address);
        }
        let address = self
            .memory
            .allocate_scratch(4)
            .ok_or(ExecError::Pthread("cannot allocate a guest errno slot"))?;
        self.threads.errno_slots.insert(id, address);
        Ok(address)
    }

    pub(super) fn libcpp_thread_key_address(&mut self) -> Result<u64, ExecError> {
        if let Some(address) = self.threads.libcpp_key {
            return Ok(address);
        }
        let key = self
            .threads
            .available_key()
            .ok_or(ExecError::Pthread("no libc++ TLS key"))?;
        let address = self
            .memory
            .allocate_scratch(8)
            .ok_or(ExecError::Pthread("no libc++ TLS key storage"))?;
        self.memory.write_u64(address, key)?;
        self.threads.keys.insert(key, TlsDestructor::Libcpp);
        self.threads.libcpp_key = Some(address);
        Ok(address)
    }

    fn pthread_next_destructor(&mut self, id: u64) -> Result<bool, ExecError> {
        self.threads
            .workers
            .get_mut(&id)
            .unwrap()
            .exiting
            .get_or_insert(self.cpu.x[0]);
        if self.run_next_macho_tlv_exit(id) {
            return Ok(true);
        }
        let candidate = {
            let worker = self.threads.workers.get_mut(&id).unwrap();
            let Some(&base) = self.threads.tsd_bases.get(&id) else {
                return Ok(false);
            };
            let eligible = |seen: &BTreeSet<u64>| {
                self.threads.keys.iter().find_map(|(&key, &destructor)| {
                    if seen.contains(&key) || matches!(destructor, TlsDestructor::None) {
                        return None;
                    }
                    let value = self.memory.read_u64(base + key * 8).ok()?;
                    (value != 0).then_some((key, value, destructor))
                })
            };
            let mut item = eligible(&worker.tls_seen);
            if item.is_none()
                && !worker.tls_seen.is_empty()
                && worker.tls_pass + 1 < TLS_DESTRUCTOR_PASSES
            {
                worker.tls_seen.clear();
                worker.tls_pass += 1;
                item = eligible(&worker.tls_seen);
            }
            if let Some((key, _, _)) = item {
                worker.tls_seen.insert(key);
            }
            item
        };
        let Some((key, value, destructor)) = candidate else {
            return Ok(false);
        };
        self.memory
            .write_u64(self.threads.tsd_bases[&id] + key * 8, 0)?;
        match destructor {
            TlsDestructor::Guest(address) => {
                self.cpu.pc = address;
                self.cpu.x[0] = value;
                self.cpu.x[30] = EXIT_SENTINEL;
            }
            TlsDestructor::Libcpp => {
                let result = self.stubs.dispatch(
                    "__wineglass_cxx_thread_struct_delete",
                    [value, 0, 0, 0, 0, 0, 0, 0],
                    EXIT_SENTINEL,
                    self.cpu.pc,
                    self.cpu.sp,
                    &mut self.memory,
                );
                if result != Some(StubOutcome::Return(0)) {
                    return Err(ExecError::Pthread("libc++ TLS destructor failed"));
                }
            }
            TlsDestructor::None => unreachable!(),
        }
        Ok(true)
    }

    /// Start a bounded number of due serial queue jobs as real detached guest
    /// pthread contexts. Their entries are ordinary ARM64 callbacks; submitters
    /// never execute asynchronous work inline on their own CPU context.
    fn service_dispatch_workers(&mut self) -> Result<(), ExecError> {
        let mailbox = self.stubs.guest_async_mailbox();
        for _ in 0..(MAX_THREADS - self.threads.workers.len().min(MAX_THREADS)).min(8) {
            let job = mailbox.lock().unwrap().take_ready();
            let Some(job) = job else {
                break;
            };
            if job
                .scratch
                .is_some_and(|p| p != job.argument || !self.memory.is_scratch_base(p))
            {
                self.fail_dispatch_job(job);
                return Err(ExecError::Pthread("invalid owned guest dispatch scratch"));
            }
            // Reuse the normal pthread stack, CPU setup, TLS, wait and cleanup
            // mechanisms rather than creating a second scheduler.
            let Some(out) = self.memory.allocate_scratch(8) else {
                self.fail_dispatch_job(job);
                return Err(ExecError::Pthread(
                    "guest dispatch worker allocation failed",
                ));
            };
            let status = self.pthread_create(out, 0, job.entry, job.argument);
            let id = self.memory.read_u64(out).unwrap_or(0);
            self.memory.release_scratch(out);
            if status != 0 || id == 0 {
                self.fail_dispatch_job(job);
                return Err(ExecError::Pthread("guest dispatch worker creation failed"));
            }
            let worker = self.threads.workers.get_mut(&id).unwrap();
            worker.detached = true;
            if let Some(priority) = mailbox.lock().unwrap().concurrent_priority(job.queue) {
                // Cooperative relative QoS preference, no OS realtime priority.
                worker.schedule.priority = priority;
            }
            self.threads.dispatch_workers.insert(id, job);
        }
        Ok(())
    }

    fn fail_dispatch_job(&mut self, job: GuestAsyncJob) {
        let others = self
            .stubs
            .guest_async_mailbox()
            .lock()
            .unwrap()
            .abort_queue(job.queue);
        for work in std::iter::once(job).chain(others) {
            if let Some(ptr) = work.scratch {
                self.memory.release_scratch(ptr);
            }
        }
    }

    fn complete_dispatch_worker(&mut self, id: u64, faulted: bool) {
        let Some(job) = self.threads.dispatch_workers.remove(&id) else {
            return;
        };
        if faulted {
            self.fail_dispatch_job(job);
            return;
        }
        if let Some(ptr) = job.scratch {
            self.memory.release_scratch(ptr);
        }
        self.stubs
            .guest_async_mailbox()
            .lock()
            .unwrap()
            .complete(job.queue);
    }

    fn pthread_finish_worker(&mut self, id: u64, value: u64) -> Result<(), ExecError> {
        self.complete_dispatch_worker(id, false);
        self.threads.retire_thread_identity(id);
        self.threads.stub_waits.remove(&id);
        self.discard_macho_tlv(id);
        self.threads.cancellation_disabled.remove(&id);
        if let Some(base) = self.threads.tsd_bases.remove(&id) {
            self.memory.release_scratch(base);
        }
        if let Some(address) = self.threads.errno_slots.remove(&id) {
            self.memory.release_scratch(address);
        }
        let worker = self.threads.workers.get_mut(&id).unwrap();
        worker.result = Some(value);
        self.memory.release_scratch(worker.stack);
        if worker.detached {
            self.threads.workers.remove(&id);
            self.threads.names.remove(&id);
        } else if let Some(index) = self.threads.joiner(id) {
            let (joining, Wait::Join { completion, .. }) =
                self.threads.blocked.remove(index).unwrap()
            else {
                unreachable!()
            };
            if !self.complete_join(id, completion, value) {
                if matches!(completion, JoinCompletion::ClearLibcppHandle(_)) {
                    return Err(Self::cxx_join_error(EINVAL));
                }
                self.threads.resume(joining, Some(EINVAL));
            } else {
                self.threads.workers.remove(&id);
                self.threads.names.remove(&id);
                self.threads.resume(joining, Some(0));
            }
        }
        Ok(())
    }

    fn abandon_faulted_worker(&mut self, mut id: u64) {
        // A fault has no successful exit value. No guest destructors run
        // on the bad context, and non-robust mutex ownership isn't faked.
        while let Some(worker) = self.threads.workers.remove(&id) {
            self.complete_dispatch_worker(id, true);
            self.threads.retire_thread_identity(id);
            self.threads.ready.retain(|&other| other != id);
            self.threads.blocked.discard_thread(id);
            self.threads.stub_waits.remove(&id);
            self.threads.names.remove(&id);
            self.threads.cancellation_disabled.remove(&id);
            if let Some(base) = self.threads.tsd_bases.remove(&id) {
                self.memory.release_scratch(base);
            }
            if let Some(address) = self.threads.errno_slots.remove(&id) {
                self.memory.release_scratch(address);
            }
            self.discard_worker_guest_callbacks(id);
            self.discard_macho_tlv(id);
            self.memory.release_scratch(worker.stack);
            let Some(index) = self.threads.joiner(id) else {
                break;
            };
            let (joining, Wait::Join { completion, .. }) =
                self.threads.blocked.remove(index).unwrap()
            else {
                unreachable!()
            };
            match completion {
                JoinCompletion::PthreadResult(_) => {
                    self.threads.resume(joining, Some(ESRCH));
                    break;
                }
                JoinCompletion::ClearLibcppHandle(_) if joining == MAIN => {
                    // The original fault escapes the host callback. Do not
                    // leave the next callback parked on the abandoned call.
                    self.threads.main_status = None;
                    break;
                }
                JoinCompletion::ClearLibcppHandle(_) => {
                    // There is no guest C++ exception unwinder. Abort the
                    // dependent worker rather than continuing a void join as
                    // if it had succeeded. Join chains are bounded by workers.
                    id = joining;
                }
            }
        }
    }

    /// Run ready workers while the guest main thread is between display callbacks.
    /// No main instructions execute here. Stop as soon as the ready queue empties.
    /// Bounded diagnostics for a stalled guest loading screen.
    pub fn guest_thread_summary(&self) -> String {
        let detail = self
            .threads
            .workers
            .iter()
            .take(32)
            .map(|(&id, w)| {
                let state = if w.result.is_some() {
                    "exited"
                } else if self.threads.ready.contains(&id) {
                    "ready"
                } else {
                    self.threads
                        .blocked
                        .iter()
                        .find(|&&(thread, _)| thread == id)
                        .map_or("idle", |&(_, wait)| match wait {
                            Wait::Mutex(_) => "mutex",
                            Wait::ObjcMonitor(_) => "objc-monitor",
                            Wait::UnfairLock(_) => "unfair-lock",
                            Wait::Semaphore(_) => "semaphore",
                            Wait::TimedSemaphore { .. } => "timed-semaphore",
                            Wait::Sleep(_) => "sleep",
                            Wait::Stub => "stub",
                            Wait::Condition { .. } => "condition",
                            Wait::Join { .. } => "join",
                        })
                };
                format!(
                    "{id:#x}:{state}:pc={:#x}:entry={:#x}",
                    w.cpu.as_ref().map_or(0, |cpu| cpu.pc),
                    w.entry
                )
            })
            .collect::<Vec<_>>()
            .join(" ");
        format!(
            "ready={} workers={} {detail}",
            self.threads.ready.len(),
            self.threads.workers.len()
        )
    }
    pub fn service_idle_workers(&mut self, rounds: u32) -> Result<(), ExecError> {
        if self.threads.active != MAIN || self.threads.main_waiting() {
            return Err(ExecError::Pthread(
                "idle scheduling requires an idle main thread",
            ));
        }
        for _ in 0..rounds.min(512) {
            self.pump_pthreads()?;
            if self.threads.ready.is_empty() {
                break;
            }
        }
        Ok(())
    }

    pub(super) fn pump_pthreads(&mut self) -> Result<(), ExecError> {
        if self.threads.active != MAIN {
            return Err(ExecError::Pthread("recursive scheduling is unsupported"));
        }
        if let Some(s) = &mut self.pc_bins {
            s.main_boundary(self.steps, self.cpu.pc);
        }
        self.service_guest_stub_waiters()?;
        self.service_thread_sleepers();
        self.service_dispatch_workers()?;
        let mut next_worker = self.threads.next_ready();
        let mut left = SLICE;
        let mut yield_switches = 0;
        let main_was_waiting = self.threads.main_waiting();
        while let Some(id) = next_worker.take() {
            let mut main = self
                .threads
                .workers
                .get_mut(&id)
                .and_then(|worker| worker.cpu.take())
                .ok_or(ExecError::Pthread("runnable thread has no CPU context"))?;
            std::mem::swap(&mut self.cpu, &mut main);
            self.memory.reservation = None;
            self.threads.active = id;
            let mut finished = None;
            let mut result = Ok(());
            // A running worker is queried before every instruction to catch
            // a stub that just blocked it. The answer cannot change without a
            // wait-queue mutation; unrelated parked threads are common.
            let mut observed = self.threads.blocked.generation.wrapping_sub(1);
            let batch = self.fast_instruction_slice && self.fast_worker_slice;
            while left != 0 {
                if self.threads.worker_yield_requested {
                    break;
                }
                // One original scheduler slot, even for an import or TLS destructor
                // which retires zero ARM instructions. No quantum or park/wake change.
                left -= 1;
                let current = self.threads.blocked.generation;
                if observed != current {
                    if self.threads.waiting(id) {
                        break;
                    }
                    observed = current;
                }
                if self.cpu.pc == EXIT_SENTINEL && !self.active_has_guest_callback() {
                    match self.pthread_next_destructor(id) {
                        Ok(true) => continue,
                        Ok(false) => finished = self.threads.workers[&id].exiting,
                        Err(error) => result = Err(error),
                    }
                    break;
                }
                if batch {
                    match self.try_unobserved_core::<true>((left + 1).min(256) as u32) {
                        Ok(0) => {} // special entry or observation: run exactly one scalar slot
                        Ok(n) => {
                            left -= (n - 1) as usize;
                            continue;
                        }
                        Err(error) => {
                            result = Err(error);
                            break;
                        }
                    }
                }
                match self.step_with_memory_fault_pc() {
                    Ok(None) => {}
                    Ok(Some(_)) => {
                        result = Err(ExecError::Pthread(
                            "worker attempted to exit the guest process",
                        ));
                        break;
                    }
                    Err(error) => {
                        result = Err(error);
                        break;
                    }
                }
            }
            if let Some(s) = &mut self.pc_bins {
                s.worker_boundary(self.steps, self.cpu.pc);
            }
            if result.is_err() {
                self.unwind_active_guest_callbacks();
            }
            let yielded = std::mem::take(&mut self.threads.worker_yield_requested);
            self.threads.active = MAIN;
            std::mem::swap(&mut self.cpu, &mut main);
            self.memory.reservation = None;
            if let Err(error) = result {
                let entry = self.threads.workers[&id].entry;
                self.abandon_faulted_worker(id);
                if let Some(status) = self.threads.main_status.take() {
                    self.cpu.x[0] = status;
                }
                let terminating = matches!(&error, ExecError::GuestProcessExit { .. });
                let fault = ExecError::GuestWorkerFault {
                    thread: id,
                    entry,
                    error: Box::new(error),
                };
                if terminating {
                    // Preserve the issuing worker's identity on later attempts,
                    // unlike a recoverable fault local to one abandoned worker.
                    self.process_termination = Some(Box::new(fault.clone()));
                }
                return Err(fault);
            }
            if let Some(value) = finished {
                self.pthread_finish_worker(id, value)?;
            } else {
                self.threads.workers.get_mut(&id).unwrap().cpu = Some(main);
                if !self.threads.waiting(id) {
                    self.threads.ready.push_back(id);
                }
            }
            if let Some(status) = self.threads.main_status.take() {
                self.cpu.x[0] = status;
            }
            // A yield returns the worker's context to the ready queue but not
            // the rest of its budget to the main thread if a peer is runnable.
            // In that case run the oldest peer for at most the remaining slots.
            // A blocked/finished worker retains the previous pump behavior.
            // Cap switches as well as instruction slots to bound host overhead.
            if yielded
                && left != 0
                && yield_switches < 32
                && !(main_was_waiting && !self.threads.main_waiting())
                && self.threads.ready.len() > 1
            {
                debug_assert_eq!(self.threads.ready.back(), Some(&id));
                next_worker = self.threads.ready.pop_front();
                yield_switches += 1;
            }
        }
        self.service_guest_stub_waiters()?;
        // A worker may have finished the first FIFO job or queued a peer
        // while main waits. Prepare subsequent ready jobs before deadlock and
        // idle-readiness checks; execution still occurs on the next pump.
        self.service_dispatch_workers()?;
        if self.threads.main_waiting()
            && self.threads.ready.is_empty()
            && self.threads.next_sleep_deadline().is_none()
        {
            return Err(ExecError::Pthread(
                "deadlock: no runnable thread can wake the main thread",
            ));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{cpu::CpuState, memory::GuestMemory, stubs::StubRegistry};

    #[test]
    fn serial_dispatch_jobs_run_in_guest_workers_fifo_and_release_owned_scratch() {
        let mut memory = GuestMemory::new();
        memory.map_region(0x1000, 0x1000);
        // x0 points to an owned argument [value,marker]. Update marker =
        // marker*2 + value. If FIFO is violated, 1 then 2 yields a different
        // result than 2 then 1. Callback uses a separate guest worker stack.
        // ldp x1,x2,[x0]; ldr x3,[x2]; lsl x3,x3,#1; add x3,x3,x1; str x3,[x2]; ret.
        for (i, w) in [
            0xa9400801, 0xf9400043, 0xd37ff863, 0x8b010063, 0xf9000043, 0xd65f03c0,
        ]
        .into_iter()
        .enumerate()
        {
            memory.write_u32(0x1000 + 4 * i as u64, w).unwrap();
        }
        let a = memory.allocate_scratch(16).unwrap();
        let b = memory.allocate_scratch(16).unwrap();
        for (ptr, value) in [(a, 1), (b, 2)] {
            memory.write_u64(ptr, value).unwrap();
            memory.write_u64(ptr + 8, 0x1100).unwrap();
        }
        let mut m = Machine::new(
            CpuState::new(0x1080, 0x1900),
            memory,
            StubRegistry::new(),
            vec![],
        );
        let mailbox = m.stubs.guest_async_mailbox();
        for ptr in [a, b] {
            mailbox
                .lock()
                .unwrap()
                .submit(GuestAsyncJob {
                    queue: 7,
                    entry: 0x1000,
                    argument: ptr,
                    scratch: Some(ptr),
                })
                .unwrap();
        }
        assert_eq!(m.memory.read_u64(0x1100).unwrap(), 0);
        m.pump_pthreads().unwrap();
        assert_eq!(m.memory.read_u64(0x1100).unwrap(), 1);
        assert!(!m.memory.is_mapped(a, 1));
        assert!(m.memory.is_mapped(b, 1));
        m.pump_pthreads().unwrap();
        assert_eq!(m.memory.read_u64(0x1100).unwrap(), 4);
        assert!(!m.memory.is_mapped(b, 1));
        assert_eq!(m.cpu.pc, 0x1080);
        assert_eq!(m.threads.active, MAIN);
        assert!(m.threads.dispatch_workers.is_empty());
        assert!(mailbox.lock().unwrap().begin_sync(7));
        mailbox.lock().unwrap().end_sync(7);
    }
    #[test]
    fn guest_mach_thread_send_rights_are_guest_local_and_counted() {
        let mut threads = Threads::default();
        let task = u64::from(crate::stubs::MACH_TASK_SELF_PORT);
        let main = threads.mach_thread_self();
        assert_eq!(threads.mach_thread_self(), main);
        threads.active = 2;
        let worker = threads.mach_thread_self();
        assert_ne!(worker, main);
        assert_eq!(threads.mach_port_deallocate(0, worker), 4);
        assert_eq!(threads.mach_port_deallocate(task, main), 0);
        assert_eq!(threads.mach_port_deallocate(task, main), 0);
        assert_eq!(threads.mach_port_deallocate(task, main), 15);
        threads.retire_thread_identity(2);
        assert_ne!(threads.mach_thread_self(), worker);
        assert_eq!(threads.mach_port_deallocate(task, worker), 0);
    }

    #[test]
    fn objc_monitor_is_recursive_and_transfers_to_parked_guest() {
        let mut threads = Threads::default();
        let object = 0x1234;
        assert_eq!(threads.objc_sync_enter(0).unwrap(), 0);
        assert_eq!(threads.objc_sync_exit(0), 0);
        threads.active = 2;
        assert_eq!(threads.objc_sync_enter(object).unwrap(), 0);
        assert_eq!(threads.objc_sync_enter(object).unwrap(), 0);
        threads.active = MAIN;
        assert_eq!(threads.objc_sync_exit(object), u64::MAX);
        assert_eq!(threads.objc_sync_enter(object).unwrap(), 0);
        assert!(threads.main_waiting());
        threads.active = 2;
        assert_eq!(threads.objc_sync_exit(object), 0);
        assert!(threads.main_waiting());
        assert_eq!(threads.objc_sync_exit(object), 0);
        assert!(!threads.main_waiting());
        threads.active = MAIN;
        assert_eq!(threads.objc_sync_exit(object), 0);
        assert!(!threads.objc_monitors.contains_key(&object));
    }

    #[test]
    fn sched_yield_requests_guest_scheduling_boundary() {
        let mut m = Machine::new(
            CpuState::new(0x1000, 0),
            GuestMemory::new(),
            StubRegistry::with_builtins(),
            vec![],
        );
        m.threads.legacy_sched_yield = false;
        m.next_thread_slice = 2048;
        m.pthread_call("sched_yield", [0; 8], 0x1004).unwrap();
        assert_eq!(m.next_thread_slice, m.steps);
        assert_eq!(m.cpu.x[0], 0);
        m.threads.active = 2;
        m.pthread_call("sched_yield", [0; 8], 0x1004).unwrap();
        assert!(m.threads.worker_yield_requested);
    }

    #[test]
    fn sched_yield_requeues_worker_and_runs_peer_in_same_budget() {
        let stub = 0x1800;
        let entry = 0x1000;
        let marker = 0x1100;
        for legacy in [false, true] {
            let mut memory = GuestMemory::new();
            memory.map_region(0x1000, 0x1000);
            // Peer increments the shared marker, then returns.
            for (i, word) in [0xf9400002, 0x91000442, 0xf9000002, 0xd2800000, 0xd65f03c0]
                .into_iter()
                .enumerate()
            {
                memory.write_u32(entry + i as u64 * 4, word).unwrap();
            }
            let mut m = Machine::new(
                CpuState::new(entry, 0),
                memory,
                StubRegistry::with_builtins(),
                vec![crate::stubs::ResolvedImport {
                    name: "_sched_yield".into(),
                    library: None,
                    stub_addr: stub,
                    known: true,
                }],
            );
            m.threads.legacy_sched_yield = legacy;
            m.pthread_call("pthread_create", [0x1120, 0, stub, 0, 0, 0, 0, 0], entry)
                .unwrap();
            m.pthread_call(
                "pthread_create",
                [0x1128, 0, entry, marker, 0, 0, 0, 0],
                entry,
            )
            .unwrap();
            let yielding = m.memory.read_u64(0x1120).unwrap();
            m.pump_pthreads().unwrap();
            if legacy {
                assert_eq!(m.memory.read_u64(marker).unwrap(), 0);
                assert!(m.threads.workers[&yielding].result.is_some());
            } else {
                assert_eq!(m.memory.read_u64(marker).unwrap(), 1);
                assert!(m.threads.ready.contains(&yielding));
                assert!(m.threads.workers[&yielding].result.is_none());
            }
        }
    }

    #[test]
    fn fast_main_wait_state_tracks_removal_and_callback_unwind() {
        let mut threads = Threads::default();
        for other in 2..12 {
            threads.blocked.push_back((other, Wait::Mutex(0x800)));
        }
        assert!(!threads.main_waiting());
        threads.park(Wait::Mutex(0x1000));
        assert!(threads.main_waiting());
        threads.blocked.discard_thread(2);
        assert!(threads.main_waiting());
        assert_eq!(
            threads.blocked.remove(threads.blocked.len() - 1).unwrap().0,
            MAIN
        );
        assert!(!threads.main_waiting());
        threads.park(Wait::Mutex(0x1000));
        threads.discard_callback_wait();
        assert!(!threads.main_waiting());
        assert_eq!(threads.blocked.len(), 9);
    }

    #[test]
    fn wait_generation_tracks_parking_waking_and_unwind() {
        let mut threads = Threads::default();
        let initial = threads.blocked.generation;
        threads.active = 2;
        threads.park(Wait::Mutex(0x1000));
        assert_ne!(threads.blocked.generation, initial);
        assert!(threads.waiting(2));
        let parked = threads.blocked.generation;
        assert!(threads.blocked.remove(99).is_none());
        assert_eq!(threads.blocked.generation, parked);
        assert_eq!(threads.blocked.remove(0).unwrap().0, 2);
        assert_ne!(threads.blocked.generation, parked);
        assert!(!threads.waiting(2));
        threads.park(Wait::Mutex(0x1000));
        let reparked = threads.blocked.generation;
        threads.discard_callback_wait();
        assert_ne!(threads.blocked.generation, reparked);
        assert!(!threads.waiting(2));
    }
    fn worker_fault_fixture() -> Machine {
        let mut memory = GuestMemory::new();
        memory.map_region(0x1000, 0x1000);
        // Independent, valid host-invoked callback.
        memory.write_u32(0x1000, 0x5280_0540).unwrap(); // MOV W0,#42
        memory.write_u32(0x1004, 0xd65f_03c0).unwrap(); // RET

        // Worker first clobbers LR, then reaches PC=LR=0.
        memory.write_u32(0x1040, 0xaa1f_03fe).unwrap(); // MOV X30,XZR
        memory.write_u32(0x1044, 0xd65f_03c0).unwrap(); // RET
        let mut m = Machine::new(
            CpuState::new(0x1000, 0),
            memory,
            StubRegistry::default(),
            vec![],
        );
        m.pthread_call("pthread_create", [0x1100, 0, 0x1040, 0, 0, 0, 0, 0], 0x1000)
            .unwrap();
        assert_eq!(m.cpu.x[0], 0);
        m.next_thread_slice = 0;
        m
    }

    #[test]
    fn idle_worker_quantum_is_bounded_and_preserves_main_registers() {
        let mut m = worker_fault_fixture();
        m.memory.write_u32(0x1040, 0x1400_0000).unwrap(); // B .
        m.cpu.x[0] = 123;
        let initial = m.steps;
        m.service_idle_workers(0).unwrap();
        assert_eq!(m.steps, initial);
        m.service_idle_workers(2).unwrap();
        assert_eq!(m.steps - initial, (2 * SLICE) as u64);
        assert_eq!((m.cpu.pc, m.cpu.x[0]), (0x1000, 123));
        assert_eq!(m.threads.active, MAIN);
    }

    #[test]
    fn idle_worker_fault_propagates_and_does_not_poison_main() {
        let mut m = worker_fault_fixture();
        assert!(m.service_idle_workers(1).is_err());
        assert_eq!(m.call_guest_callback(0x1000, &[], &[], 20), Ok(42));
    }

    #[test]
    fn faulted_worker_error_does_not_repeat_in_an_unrelated_callback() {
        let mut m = worker_fault_fixture();
        let id = m.memory.read_u64(0x1100).unwrap();
        let stack = m.threads.workers[&id].stack;
        let err = m.call_guest_callback(0x1000, &[], &[], 20).unwrap_err();
        assert!(
            err.to_string().contains("guest memory read/write at 0x0"),
            "{err}"
        );
        // Force a new slice before the second independent callback, so it
        // cannot accidentally pass by finishing before the stale worker runs.
        m.next_thread_slice = 0;
        assert_eq!(m.call_guest_callback(0x1000, &[], &[], 20), Ok(42));
        assert!(err.to_string().contains("entry=0x1040"), "{err}");
        assert!(err.to_string().contains("source=0x1044"), "{err}");
        assert!(
            !m.memory.is_scratch_base(stack),
            "dead stack must be released"
        );
        m.pthread_call("pthread_join", [id, 0x1110, 0, 0, 0, 0, 0, 0], 0x1000)
            .unwrap();
        assert_eq!(m.cpu.x[0], ESRCH);
    }

    #[test]
    fn faulted_worker_does_not_complete_a_parked_cpp_join_as_success() {
        let mut m = worker_fault_fixture();
        let id = m.memory.read_u64(0x1100).unwrap();
        m.pthread_call(
            "__ZNSt3__16thread4joinEv",
            [0x1100, 0, 0, 0, 0, 0, 0, 0],
            0x1000,
        )
        .unwrap();
        assert!(m.threads.main_waiting());
        assert!(
            m.pump_pthreads().is_err(),
            "originating worker error is returned"
        );
        assert!(
            !m.threads.main_waiting(),
            "broken join cannot persist into future callbacks"
        );
        assert_eq!(
            m.memory.read_u64(0x1100).unwrap(),
            id,
            "bad thread was never joined"
        );
        assert_eq!(m.call_guest_callback(0x1000, &[], &[], 20), Ok(42));
    }

    #[test]
    fn cxx_join_keeps_handle_until_the_guest_tls_destructor_finishes() {
        let start = 0x1000;
        let destructor = 0x1040;
        let object = 0x1100;
        let observed = object + 8;
        let key_out = 0x1120;
        let argument = 0x1140;
        let stub = 0x1800;
        let mut memory = GuestMemory::new();
        memory.map_region(start, 0x1000);
        // Worker: ldp x0,x1,[x0]; b pthread_setspecific. The guest import
        // returns to the worker sentinel, triggering genuine TLS cleanup.
        memory.write_u32(start, 0xa940_0400).unwrap();
        memory.write_u32(start + 4, 0x1400_01ff).unwrap();
        // Destructor: ldr x1,[x0]; str x1,[x0,#8]; ret.
        // Snapshot the handle while the destructor is still in flight.
        memory.write_u32(destructor, 0xf940_0001).unwrap();
        memory.write_u32(destructor + 4, 0xf900_0401).unwrap();
        memory.write_u32(destructor + 8, 0xd65f_03c0).unwrap();
        let mut m = Machine::new(
            CpuState::new(start, 0),
            memory,
            StubRegistry::with_builtins(),
            vec![crate::stubs::ResolvedImport {
                name: "_pthread_setspecific".into(),
                library: None,
                stub_addr: stub,
                known: true,
            }],
        );
        let call = |m: &mut Machine, op: &str, a: [u64; 4]| {
            m.pthread_call(op, [a[0], a[1], a[2], a[3], 0, 0, 0, 0], start)
        };
        call(&mut m, "pthread_key_create", [key_out, destructor, 0, 0]).unwrap();
        assert_eq!(m.cpu.x[0], 0);
        let key = m.memory.read_u64(key_out).unwrap();
        m.memory.write_u64(argument, key).unwrap();
        m.memory.write_u64(argument + 8, object).unwrap();
        call(&mut m, "pthread_create", [object, 0, start, argument]).unwrap();
        assert_eq!(m.cpu.x[0], 0);
        let handle = m.memory.read_u64(object).unwrap();
        assert_ne!(handle, 0);

        call(&mut m, "__ZNSt3__16thread4joinEv", [object, 0, 0, 0]).unwrap();
        assert!(m.threads.main_waiting());
        assert_eq!(m.memory.read_u64(object).unwrap(), handle);
        assert_eq!(m.memory.read_u64(observed).unwrap(), 0);

        m.pump_pthreads().unwrap();
        assert!(!m.threads.main_waiting());
        assert_eq!(m.memory.read_u64(observed).unwrap(), handle);
        assert_eq!(m.memory.read_u64(object).unwrap(), 0);
        assert!(!m.threads.workers.contains_key(&handle));
    }

    #[test]
    fn pthread_condition_wait_releases_lock_and_resumes_only_after_signal() {
        let mut memory = GuestMemory::new();
        memory.map_region(0x1000, 0x1000);
        memory.write_u32(0x1000, 0xd65f03c0).unwrap();
        let mut m = Machine::new(
            CpuState::new(0x1000, 0),
            memory,
            StubRegistry::with_builtins(),
            vec![],
        );
        let mutex = 0x1100;
        let cond = 0x1180;
        let tid_out = 0x1200;
        let call = |m: &mut Machine, op: &str, x: u64, y: u64, z: u64| {
            m.pthread_call(op, [x, y, z, 0, 0, 0, 0, 0], 0x1000)
                .unwrap();
        };
        call(&mut m, "pthread_mutex_init", mutex, 0, 0);
        call(&mut m, "pthread_cond_init", cond, 0, 0);
        call(&mut m, "pthread_create", tid_out, 0, 0x1000);
        let tid = m.memory.read_u64(tid_out).unwrap();
        call(&mut m, "pthread_mutex_lock", mutex, 0, 0);
        call(&mut m, "pthread_cond_wait", cond, mutex, 0);
        assert!(m.threads.main_waiting());
        m.threads.active = tid;
        call(&mut m, "pthread_mutex_lock", mutex, 0, 0);
        assert_eq!(m.cpu.x[0], 0);
        call(&mut m, "pthread_cond_signal", cond, 0, 0);
        assert!(
            m.threads.main_waiting(),
            "the signaller still owns the mutex"
        );
        call(&mut m, "pthread_mutex_unlock", mutex, 0, 0);
        assert!(!m.threads.main_waiting(), "the waiter reacquired the mutex");
        m.threads.active = 1;
        call(&mut m, "pthread_mutex_unlock", mutex, 0, 0);
        assert_eq!(m.cpu.x[0], 0);
    }
}
