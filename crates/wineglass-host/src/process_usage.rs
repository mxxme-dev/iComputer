//! CPU accounting for the host process running the guest, not wall-clock elapsed time.
use std::time::Duration;

/// (user CPU, kernel CPU), summed across the emulator's process threads.
#[cfg(windows)]
pub fn process_cpu_times() -> Option<(Duration, Duration)> {
    use std::ffi::c_void;

    // GetProcessTimes returns 100 ns units in a pair of DWORDs.
    #[derive(Default)]
    #[repr(C)]
    struct FileTime {
        lo: u32,
        hi: u32,
    }
    impl FileTime {
        fn duration(self) -> Duration {
            let ticks = (u64::from(self.hi) << 32) | u64::from(self.lo);
            Duration::from_micros(ticks / 10)
        }
    }
    #[link(name = "kernel32")]
    extern "system" {
        fn GetCurrentProcess() -> *mut c_void;
        fn GetProcessTimes(
            process: *mut c_void,
            creation: *mut FileTime,
            exit: *mut FileTime,
            kernel: *mut FileTime,
            user: *mut FileTime,
        ) -> i32;
    }
    let (mut creation, mut exit, mut kernel, mut user) = Default::default();
    // SAFETY: this is the current process's pseudo-handle; all outputs point
    // to separate, correctly aligned FILETIMEs for the duration of the call.
    let ok = unsafe {
        GetProcessTimes(
            GetCurrentProcess(),
            &mut creation,
            &mut exit,
            &mut kernel,
            &mut user,
        )
    };
    (ok != 0).then(|| (user.duration(), kernel.duration()))
}

#[cfg(unix)]
pub fn process_cpu_times() -> Option<(Duration, Duration)> {
    fn duration(tv: libc::timeval) -> Option<Duration> {
        let sec = u64::try_from(tv.tv_sec).ok()?;
        let us = u32::try_from(tv.tv_usec).ok()?;
        (us < 1_000_000).then(|| Duration::new(sec, us * 1_000))
    }
    let mut usage = std::mem::MaybeUninit::<libc::rusage>::uninit();
    // SAFETY: getrusage initializes its output on success, and no host struct
    // is copied into guest memory.
    let usage = unsafe {
        if libc::getrusage(libc::RUSAGE_SELF, usage.as_mut_ptr()) != 0 {
            return None;
        }
        usage.assume_init()
    };
    Some((duration(usage.ru_utime)?, duration(usage.ru_stime)?))
}

#[cfg(not(any(unix, windows)))]
pub fn process_cpu_times() -> Option<(Duration, Duration)> {
    None
}

#[cfg(all(test, any(unix, windows)))]
mod tests {
    use super::*;
    #[test]
    fn host_process_cpu_is_monotonic() {
        let (u0, s0) = process_cpu_times().unwrap();
        let (u1, s1) = process_cpu_times().unwrap();
        assert!(u1 >= u0 && s1 >= s0);
    }
}
