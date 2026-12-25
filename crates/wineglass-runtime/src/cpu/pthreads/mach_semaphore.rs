//! Guest-local Mach counting semaphores. The existing cooperative scheduler
//! owns all waiters; no semaphore operation enters the host kernel.

use super::{Machine, Threads, Wait};
use crate::stubs::MACH_TASK_SELF_PORT;
use std::collections::BTreeMap;

const KERN_SUCCESS: u64 = 0;
const KERN_INVALID_ADDRESS: u64 = 1;
const KERN_INVALID_ARGUMENT: u64 = 4;
const KERN_RESOURCE_SHORTAGE: u64 = 6;
const KERN_INVALID_NAME: u64 = 15;
const KERN_INVALID_CAPABILITY: u64 = 20;
const KERN_TERMINATED: u64 = 37;
const SYNC_POLICY_FIFO: u32 = 0;
const SYNC_POLICY_LIFO: u32 = 2;
const FIRST_SEMAPHORE_NAME: u32 = 0x1000;
// Dispatch semaphores are userspace objects; thousands of simultaneous
// managed wait handles are legitimate. Keep a generous resource bound
// without artificially failing an otherwise valid zero-count creation.
const MAX_SEMAPHORES: usize = 65_536;
const DISPATCH_TIMEOUT: u64 = 1;
const SEMAPHORE_PRESSURE_THRESHOLD: usize = 4096;

struct DispatchOwners {
    refs: u32,
    initial_value: i32,
}

struct Semaphore {
    value: i32,
    lifo: bool,
    // Mach ports have no dispatch object ownership.
    owners: Option<DispatchOwners>,
}

pub(super) struct Semaphores {
    next_name: u32,
    pressure_reported: bool,
    trace_events: u32,
    by_name: BTreeMap<u32, Semaphore>,
}

impl Default for Semaphores {
    fn default() -> Self {
        Self {
            next_name: FIRST_SEMAPHORE_NAME,
            pressure_reported: false,
            trace_events: 0,
            by_name: BTreeMap::new(),
        }
    }
}

impl Threads {
    fn expire_timed_semaphore_waiters_with(&mut self, expired: impl Fn(u64) -> bool) {
        let mut i = 0;
        while i < self.blocked.len() {
            if matches!(self.blocked[i].1,Wait::TimedSemaphore{deadline,..} if expired(deadline)) {
                let (id, _) = self.blocked.remove(i).unwrap();
                self.resume(id, Some(DISPATCH_TIMEOUT));
            } else {
                i += 1;
            }
        }
    }
    pub(super) fn expire_timed_semaphore_waiters(&mut self) {
        self.expire_timed_semaphore_waiters_with(|deadline| {
            crate::stubs::dispatch_wait_remaining(deadline)
                .is_some_and(|remaining| remaining.is_zero())
        });
    }
}

impl Machine {
    /// Release only explicitly created dispatch objects, never Mach ports.
    /// Keep globally unique guest names even after a table slot is reclaimed.
    pub(super) fn dispatch_object_ref(
        &mut self,
        handle: u64,
        retain: bool,
    ) -> Result<u64, super::ExecError> {
        self.threads.expire_timed_semaphore_waiters();
        let semaphores = &mut self.threads.semaphores.by_name;
        let found = u32::try_from(handle).ok().and_then(|name| {
            let sem = semaphores.get_mut(&name)?;
            Some((name, sem.value, sem.owners.as_mut()?))
        });
        let Some((name, value, owners)) = found else {
            // Other dispatch object kinds are not implemented here. Preserve
            // the existing tolerant-mode behavior without touching their data.
            return if self.auto_stub {
                Ok(0)
            } else {
                Err(super::ExecError::Pthread("unknown dispatch object"))
            };
        };
        if retain {
            owners.refs = owners
                .refs
                .checked_add(1)
                .ok_or(super::ExecError::Pthread("dispatch retain overflow"))?;
        } else if owners.refs > 1 {
            owners.refs -= 1;
        } else {
            // Waiters are stored separately from the available permit count.
            // Like libdispatch, reject final disposal while still in use.
            if value < owners.initial_value
                || self
                    .threads
                    .blocked
                    .iter()
                    .any(|&(_, wait)| wait.semaphore_name() == Some(name))
            {
                return Err(super::ExecError::Pthread(
                    "released dispatch semaphore in use",
                ));
            }
            semaphores.remove(&name);
        }
        Ok(0)
    }

