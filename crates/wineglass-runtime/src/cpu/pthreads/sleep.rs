//! Monotonic sleep deadlines in the cooperative guest scheduler.
use super::{ExecError, Machine, Threads, Wait};
use std::time::{Duration, Instant};

const EOVERFLOW: u32 = 84;

impl Threads {
    pub(in crate::cpu) fn active_is_asleep(&self) -> bool {
        if self.on_main_thread() && !self.main_waiting() {
            return false;
        }
        self.blocked
            .iter()
            .any(|&(id, wait)| id == self.active && matches!(wait, Wait::Sleep(_)))
    }

    pub(in crate::cpu) fn abandon_active_sleep(&mut self) {
        let active = self.active;
        let pos = self
            .blocked
            .iter()
            .position(|&(id, wait)| id == active && matches!(wait, Wait::Sleep(_)));
        if let Some(i) = pos {
            self.blocked.remove(i);
        }
    }

    pub(super) fn next_sleep_deadline(&self) -> Option<Instant> {
        self.blocked
            .iter()
            .filter_map(|&(_, wait)| match wait {
                Wait::Sleep(deadline) => Some(deadline),
                Wait::TimedSemaphore { deadline, .. } => {
                    crate::stubs::dispatch_wait_remaining(deadline)
                        // A very distant deadline need not fit Instant's entire
                        // range. Scheduler rechecks the encoded actual deadline.
                        .and_then(|remaining| {
                            Instant::now().checked_add(remaining.min(Duration::from_secs(60)))
                        })
                }
                _ => None,
            })
            .min()
    }

    fn wake_sleepers(&mut self, now: Instant) {
        self.expire_timed_semaphore_waiters();
        let mut i = 0;
        while i < self.blocked.len() {
            if matches!(self.blocked[i].1, Wait::Sleep(deadline) if deadline <= now) {
                let (id, _) = self.blocked.remove(i).unwrap();
                self.resume(id, Some(0));
            } else {
                i += 1;
            }
        }
    }
}

impl Machine {
    pub(super) fn pthread_usleep(&mut self, useconds: u32) -> Result<u64, ExecError> {
        self.pthread_sleep_for(Duration::from_micros(u64::from(useconds)))
    }

    fn sleep_error(&mut self, code: u32) -> Result<u64, ExecError> {
        let errno = self.pthread_errno_address()?;
        self.memory.write_u32(errno, code)?;
        Ok(u64::from(u32::MAX)) // Darwin C int -1.
    }

    pub(super) fn pthread_nanosleep(&mut self, req: u64, rem: u64) -> Result<u64, ExecError> {
        // Darwin arm64 timespec is a signed 64-bit time_t and long. Snapshot
        // both before parking; rem is permitted to alias req.
        if req == 0 || (rem != 0 && !self.memory.is_mapped(rem, 16)) {
            return self.sleep_error(14); // EFAULT
        }
        let Ok(raw) = self.memory.read_array::<16>(req) else {
            return self.sleep_error(14);
        };
        let sec = i64::from_le_bytes(raw[..8].try_into().unwrap());
        let nsec = i64::from_le_bytes(raw[8..].try_into().unwrap());
        if sec < 0 || !(0..1_000_000_000).contains(&nsec) {
            return self.sleep_error(22); // EINVAL
        }
        // A remaining interval is returned on signal interruption. Guest
        // signal delivery is not implemented: never invent EINTR or write
        // the optional remainder on ordinary completion.
        self.pthread_sleep_for(Duration::new(sec as u64, nsec as u32))
    }

    fn pthread_sleep_for(&mut self, interval: Duration) -> Result<u64, ExecError> {
        if interval.is_zero() {
            return Ok(0);
        }
        let Some(deadline) = Instant::now().checked_add(interval) else {
            return self.sleep_error(EOVERFLOW);
        };
        // Its return PC/status is saved in the parked context. The guest has
        // no signal-delivery mechanism yet, so only this deadline wakes it.
        self.threads.park(Wait::Sleep(deadline));
        Ok(0)
    }