    /// Swift Dispatch overlay methods use swiftself (x20), not x0.  Their
    /// receiver is the same dispatch-owned handle returned by the C constructor.
    /// Reject bad identities before the void wait can conceal an invalid handle.
    pub(super) fn swift_dispatch_semaphore_call(
        &mut self,
        wait: bool,
        handle: u64,
    ) -> Result<u64, super::ExecError> {
        let valid = u32::try_from(handle).ok().is_some_and(|name| {
            self.threads
                .semaphores
                .by_name
                .get(&name)
                .is_some_and(|sem| sem.owners.is_some())
        });
        if !valid {
            return Err(super::ExecError::Pthread(
                "invalid Swift Dispatch semaphore",
            ));
        }
        if wait {
            // wait() has no deadline and no return value. The ordinary scheduler
            // preserves its parked CPU context and resumes with success.
            let status = self.dispatch_semaphore_call("dispatch_semaphore_wait", handle, u64::MAX);
            if status != 0 {
                return Err(super::ExecError::Pthread(
                    "Swift Dispatch semaphore wait failed",
                ));
            }
            Ok(0)
        } else {
            // signal() returns the libdispatch Int (nonzero if a waiter awakened).
            Ok(self.dispatch_semaphore_call("dispatch_semaphore_signal", handle, 0))
        }
    }

    pub(super) fn dispatch_semaphore_call(&mut self, op: &str, handle: u64, timeout: u64) -> u64 {
        if op != "dispatch_semaphore_create" {
            self.threads.expire_timed_semaphore_waiters();
        }
        let sem = &mut self.threads.semaphores;
        if op == "dispatch_semaphore_create" {
            if handle > i32::MAX as u64
                || sem.next_name == u32::MAX
                || sem.by_name.len() >= MAX_SEMAPHORES
            {
                eprintln!(
                    "[wineglass:semaphore] dispatch creation failed: initial={} live={} next_name={:#x} limit={}",
                    handle,
                    sem.by_name.len(),
                    sem.next_name,
                    MAX_SEMAPHORES
                );
                return 0;
            }
            if !sem.pressure_reported
                && sem.by_name.len() >= SEMAPHORE_PRESSURE_THRESHOLD
                && std::env::var_os("WINEGLASS_TRACE_THREAD_STARTUP").as_deref()
                    == Some(std::ffi::OsStr::new("1"))
            {
                sem.pressure_reported = true;
                eprintln!(
                    "[wineglass:semaphore] reached {} simultaneous live semaphores; creation continues",
                    SEMAPHORE_PRESSURE_THRESHOLD
                );
            }
            let name = sem.next_name;
            sem.next_name += 1;
            sem.by_name.insert(
                name,
                Semaphore {
                    value: handle as i32,
                    lifo: false,
                    owners: Some(DispatchOwners {
                        refs: 1,
                        initial_value: handle as i32,
                    }),
                },
            );
            return u64::from(name);
        }
        let Ok(name) = u32::try_from(handle) else {
            return 1;
        };
        let Some(s) = sem.by_name.get(&name).filter(|s| s.owners.is_some()) else {
            return 1;
        };
        if op == "dispatch_semaphore_wait" {
            if s.value != 0 || timeout == u64::MAX {
                return self.mach_semaphore_call("semaphore_wait", handle, 0, 0, 0);
            }
            if crate::stubs::dispatch_wait_remaining(timeout)
                .is_none_or(|remaining| remaining.is_zero())
            {
                return DISPATCH_TIMEOUT;
            }
            self.threads.park(Wait::TimedSemaphore {
                name,
                deadline: timeout,
            });
            if self.threads.on_main_thread() {
                self.trace_main_dispatch_semaphore("timed-park", name, super::MAIN);
            }
            return KERN_SUCCESS;
        }
        let before = self.threads.blocked.len();
        self.mach_semaphore_call("semaphore_signal", handle, 0, 0, 0);
        u64::from(self.threads.blocked.len() < before)
    }

    pub(super) fn mach_semaphore_call(&mut self, op: &str, a: u64, b: u64, c: u64, d: u64) -> u64 {
        // mach_port_t and the policy/count arguments are all 32-bit on Darwin.
        let name = a as u32;
        match op {
            "semaphore_create" => self.mach_semaphore_create(name, b, c as u32, d as i32),
            "semaphore_destroy" => self.mach_semaphore_destroy(name, b as u32),
            "semaphore_signal" | "semaphore_wait" => {
                if name == MACH_TASK_SELF_PORT {
                    return KERN_INVALID_CAPABILITY;
                }
                let Some(semaphore) = self.threads.semaphores.by_name.get_mut(&name) else {
                    return KERN_INVALID_NAME;
                };
                if op == "semaphore_wait" {
                    if semaphore.value != 0 {
                        semaphore.value -= 1;
                    } else {
                        let dispatch_main_wait =
                            semaphore.owners.is_some() && self.threads.on_main_thread();
                        self.threads.park(Wait::Semaphore(name));
                        if dispatch_main_wait {
                            self.trace_main_dispatch_semaphore("park", name, super::MAIN);
                        }
                    }
                } else {
                    let is_waiting = |&(_, wait): &(u64, Wait)| wait.semaphore_name() == Some(name);
                    let queue = &mut self.threads.blocked;
                    let index = if semaphore.lifo {
                        queue.iter().rposition(is_waiting)
                    } else {
                        queue.iter().position(is_waiting)
                    };
                    if let Some(index) = index {
                        // Hand this signal directly to one waiter. It must not
                        // also become an available permit for another thread.
                        let (id, _) = queue.remove(index).unwrap();
                        let dispatch_main_resume = semaphore.owners.is_some() && id == super::MAIN;
                        self.threads.resume(id, Some(KERN_SUCCESS));
                        if dispatch_main_resume {
                            self.trace_main_dispatch_semaphore("signal/resume", name, id);
                        }
                    } else if let Some(value) = semaphore.value.checked_add(1) {
                        semaphore.value = value;
                    } else {
                        // Keep the emulator count nonnegative rather than
                        // wrapping the signed Mach count into a waiter state.
                        return KERN_RESOURCE_SHORTAGE;
                    }
                }
                KERN_SUCCESS
            }
            _ => KERN_INVALID_ARGUMENT,
        }
    }

    // Trace only real dispatch main-thread parks and the signal that wakes them.
    // No worker-only semaphore traffic and no logging when the flag is off.
    #[cold]
    fn trace_main_dispatch_semaphore(&mut self, event: &str, name: u32, waiter: u64) {
        static ENABLED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        if !*ENABLED.get_or_init(|| {
            std::env::var_os("WINEGLASS_TRACE_SYNC_WAIT").as_deref()
                == Some(std::ffi::OsStr::new("1"))
        }) {
            return;
        }
        let count = &mut self.threads.semaphores.trace_events;
        if *count >= 4096 {
            return;
        }
        *count += 1;
        eprintln!(
            "[wineglass:sync] {} handle={:#x} thread={:#x} waiter={:#x} pc={:#x} lr={:#x} fp={:#x}",
            event, name, self.threads.active, waiter, self.cpu.pc, self.cpu.x[30], self.cpu.x[29]
        );
        if *count == 4096 {
            eprintln!("[wineglass:sync] main dispatch semaphore trace limit reached");
        }
    }
    fn mach_semaphore_create(&mut self, task: u32, out: u64, policy: u32, value: i32) -> u64 {
        if task != MACH_TASK_SELF_PORT
            || value < 0
            || !matches!(policy, SYNC_POLICY_FIFO | SYNC_POLICY_LIFO)
        {
            return KERN_INVALID_ARGUMENT;
        }
        let semaphores = &mut self.threads.semaphores;
        let name = semaphores.next_name;
        // Never reuse a stale guest name or issue MACH_PORT_DEAD.
        if name == u32::MAX || semaphores.by_name.len() >= MAX_SEMAPHORES {
            return KERN_RESOURCE_SHORTAGE;
        }
        if out == 0 || self.memory.write_u32(out, name).is_err() {
            return KERN_INVALID_ADDRESS;
        }
        semaphores.next_name += 1;
        semaphores.by_name.insert(
            name,
            Semaphore {
                value,
                lifo: policy == SYNC_POLICY_LIFO,
                owners: None,
            },
        );
        KERN_SUCCESS
    }

    fn mach_semaphore_destroy(&mut self, task: u32, name: u32) -> u64 {
        let table = &mut self.threads.semaphores.by_name;
        if task != MACH_TASK_SELF_PORT || !table.get(&name).is_some_and(|s| s.owners.is_none()) {
            return KERN_INVALID_ARGUMENT;
        }
        table.remove(&name);
        while let Some(index) = self
            .threads
            .blocked
            .iter()
            .position(|&(_, wait)| matches!(wait, Wait::Semaphore(port) if port == name))
        {
            let (id, _) = self.threads.blocked.remove(index).unwrap();
            self.threads.resume(id, Some(KERN_TERMINATED));
        }
        KERN_SUCCESS
    }
}

#[cfg(test)]
mod tests {
    use crate::{CpuState, ExecError, GuestMemory, Machine, ResolvedImport, StubRegistry};

    const PC: u64 = 0x1000;
    const OUT: u64 = 0x1050;
    const WAIT_WORKER: u64 = 0x1100;
    const SIGNAL_WORKER: u64 = 0x1200;
    const MAIN_WAIT: u64 = 0x1300;
    const CREATE: u64 = 0x1800;
    const DESTROY: u64 = 0x1810;
    const SIGNAL: u64 = 0x1820;
    const WAIT: u64 = 0x1830;
    const TASK: u64 = 0x103;
    const UNTOUCHED: u32 = 0xdead_beef;

    fn branch(pc: u64, target: u64, link: bool) -> u32 {
        (if link { 0x9400_0000 } else { 0x1400_0000 }) | ((target - pc) / 4) as u32
    }