    pub(super) fn service_thread_sleepers(&mut self) {
        while let Some(deadline) = self.threads.next_sleep_deadline() {
            let now = Instant::now();
            if deadline <= now {
                self.threads.wake_sleepers(now);
                break;
            }
            if !self.threads.main_waiting() || !self.threads.ready.is_empty() {
                break;
            }
            // No runnable guest: idle for at most a few milliseconds, then
            // return to the outer scheduler for cancellation and watchdogs.
            // Never wait on a worker slice or shorten the guest's deadline.
            std::thread::sleep(deadline.duration_since(now).min(Duration::from_millis(5)));
            self.threads.wake_sleepers(Instant::now());
            break;
        }
        if let Some(status) = self.threads.main_status.take() {
            self.cpu.x[0] = status;
        }
    }
}

#[cfg(test)]
mod tests {
    use crate::{CpuState, GuestMemory, Machine, ResolvedImport, StubRegistry};
    use std::time::{Duration, Instant};

    const PC: u64 = 0x1000;
    const WORKER_WRITE: u64 = 0x1100;
    const WORKER_SLEEP: u64 = 0x1200;
    const FLAG: u64 = 0x1400;
    const HANDLE: u64 = 0x1410;
    const RESULT: u64 = 0x1420;
    const USLEEP: u64 = 0x1800;
    const NANO: u64 = 0x1820;
    const REQ: u64 = 0x1460;
    const REM: u64 = 0x1480;
    const JOIN: u64 = 0x1810;
    const SHORT_US: u64 = 2500;

    fn machine() -> Machine {
        let mut mem = GuestMemory::new();
        mem.map_region(PC, 0x1000);
        mem.write_u32(PC, 0xd65f_03c0).unwrap();
        for (start, words) in [
            (WORKER_WRITE, vec![0x5280_0541, 0xb900_0001, 0xd65f_03c0]),
            (
                WORKER_SLEEP,
                vec![
                    0xaa1e_03f4,                          // mov x20,x30
                    0x5280_0000 | (SHORT_US as u32) << 5, // mov w0,#2500
                    0x9400_0000 | ((USLEEP - WORKER_SLEEP - 8) / 4) as u32,
                    0x5280_00e0, // mov w0,#7
                    0xaa14_03fe, // mov x30,x20
                    0xd65f_03c0, // ret
                ],
            ),
        ] {
            for (i, word) in words.into_iter().enumerate() {
                mem.write_u32(start + 4 * (i as u64), word).unwrap();
            }
        }
        let stubs = StubRegistry::with_builtins();
        let imports = [
            ("_usleep", USLEEP),
            ("_pthread_join", JOIN),
            ("_nanosleep", NANO),
        ]
        .into_iter()
        .map(|(name, stub_addr)| ResolvedImport {
            known: stubs.has_handler(name),
            name: name.into(),
            library: None,
            stub_addr,
        })
        .collect();
        Machine::new(CpuState::new(PC, 0), mem, stubs, imports)
    }

    fn spawn(m: &mut Machine, entry: u64, arg: u64) -> u64 {
        m.pthread_call("pthread_create", [HANDLE, 0, entry, arg, 0, 0, 0, 0], PC)
            .unwrap();
        assert_eq!(m.cpu.x[0], 0);
        m.memory.read_u64(HANDLE).unwrap()
    }

    fn request(m: &mut Machine, sec: i64, ns: i64) {
        m.memory.write_u64(REQ, sec as u64).unwrap();
        m.memory.write_u64(REQ + 8, ns as u64).unwrap();
    }

    #[test]
    fn nanosleep_checks_both_timespec_fields_and_pointer_bounds() {
        let mut m = machine();
        let err = m.pthread_errno_address().unwrap();
        m.memory.write_bytes(REM, &[0x5a; 16]).unwrap();
        for (sec, ns, p, r, code) in [
            (-1, 0, REQ, REM, 22),
            (0, -1, REQ, REM, 22),
            (0, 1_000_000_000, REQ, REM, 22),
            (0, 0, 0, REM, 14),
            (0, 0, 0x1ff8, REM, 14),
            (0, 0, REQ, 0x1ff8, 14),
        ] {
            request(&mut m, sec, ns);
            assert_eq!(
                m.call_guest_callback(NANO, &[p, r], &[], 16).unwrap(),
                i64::from(u32::MAX)
            );
            assert_eq!(m.memory.read_u32(err).unwrap(), code);
            assert!(!m.threads.main_waiting());
        }
        assert_eq!(m.memory.read_array::<16>(REM).unwrap(), [0x5a; 16]);
        request(&mut m, 0, 0);
        assert_eq!(
            m.call_guest_callback(NANO, &[REQ, REQ], &[], 16).unwrap(),
            0
        );
    }