    #[test]
    fn swift_dispatch_semaphore_overlay_uses_swiftself_and_real_scheduler() {
        const WAIT_SWIFT: &str = "_$sSo21OS_dispatch_semaphoreC8DispatchE4waityyF";
        const SIGNAL_SWIFT: &str = "_$sSo21OS_dispatch_semaphoreC8DispatchE6signalSiyF";
        let mut mem = GuestMemory::new();
        mem.map_region(PC, 0x1000);
        let stubs = StubRegistry::with_builtins();
        let imports = [(WAIT_SWIFT, WAIT), (SIGNAL_SWIFT, SIGNAL)]
            .into_iter()
            .map(|(name, stub_addr)| {
                assert!(stubs.has_handler(name));
                ResolvedImport {
                    name: name.into(),
                    library: None,
                    stub_addr,
                    known: true,
                }
            })
            .collect();
        let mut m = Machine::new(CpuState::new(PC, 0), mem, stubs, imports);
        let sem = m.dispatch_semaphore_call("dispatch_semaphore_create", 1, 0);
        let other = m.dispatch_semaphore_call("dispatch_semaphore_create", 0, 0);
        m.cpu.x[20] = sem;
        assert_eq!(call(&mut m, WAIT, [other, 123, 0, 0]), 0);
        assert!(!m.threads.main_waiting());
        // Both actual handles are empty: wait consumed only swiftself's permit.
        assert_eq!(
            m.dispatch_semaphore_call("dispatch_semaphore_wait", sem, 0),
            1
        );
        assert_eq!(
            m.dispatch_semaphore_call("dispatch_semaphore_wait", other, 0),
            1
        );
        assert_eq!(call(&mut m, SIGNAL, [other, 0, 0, 0]), 0);
        assert_eq!(call(&mut m, WAIT, [other, 0, 0, 0]), 0);
        assert!(!m.threads.main_waiting());
        // Infinite wait parks the active guest thread, regardless of x1/deadline.
        m.pthread_call(WAIT_SWIFT, [other, 0, 0, 0, 0, 0, 0, 0], PC)
            .unwrap();
        assert!(m.threads.main_waiting());
        m.threads.expire_timed_semaphore_waiters_with(|_| true);
        assert!(m.threads.main_waiting());
        m.threads.active = 2;
        m.pthread_call(SIGNAL_SWIFT, [other, 0, 0, 0, 0, 0, 0, 0], PC)
            .unwrap();
        assert_eq!(m.cpu.x[0], 1); // Int: one actual waiter woken
        assert!(!m.threads.main_waiting());
        assert_eq!(m.threads.main_status.take(), Some(0));
        assert_eq!(
            m.dispatch_semaphore_call("dispatch_semaphore_wait", sem, 0),
            1
        );
        assert_eq!(
            m.dispatch_semaphore_call("dispatch_semaphore_wait", other, 0),
            1
        );
        // Invalid swiftself cannot silently acquire or signal a valid x0 handle.
        m.threads.active = super::super::MAIN;
        m.cpu.x[20] = 0;
        for op in [WAIT_SWIFT, SIGNAL_SWIFT] {
            assert!(matches!(
                m.pthread_call(op, [sem, 0, 0, 0, 0, 0, 0, 0], PC),
                Err(ExecError::Pthread("invalid Swift Dispatch semaphore"))
            ));
        }
        assert!(!m.threads.main_waiting());
    }

    #[test]
    fn dispatch_semaphore_consumes_one_signal() {
        let mut m = machine();
        let sem = m.dispatch_semaphore_call("dispatch_semaphore_create", 0, 0);
        assert_ne!(sem, 0);
        assert_ne!(
            m.dispatch_semaphore_call("dispatch_semaphore_wait", sem, 0),
            0
        );
        assert_eq!(
            m.dispatch_semaphore_call("dispatch_semaphore_signal", sem, 0),
            0
        );
        assert_eq!(
            m.dispatch_semaphore_call("dispatch_semaphore_wait", sem, 0),
            0
        );
        assert_ne!(
            m.dispatch_semaphore_call("dispatch_semaphore_wait", sem, 0),
            0
        );
    }

    #[test]
    fn dispatch_timed_wait_signal_and_expiry_preserve_permit_count() {
        let mut m = machine();
        let sem = m.dispatch_semaphore_call("dispatch_semaphore_create", 0, 0);
        let far = wineglass_host::monotonic_nanos() + 60_000_000_000;
        // Main waits with a finite future deadline. Signal from a worker,
        // direct handoff to waiter (not an extra permit).
        assert_eq!(
            m.dispatch_semaphore_call("dispatch_semaphore_wait", sem, far),
            0
        );
        assert!(m.threads.main_waiting());
        assert!(m.threads.next_sleep_deadline().is_some());
        m.threads.active = 2;
        assert_eq!(
            m.dispatch_semaphore_call("dispatch_semaphore_signal", sem, 0),
            1
        );
        assert!(!m.threads.main_waiting());
        assert_eq!(m.threads.main_status.take(), Some(0));
        m.threads.active = super::super::MAIN;
        assert_eq!(
            m.dispatch_semaphore_call("dispatch_semaphore_wait", sem, 0),
            1
        );
        // Expire at a deterministic synthetic deadline, no real-time sleep.
        assert_eq!(
            m.dispatch_semaphore_call("dispatch_semaphore_wait", sem, far),
            0
        );
        m.threads
            .expire_timed_semaphore_waiters_with(|deadline| deadline == far);
        assert!(!m.threads.main_waiting());
        assert_eq!(m.threads.main_status.take(), Some(1));
        // Signal after timeout supplies exactly one permit for a later waiter.
        assert_eq!(
            m.dispatch_semaphore_call("dispatch_semaphore_signal", sem, 0),
            0
        );
        assert_eq!(
            m.dispatch_semaphore_call("dispatch_semaphore_wait", sem, 1),
            0
        );
        assert_eq!(
            m.dispatch_semaphore_call("dispatch_semaphore_wait", sem, 1),
            1
        );
        // Forever still uses ordinary semaphore wait, never taken by expiry.
        assert_eq!(
            m.dispatch_semaphore_call("dispatch_semaphore_wait", sem, u64::MAX),
            0
        );
        m.threads.expire_timed_semaphore_waiters_with(|_| true);
        assert!(m.threads.main_waiting());
    }

    #[test]
    fn timed_dispatch_workers_resume_fifo_and_timeout_with_actual_return_register() {
        let mut mem = GuestMemory::new();
        mem.map_region(PC, 0x1000);
        let code = 0x1100;
        let wait = 0x1830;
        for (i, w) in [
            0xaa0003f3,
            0xaa1e03f4,
            0xf9400260,
            0xf9400661,
            branch(code + 16, wait, true),
            0xf9000a60,
            0xaa1403fe,
            0xd65f03c0,
        ]
        .into_iter()
        .enumerate()
        {
            mem.write_u32(code + 4 * i as u64, w).unwrap();
        }
        let mut m = Machine::new(
            CpuState::new(PC, 0),
            mem,
            StubRegistry::with_builtins(),
            vec![ResolvedImport {
                name: "_dispatch_semaphore_wait".into(),
                library: None,
                stub_addr: wait,
                known: true,
            }],
        );
        let sem = m.dispatch_semaphore_call("dispatch_semaphore_create", 0, 0);
        let deadline = wineglass_host::monotonic_nanos() + 60_000_000_000;
        for block in [0x1400, 0x1440] {
            m.memory.write_u64(block, sem).unwrap();
            m.memory.write_u64(block + 8, deadline).unwrap();
            m.memory.write_u64(block + 16, u64::MAX).unwrap();
            start_worker(&mut m, code, block, block + 24);
            m.pump_pthreads().unwrap();
            assert_eq!(m.memory.read_u64(block + 16).unwrap(), u64::MAX);
        }
        assert_eq!(m.threads.blocked.len(), 2);
        assert_eq!(
            m.dispatch_semaphore_call("dispatch_semaphore_signal", sem, 0),
            1
        );
        m.pump_pthreads().unwrap();
        assert_eq!(m.memory.read_u64(0x1410).unwrap(), 0);
        assert_eq!(m.memory.read_u64(0x1450).unwrap(), u64::MAX);
        m.threads
            .expire_timed_semaphore_waiters_with(|when| when == deadline);
        m.pump_pthreads().unwrap();
        assert_eq!(m.memory.read_u64(0x1450).unwrap(), 1);
        assert_eq!(
            m.dispatch_semaphore_call("dispatch_semaphore_wait", sem, 0),
            1
        );
        assert!(m.threads.blocked.is_empty());
    }

    #[test]
    fn dispatch_balanced_release_does_not_exhaust_the_live_object_limit() {
        let mut m = machine();
        for _ in 0..(super::MAX_SEMAPHORES + 16) {
            let sem = m.dispatch_semaphore_call("dispatch_semaphore_create", 0, 0);
            assert_ne!(sem, 0);
            m.pthread_call("dispatch_retain", [sem, 0, 0, 0, 0, 0, 0, 0], PC)
                .unwrap();
            m.pthread_call("dispatch_release", [sem, 0, 0, 0, 0, 0, 0, 0], PC)
                .unwrap();
            assert_eq!(
                m.dispatch_semaphore_call("dispatch_semaphore_signal", sem, 0),
                0
            );
            assert_eq!(
                m.dispatch_semaphore_call("dispatch_semaphore_wait", sem, 0),
                0
            );
            m.pthread_call("dispatch_release", [sem, 0, 0, 0, 0, 0, 0, 0], PC)
                .unwrap();
            assert!(!m.threads.semaphores.by_name.contains_key(&(sem as u32)));
        }
    }