    #[test]
    fn nanosleep_parks_only_the_caller_and_keeps_remainder_on_completion() {
        let mut m = machine();
        m.memory.write_bytes(REM, &[0x5a; 16]).unwrap();
        spawn(&mut m, WORKER_WRITE, FLAG);
        request(&mut m, 0, 16_777_216); // top of the Unity lock-backoff range
        let now = Instant::now();
        m.cpu.pc = NANO;
        m.cpu.x[30] = PC;
        m.cpu.x[0] = REQ;
        m.cpu.x[1] = REM;
        m.step().unwrap();
        assert!(m.threads.main_waiting());
        m.pump_pthreads().unwrap();
        assert_eq!(m.memory.read_u32(FLAG).unwrap(), 42);
        while m.threads.main_waiting() {
            m.pump_pthreads().unwrap();
        }
        assert!(now.elapsed() >= Duration::from_nanos(16_777_216));
        assert_eq!(m.memory.read_array::<16>(REM).unwrap(), [0x5a; 16]);
    }

    #[test]
    fn nanosleep_watchdog_can_abandon_an_idle_call_without_poisoning_next_callback() {
        let mut m = machine();
        request(&mut m, 10, 0);
        assert!(matches!(
            m.call_guest_callback_with_timeout(NANO, &[REQ, 0], &[], Duration::from_millis(10)),
            Err(crate::ExecError::CallbackDeadline { .. })
        ));
        assert!(!m.threads.main_waiting());
        request(&mut m, 0, 0);
        assert_eq!(m.call_guest_callback(NANO, &[REQ, 0], &[], 16).unwrap(), 0);
    }

    #[test]
    fn usleep_parks_main_and_runs_ready_sibling_before_the_deadline() {
        let mut m = machine();
        spawn(&mut m, WORKER_WRITE, FLAG);
        m.cpu.pc = USLEEP;
        m.cpu.x[30] = PC;
        m.cpu.x[0] = 5_000_000; // Darwin accepts intervals greater than one second.
        m.step().unwrap();
        assert!(m.threads.main_waiting());
        assert_eq!(m.memory.read_u32(FLAG).unwrap(), 0);
        m.pump_pthreads().unwrap();
        assert_eq!(m.memory.read_u32(FLAG).unwrap(), 42);
        assert!(
            m.threads.main_waiting(),
            "runnable work did not wait for the deadline"
        );
    }

    #[test]
    fn usleep_wakes_a_worker_when_main_is_joining_it_and_no_other_thread_is_ready() {
        let mut m = machine();
        let worker = spawn(&mut m, WORKER_SLEEP, 0);
        let before = Instant::now();
        assert_eq!(
            m.call_guest_callback(JOIN, &[worker, RESULT], &[], 128)
                .unwrap(),
            0
        );
        assert!(before.elapsed() >= Duration::from_micros(SHORT_US));
        assert_eq!(m.memory.read_u64(RESULT).unwrap(), 7);
    }

    #[test]
    fn usleep_resumes_an_idle_main_and_preserves_thread_errno() {
        let mut m = machine();
        let errno = m.pthread_errno_address().unwrap();
        m.memory.write_u32(errno, 17).unwrap();
        let before = Instant::now();
        assert_eq!(
            m.call_guest_callback(USLEEP, &[SHORT_US], &[], 16).unwrap(),
            0
        );
        assert!(before.elapsed() >= Duration::from_micros(SHORT_US));
        assert!(!m.threads.main_waiting());
        assert_eq!(m.memory.read_u32(errno).unwrap(), 17);
    }

    #[test]
    fn usleep_zero_uses_only_the_darwin_32bit_argument_and_does_not_park() {
        let mut m = machine();
        m.cpu.pc = USLEEP;
        m.cpu.x[30] = PC;
        m.cpu.x[0] = 1u64 << 32;
        m.step().unwrap();
        assert_eq!(m.cpu.x[0], 0);
        assert_eq!(m.cpu.pc, PC);
        assert!(!m.threads.main_waiting());
    }
}