    #[test]
    fn dispatch_supports_more_than_four_thousand_live_wait_handles() {
        let mut m = machine();
        let mut handles = Vec::new();
        for _ in 0..(super::SEMAPHORE_PRESSURE_THRESHOLD + 16) {
            let sem = m.dispatch_semaphore_call("dispatch_semaphore_create", 0, 0);
            assert_ne!(sem, 0);
            handles.push(sem);
        }
        assert!(handles.windows(2).all(|pair| pair[0] != pair[1]));
        let last = *handles.last().unwrap();
        assert_eq!(
            m.dispatch_semaphore_call("dispatch_semaphore_signal", last, 0),
            0
        );
        assert_eq!(
            m.dispatch_semaphore_call("dispatch_semaphore_wait", last, 0),
            0
        );
        for sem in handles {
            assert_eq!(m.dispatch_object_ref(sem, false), Ok(0));
        }
        assert!(m.threads.semaphores.by_name.is_empty());
    }

    #[test]
    fn dispatch_last_release_checks_active_permits_and_handle_kind() {
        let mut m = machine();
        let sem = m.dispatch_semaphore_call("dispatch_semaphore_create", 1, 0);
        assert_ne!(sem, 0);
        assert_eq!(
            m.dispatch_semaphore_call("dispatch_semaphore_wait", sem, 0),
            0
        );
        assert!(m.dispatch_object_ref(sem, false).is_err());
        assert_eq!(
            m.dispatch_semaphore_call("dispatch_semaphore_signal", sem, 0),
            0
        );
        assert!(m.dispatch_object_ref(sem | (1 << 32), false).is_err());
        assert_ne!(
            m.mach_semaphore_call("semaphore_destroy", TASK, sem, 0, 0),
            0
        );
        assert_eq!(m.dispatch_object_ref(sem, false), Ok(0));

        assert_eq!(
            m.mach_semaphore_call("semaphore_create", TASK, OUT, 0, 1),
            0
        );
        let port = u64::from(m.memory.read_u32(OUT).unwrap());
        assert!(m.dispatch_object_ref(port, false).is_err());
        assert_eq!(m.mach_semaphore_call("semaphore_wait", port, 0, 0, 0), 0);
        assert_eq!(
            m.mach_semaphore_call("semaphore_destroy", TASK, port, 0, 0),
            0
        );
    }

    fn machine() -> Machine {
        let mut memory = GuestMemory::new();
        memory.map_region(PC, 0x1000);
        // Keep the worker's argument and return address across _semaphore_wait.
        let code = [
            0xaa00_03f3, // mov x19, x0
            0xaa1e_03f4, // mov x20, x30
            0xb940_0260, // ldr w0, [x19]
            branch(WAIT_WORKER + 12, WAIT, true),
            0xb900_0660, // str w0, [x19, #4]
            0xaa14_03fe, // mov x30, x20
            0xd65f_03c0, // ret
        ];
        for (i, &word) in code.iter().enumerate() {
            memory
                .write_u32(WAIT_WORKER + (i as u64) * 4, word)
                .unwrap();
        }
        // A startup-style worker signals one semaphore, then blocks on a second.
        let startup_code = [
            0xaa00_03f3, // mov x19, x0
            0xaa1e_03f4, // mov x20, x30
            0xb940_0260, // ldr w0, [x19]
            branch(SIGNAL_WORKER + 12, SIGNAL, true),
            0xb940_0660, // ldr w0, [x19, #4]
            branch(SIGNAL_WORKER + 20, WAIT, true),
            0xb900_0a60, // str w0, [x19, #8]
            0xaa14_03fe, // mov x30, x20
            0xd65f_03c0, // ret
        ];
        for (i, &word) in startup_code.iter().enumerate() {
            memory
                .write_u32(SIGNAL_WORKER + (i as u64) * 4, word)
                .unwrap();
        }
        let main_code = [
            0xaa1e_03f4, // mov x20, x30
            branch(MAIN_WAIT + 4, WAIT, true),
            0xb900_0020, // str w0, [x1]
            0xaa14_03fe, // mov x30, x20
            0xd65f_03c0, // ret
        ];
        for (i, &word) in main_code.iter().enumerate() {
            memory.write_u32(MAIN_WAIT + (i as u64) * 4, word).unwrap();
        }
        let stubs = StubRegistry::with_builtins();
        let imports = [
            ("_semaphore_create", CREATE),
            ("_semaphore_destroy", DESTROY),
            ("_semaphore_signal", SIGNAL),
            ("_semaphore_wait", WAIT),
        ]
        .into_iter()
        .map(|(name, stub_addr)| ResolvedImport {
            known: stubs.has_handler(name),
            name: name.into(),
            library: None,
            stub_addr,
        })
        .collect();
        Machine::new(CpuState::new(PC, 0), memory, stubs, imports)
    }

    fn call(m: &mut Machine, addr: u64, args: [u64; 4]) -> u64 {
        m.cpu.pc = addr;
        m.cpu.x[30] = PC;
        m.cpu.x[..4].copy_from_slice(&args);
        m.step().unwrap();
        assert_eq!(m.cpu.pc, PC);
        m.cpu.x[0]
    }

    fn create(m: &mut Machine, policy: u64, count: u64) -> u64 {
        m.memory.write_u64(OUT, 0x1234_5678_ffff_ffff).unwrap();
        assert_eq!(call(m, CREATE, [TASK, OUT, policy, count]), 0);
        assert_eq!(m.memory.read_u32(OUT + 4).unwrap(), 0x1234_5678);
        let port = u64::from(m.memory.read_u32(OUT).unwrap());
        assert!(![0, TASK, u64::from(u32::MAX)].contains(&port));
        port
    }

    fn start_worker(m: &mut Machine, code: u64, arg: u64, slot: u64) {
        m.pthread_call("pthread_create", [slot, 0, code, arg, 0, 0, 0, 0], PC)
            .unwrap();
        assert_eq!(m.cpu.x[0], 0);
    }

    fn start_waiter(m: &mut Machine, port: u64, block: u64) -> u64 {
        m.memory.write_u32(block, port as u32).unwrap();
        m.memory.write_u32(block + 4, UNTOUCHED).unwrap();
        start_worker(m, WAIT_WORKER, block, block + 8);
        m.pump_pthreads().unwrap();
        assert_eq!(m.memory.read_u32(block + 4).unwrap(), UNTOUCHED);
        block + 4
    }

    fn startup_worker_attributes(m: &mut Machine, attr: u64, priority: u32) {
        use crate::stubs::StubOutcome;
        let param = attr + 64;
        m.memory.write_u64(param, u64::from(priority)).unwrap();
        for (op, value) in [
            ("pthread_attr_init", 0),
            ("pthread_attr_setdetachstate", 2),
            ("pthread_attr_setstacksize", 0x24000),
            ("pthread_attr_setschedpolicy", 4),
            ("pthread_attr_setschedparam", param),
        ] {
            assert_eq!(
                m.stubs.dispatch(
                    op,
                    [attr, value, 0, 0, 0, 0, 0, 0],
                    PC,
                    PC,
                    0,
                    &mut m.memory
                ),
                Some(StubOutcome::Return(0)),
                "{op}"
            );
        }
    }

    #[test]
    fn fixed_priority_worker_runs_first_without_starving_normal_threads() {
        let mut m = machine();
        let marker = 0x1400;
        // mov w1,#42; str w1,[x0]; b .  Both workers consume subsequent slices.
        for (i, w) in [0x5280_0541, 0xb900_0001, 0x1400_0000]
            .into_iter()
            .enumerate()
        {
            m.memory.write_u32(marker + (i as u64) * 4, w).unwrap();
        }
        let low = 0x1450;
        let high = 0x1454;
        let attr = 0x1480;
        start_worker(&mut m, marker, low, 0x1080);
        startup_worker_attributes(&mut m, attr, 90);
        m.pthread_call(
            "pthread_create",
            [0x1088, attr, marker, high, 0, 0, 0, 0],
            PC,
        )
        .unwrap();
        assert_eq!(
            m.cpu.x[0], 0,
            "valid Darwin fixed-priority attributes permit creation"
        );
        m.pump_pthreads().unwrap();
        assert_eq!(m.memory.read_u32(high).unwrap(), 42);
        assert_eq!(
            m.memory.read_u32(low).unwrap(),
            0,
            "the newer higher priority worker ran first"
        );
        for _ in 0..4 {
            m.pump_pthreads().unwrap();
        }
        assert_eq!(
            m.memory.read_u32(low).unwrap(),
            42,
            "a runnable high priority worker cannot starve the guest"
        );
    }

    #[test]
    fn stored_signals_are_consumed_and_a_worker_can_wake_the_main_thread() {
        let mut m = machine();
        let port = create(&mut m, 0, 1);
        assert_eq!(call(&mut m, SIGNAL, [port, 0, 0, 0]), 0);
        assert_eq!(call(&mut m, SIGNAL, [port, 0, 0, 0]), 0);
        for _ in 0..3 {
            assert_eq!(call(&mut m, WAIT, [port, 0, 0, 0]), 0);
            assert!(!m.threads.main_waiting());
        }
        let work = create(&mut m, 0, 0);
        let args = 0x1090;
        m.memory.write_u32(args, port as u32).unwrap();
        m.memory.write_u32(args + 4, work as u32).unwrap();
        m.memory.write_u32(args + 8, UNTOUCHED).unwrap();
        m.memory.write_u32(args + 12, UNTOUCHED).unwrap();
        let attr = 0x10c0;
        startup_worker_attributes(&mut m, attr, 90);
        m.pthread_call(
            "pthread_create",
            [0x1080, attr, SIGNAL_WORKER, args, 0, 0, 0, 0],
            PC,
        )
        .unwrap();
        assert_eq!(m.cpu.x[0], 0, "the audio-style worker must actually start");

        assert_eq!(
            m.call_guest_callback(MAIN_WAIT, &[port, args + 12], &[], 128)
                .unwrap(),
            0
        );
        assert_eq!(
            m.memory.read_u32(args + 12).unwrap(),
            0,
            "main continued after startup"
        );
        assert_eq!(
            m.memory.read_u32(args + 8).unwrap(),
            UNTOUCHED,
            "worker remained parked"
        );
        assert_eq!(call(&mut m, SIGNAL, [work, 0, 0, 0]), 0);
        m.pump_pthreads().unwrap();
        assert_eq!(m.memory.read_u32(args + 8).unwrap(), 0);
        call(&mut m, WAIT, [port, 0, 0, 0]);
        assert!(
            m.threads.main_waiting(),
            "a wake must not also store a signal"
        );
    }

    #[test]
    fn signal_wakes_only_one_worker_in_the_selected_wait_order() {
        for policy in [0, 2] {
            let mut m = machine();
            let port = create(&mut m, policy, 0);
            let a = start_waiter(&mut m, port, 0x1060);
            let b = start_waiter(&mut m, port, 0x1070);
            let (first, second) = if policy == 0 { (a, b) } else { (b, a) };
            assert_eq!(call(&mut m, SIGNAL, [port, 0, 0, 0]), 0);
            m.pump_pthreads().unwrap();
            assert_eq!(m.memory.read_u32(first).unwrap(), 0);
            assert_eq!(m.memory.read_u32(second).unwrap(), UNTOUCHED);
            assert_eq!(call(&mut m, SIGNAL, [port, 0, 0, 0]), 0);
            m.pump_pthreads().unwrap();
            assert_eq!(m.memory.read_u32(second).unwrap(), 0);
        }
    }

    #[test]
    fn destroy_wakes_waiters_with_terminated_and_invalidates_the_port() {
        let mut m = machine();
        let port = create(&mut m, 0, 0);
        let a = start_waiter(&mut m, port, 0x1060);
        let b = start_waiter(&mut m, port, 0x1070);
        assert_eq!(call(&mut m, DESTROY, [TASK, port, 0, 0]), 0);
        m.pump_pthreads().unwrap();
        m.pump_pthreads().unwrap();
        assert_eq!(m.memory.read_u32(a).unwrap(), 37);
        assert_eq!(m.memory.read_u32(b).unwrap(), 37);
        assert_eq!(call(&mut m, SIGNAL, [port, 0, 0, 0]), 15);
        assert_eq!(call(&mut m, WAIT, [port, 0, 0, 0]), 15);
        assert_eq!(call(&mut m, DESTROY, [TASK, port, 0, 0]), 4);
        assert_ne!(create(&mut m, 0, 0), port);
    }

    #[test]
    fn invalid_arguments_leave_output_and_live_counts_unchanged() {
        let mut m = machine();
        m.memory.write_u32(OUT, UNTOUCHED).unwrap();
        for args in [
            [0, OUT, 0, 1],
            [TASK, OUT, 1, 0],
            [TASK, OUT, 0, u32::MAX as u64],
        ] {
            assert_eq!(call(&mut m, CREATE, args), 4);
            assert_eq!(m.memory.read_u32(OUT).unwrap(), UNTOUCHED);
        }
        m.memory.write_u32(0x1ffc, UNTOUCHED).unwrap();
        assert_eq!(call(&mut m, CREATE, [TASK, 0x1ffe, 0, 0]), 1);
        assert_eq!(m.memory.read_u32(0x1ffc).unwrap(), UNTOUCHED);
        let port = create(&mut m, 0, 1);
        assert_eq!(call(&mut m, DESTROY, [0, port, 0, 0]), 4);
        assert_eq!(call(&mut m, WAIT, [TASK, 0, 0, 0]), 20);
        assert!(!m.threads.main_waiting());
        assert_eq!(call(&mut m, WAIT, [port, 0, 0, 0]), 0);
        assert!(!m.threads.main_waiting());
        call(&mut m, WAIT, [port, 0, 0, 0]);
        assert!(matches!(m.pump_pthreads(), Err(ExecError::Pthread(_))));
    }
}
