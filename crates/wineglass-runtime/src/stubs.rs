mod calendar_time;
mod clock_extras;
pub(crate) use clock_extras::dispatch_wait_remaining;
mod cxx_primary;
mod error_strings;
mod extra_strings;
mod guest_addrinfo;
#[cfg(test)]
mod guest_addrinfo_tests;
mod guest_async;
mod guest_callback;
mod guest_network_trace;
mod guest_tcp;
mod guest_wait;
mod heap_free;
#[cfg(test)]
mod heap_free_tests;
mod strdup;
mod swift_array;
mod swift_generic_metadata;
mod swift_singleton;
mod swift_stdlib;
pub use guest_async::{GuestAsyncJob, GuestAsyncMailbox};
pub use guest_callback::{GuestCallback, GuestCallbackResult, GuestCallbackReturn};
pub use guest_tcp::{install_guest_tcp, GuestTcp};
pub use guest_wait::GuestWait;
pub(crate) use guest_wait::GuestWaitResult;
mod guest_crc32;
mod guest_deflate;
mod guest_zlib;
mod libcxx;
mod libcxx_threads;
mod log_buffer;
mod os_atomic;
mod strto_int;
pub use log_buffer::{LogSnapshot, StubLog};
mod process_usage;
pub(crate) mod pthread_attrs;
mod scanf;
use crate::memory::GuestMemory;
use std::collections::HashMap;

// Use the host's established C math library rather than computing 2^n first:
// a separately overflowed or underflowed power gives incorrect ldexp results.
#[cfg_attr(all(unix, not(target_vendor = "apple")), link(name = "m"))]
#[cfg_attr(all(windows, target_env = "msvc"), link(name = "ucrt"))]
extern "C" {
    #[link_name = "ldexp"]
    fn host_ldexp(value: f64, exponent: i32) -> f64;
    // On the supported IEEE binary-float hosts scalbnf and ldexpf are
    // equivalent; the Windows UCRT exports scalbnf but not ldexpf.
    #[link_name = "scalbnf"]
    fn host_ldexpf(value: f32, exponent: i32) -> f32;
    #[link_name = "frexp"]
    fn host_frexp(value: f64, exponent: *mut i32) -> f64;
}

#[derive(Debug, Clone)]
pub struct StubArgs<'a> {
    pub name: &'a str,
    pub args: [u64; 8],
    /// Scalar FP/SIMD argument registers d0..d7 (raw 64-bit bits).
    pub fp: [u64; 8],
    /// Return address (x30) at stub entry — the call site.
    pub call_site: u64,
    pub guest_pc: u64,
    /// Whether this import is running on the guest main CPU context.
    pub on_main_thread: bool,
    /// Guest stack pointer at stub entry (Darwin variadic args live here).
    pub sp: u64,
    /// Full guest register file at stub entry (x0..x30) for libobjc
    /// `*_xN` specialized symbols whose operand lives in register N.
    pub all_regs: [u64; 31],
    /// Stub-address -> import symbol name map (for resolving data-symbol
    /// values such as `_OBJC_CLASS_$_UIWindow` that the loader points at
    /// stub addresses).
    pub addr_names: std::sync::Arc<std::collections::HashMap<u64, String>>,
}

/// Foundation lock selectors have a distinct scheduler route so tryLock on
/// the same thread returns false, not the recursive unfair-lock diagnostic.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FoundationLockOp {
    Lock,
    TryLock,
    Unlock,
}

/// Outcome a stub handler may request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StubOutcome {
    Sort,
    Pthread,
    /// A real Foundation NSLock operation on its separately allocated guest word.
    FoundationLock {
        address: u64,
        operation: FoundationLockOp,
    },
    CxxThreadKey,
    JumpBuffer(bool),
    MissingMessage,
    /// Raise an actual guest Objective-C exception. The interpreter must unwind
    /// to a verified landing pad, never return to the throwing instruction.
    ObjcThrow {
        object: u64,
        class: String,
    },
    TlvBootstrap,
    TlvAtExit,
    ErrnoAddress,
    ReturnWithErrno {
        value: u64,
        errno: u32,
    },
    Return(u64),
    ResolveGuestSymbol(String),
    ReturnFloat(u64),
    ReturnFloatWithErrno {
        bits: u64,
        errno: u32,
    },
    /// Return four scalar FP registers (d0..d3) — e.g. CGRect returns
    /// (origin.x, origin.y, width, height) as doubles.
    ReturnRect([u64; 4]),
    /// Return a register pair (x0, x1) — e.g. Swift Optional<T> results
    /// (payload in x0, tag in x1) and two-word struct returns.
    Return2(u64, u64),
    /// Return a register triple (x0, x1, x2) — 24-byte struct returns
    /// such as Swift `Decimal` by value.
    Return3(u64, u64, u64),
    /// Tail-call into a guest function address (e.g. guest-registered ObjC IMP),
    /// keeping `x0..x7`, `d0..d7`, and `x30` intact so `ret` returns to caller.
    CallGuest(u64),
    /// Tail-call a guest function with explicit x0..x7 register values
    /// (x30 still returns to the stub caller's continuation).
    CallGuestWithArgs(u64, [u64; 8]),
    /// Call guest code, resume native logic, then return to the original caller.
    GuestCallback(GuestCallback),
    GuestWait(GuestWait),
    Exit(i64),
}

pub type StubHandler = std::sync::Arc<
    std::sync::Mutex<
        dyn FnMut(&StubArgs<'_>, &mut GuestMemory, &mut Vec<u8>) -> StubOutcome + Send,
    >,
>;

/// Wrap a closure as a shareable stub handler.
pub fn stub_handler<F>(f: F) -> StubHandler
where
    F: FnMut(&StubArgs<'_>, &mut GuestMemory, &mut Vec<u8>) -> StubOutcome + Send + 'static,
{
    std::sync::Arc::new(std::sync::Mutex::new(f))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StubCall {
    pub name: String,
    pub args: [u64; 8],
    pub call_site: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedImport {
    pub name: String,
    pub library: Option<String>,
    pub stub_addr: u64,
    pub known: bool,
}

/// Registry of explicit import stubs. Unknown imports are still assigned a
/// stub address by the loader so dispatch can fail precisely (symbol,
/// library, call site) instead of jumping into the void.
pub struct StubRegistry {
    handlers: HashMap<String, StubHandler>,
    dispatch_mailbox: std::sync::Arc<std::sync::Mutex<GuestAsyncMailbox>>,
    cxx_primaries: Option<std::sync::Arc<std::sync::Mutex<cxx_primary::Primaries>>>,
    data_words: HashMap<String, u32>,
    pub(crate) on_main_thread: bool,
    thread_startup_trace_remaining: u8,
    guest_network_trace: guest_network_trace::Trace,
    pub log: StubLog,
    pub stdout: Vec<u8>,
    addr_names: std::sync::Arc<HashMap<u64, String>>,
}

// A task name in the isolated guest Mach namespace, not a host process handle.
pub(crate) const MACH_TASK_SELF_PORT: u32 = 0x103;

impl Default for StubRegistry {
    fn default() -> Self {
        Self::new()
    }
}

impl StubRegistry {
    pub fn new() -> Self {
        Self {
            handlers: HashMap::new(),
            dispatch_mailbox: Default::default(),
            cxx_primaries: None,
            data_words: HashMap::new(),
            on_main_thread: true,
            thread_startup_trace_remaining: if std::env::var_os("WINEGLASS_TRACE_THREAD_STARTUP")
                .is_some_and(|value| value == "1")
            {
                128
            } else {
                0
            },
            guest_network_trace: guest_network_trace::Trace::from_env(),
            log: StubLog::default(),
            stdout: Vec::new(),
            addr_names: std::sync::Arc::new(HashMap::new()),
        }
    }

    /// Shared native submission-only mailbox serviced by the guest scheduler.
    pub fn guest_async_mailbox(&self) -> std::sync::Arc<std::sync::Mutex<GuestAsyncMailbox>> {
        self.dispatch_mailbox.clone()
    }

    pub fn with_builtins() -> Self {
        let mut r = Self::new();
        r.install_builtins();
        r
    }

    /// Record stub-address -> symbol mappings (called by the loader with
    /// the resolved import plan) so handlers can resolve data-symbol
    /// class pointers (`_OBJC_CLASS_$_*`) back to names.
    pub fn set_resolved_imports(&mut self, resolved: &[ResolvedImport]) {
        self.addr_names = std::sync::Arc::new(
            resolved
                .iter()
                .map(|r| (r.stub_addr, r.name.clone()))
                .collect(),
        );
    }

    /// Register the actual address of a loader-materialized data export for
    /// symbol identity checks, independent of the executable stub dispatch map.
    pub fn record_resolved_data_symbol(&mut self, addr: u64, name: &str) {
        if addr != 0 {
            std::sync::Arc::make_mut(&mut self.addr_names).insert(addr, name.to_owned());
        }
    }

    pub fn resolved_symbol_name(&self, addr: u64) -> Option<&str> {
        self.addr_names.get(&addr).map(String::as_str)
    }

    pub(crate) fn add_dynamic_import_name(&mut self, addr: u64, name: String) {
        std::sync::Arc::make_mut(&mut self.addr_names).insert(addr, name);
    }

    /// Register under every alias (with and without the Mach-O leading `_`).
    pub fn register(&mut self, name: &str, handler: StubHandler) {
        // std HashMap cannot clone Box<dyn FnMut>; register one canonical
        // entry and resolve aliases at lookup time instead (see `resolve`).
        self.handlers.insert(name.to_string(), handler);
    }

    /// Initial guest value of a registered 32-bit imported data symbol.
    pub fn register_data_word_u32(&mut self, name: &str, value: u32) {
        self.data_words.insert(name.to_string(), value);
    }

    pub fn data_word_u32(&self, name: &str) -> Option<u32> {
        self.data_words
            .get(name)
            .or_else(|| {
                name.strip_prefix('_')
                    .and_then(|bare| self.data_words.get(bare))
            })
            .copied()
    }

    pub fn has_handler(&self, name: &str) -> bool {
        Self::get_handler(&self.handlers, name).is_some()
    }

    /// Clone a registered import handler for a compatibility layer that needs
    /// to wrap an existing scoped service (e.g. bundle descriptors and sockets).
    pub fn registered_handler(&self, name: &str) -> Option<StubHandler> {
        Self::get_handler(&self.handlers, name).cloned()
    }
    fn get_handler<'a>(
        handlers: &'a HashMap<String, StubHandler>,
        name: &str,
    ) -> Option<&'a StubHandler> {
        if let Some(h) = handlers.get(name) {
            return Some(h);
        }
        match name.strip_prefix('_') {
            Some(bare) => handlers.get(bare),
            None => handlers.get(&format!("_{name}")),
        }
    }

    pub(crate) fn thread_startup_trace_enabled(&self) -> bool {
        self.thread_startup_trace_remaining != 0
    }

    pub(crate) fn trace_thread_startup(&mut self, op: &str, status: Option<u64>) {
        if self.thread_startup_trace_remaining == 0 {
            return;
        }
        self.thread_startup_trace_remaining -= 1;
        if let Some(status) = status {
            eprintln!("[wineglass:thread-startup] {op} status={status}");
        } else {
            eprintln!("[wineglass:thread-startup] {op} parked");
        }
    }

    pub fn dispatch(
        &mut self,
        name: &str,
        args: [u64; 8],
        call_site: u64,
        guest_pc: u64,
        sp: u64,
        memory: &mut GuestMemory,
    ) -> Option<StubOutcome> {
        self.dispatch_fp(name, args, [0; 8], call_site, guest_pc, sp, [0; 31], memory)
    }

    pub fn dispatch_fp(
        &mut self,
        name: &str,
        args: [u64; 8],
        fp: [u64; 8],
        call_site: u64,
        guest_pc: u64,
        sp: u64,
        all_regs: [u64; 31],
        memory: &mut GuestMemory,
    ) -> Option<StubOutcome> {
        self.log.record(name, args, call_site);
        let handler = Self::get_handler(&self.handlers, name)?;
        let stub_args = StubArgs {
            name,
            on_main_thread: self.on_main_thread,
            args,
            fp,
            call_site,
            guest_pc,
            sp,
            all_regs,
            addr_names: self.addr_names.clone(),
        };
        let mut outcome = handler.lock().unwrap()(&stub_args, memory, &mut self.stdout);
        self.guest_network_trace
            .observe(name, self.on_main_thread, &mut outcome);
        if self.thread_startup_trace_enabled() {
            let op = name.trim_start_matches('_');
            if op.starts_with("pthread_attr_") {
                if let StubOutcome::Return(status) = outcome {
                    self.trace_thread_startup(op, Some(status));
                }
            }
        }
        Some(outcome)
    }

    /// Set once before guest execution. New registries install an offline resolver.
    pub fn install_guest_addrinfo(
        &mut self,
        resolver: wineglass_host::net::bounded_dns::BoundedDns,
    ) {
        self.install_guest_addrinfo_with_observer(resolver, |_, _| {});
    }

    /// The observer receives only a named TCP endpoint with a nonzero port that
    /// was successfully published to the guest. The name is the exact input,
    /// not a claim about a canonical DNS name. This is not a connection gate.
    pub fn install_guest_addrinfo_with_observer(
        &mut self,
        resolver: wineglass_host::net::bounded_dns::BoundedDns,
        on_publish: impl Fn(&str, std::net::SocketAddr) + Send + Sync + 'static,
    ) {
        guest_addrinfo::install(
            self,
            move |name, port| resolver.resolve(name, port),
            on_publish,
        );
    }

    pub fn install_builtins(&mut self) {
        // Read once per registry; hot libc paths only branch on the captured flag.
        let verbose_runtime_trace =
            std::env::var_os("WINEGLASS_VERBOSE_RUNTIME_TRACE").is_some_and(|value| value == "1");
        self.data_words
            .insert("mach_task_self_".into(), MACH_TASK_SELF_PORT);
        process_usage::install(self);
        swift_singleton::install(self);
        swift_array::install(self);
        swift_stdlib::install(self);
        scanf::install(self);
        // The current runtime has one guest thread. Each registry gets its own continuation.
        let mut strtok_next = None::<u64>;
        self.register(
            "strtok",
            stub_handler(move |a, mem, _| {
                let input = if a.args[0] != 0 {
                    Some(a.args[0])
                } else {
                    strtok_next.take()
                };
                // A new string always replaces the previous sequence, including empty input.
                strtok_next = None;
                let Some(input) = input else {
                    return StubOutcome::Return(0);
                };
                let delim_ptr = a.args[1];
                if delim_ptr == 0 {
                    return StubOutcome::Return(0);
                }

                let result = (|| {
                    let read = |mem: &GuestMemory, base: u64, i: u64| {
                        let ptr = base.checked_add(i)?;
                        Some((ptr, mem.read_bytes(ptr, 1).ok()?[0]))
                    };
                    let mut delimiters = [false; 256];
                    let mut terminated = false;
                    for i in 0..4096 {
                        let (_, b) = read(mem, delim_ptr, i)?;
                        if b == 0 {
                            terminated = true;
                            break;
                        }
                        delimiters[usize::from(b)] = true;
                    }
                    if !terminated {
                        return None;
                    }

                    let mut start = None;
                    for i in 0..262_144 {
                        let (ptr, b) = read(mem, input, i)?;
                        if b == 0 {
                            return start;
                        }
                        if delimiters[usize::from(b)] {
                            if start.is_some() {
                                let next = ptr.checked_add(1)?;
                                mem.write_bytes(ptr, &[0]).ok()?;
                                strtok_next = Some(next);
                                return start;
                            }
                        } else if start.is_none() {
                            start = Some(ptr);
                        }
                    }
                    None
                })();
                StubOutcome::Return(result.unwrap_or(0))
            }),
        );

        // Darwin lconv in the C locale. The ten string fields have static
        // lifetime, and unspecified monetary values use CHAR_MAX.
        let mut locale = None;
        self.register(
            "localeconv",
            stub_handler(move |_, mem, _| {
                if locale.is_none() {
                    if let Some(base) = mem.allocate_scratch(112) {
                        let mut data = [0u8; 112];
                        for i in 0..10 {
                            let ptr = base + if i == 0 { 96 } else { 97 };
                            data[8 * i..8 * i + 8].copy_from_slice(&ptr.to_le_bytes());
                        }
                        data[80..94].fill(127);
                        data[96] = b'.';
                        if mem.write_bytes(base, &data).is_ok() {
                            locale = Some(base);
                        }
                    }
                }
                StubOutcome::Return(locale.unwrap_or(0))
            }),
        );
        fn search(key: u64, base: u64, count: u64, size: u64, cmp: u64) -> GuestCallback {
            let mid = count / 2;
            let item = base + mid * size;
            GuestCallback::new(cmp, [key, item, 0, 0, 0, 0, 0, 0], move |ret, _| {
                let order = ret.x[0] as i32;
                if order == 0 {
                    return GuestCallbackResult::Return(item);
                }
                let (next, remaining) = if order < 0 {
                    (base, mid)
                } else {
                    (item + size, count - mid - 1)
                };
                if remaining == 0 {
                    GuestCallbackResult::Return(0)
                } else {
                    GuestCallbackResult::Call(search(key, next, remaining, size, cmp))
                }
            })
        }
        self.register(
            "bsearch",
            stub_handler(|a, mem, _| {
                let [key, base, count, size, cmp, ..] = a.args;
                if count == 0
                    || size == 0
                    || !count.checked_mul(size).is_some_and(|len| {
                        base.checked_add(len).is_some() && mem.is_mapped(base, len)
                    })
                {
                    return StubOutcome::Return(0);
                }
                StubOutcome::GuestCallback(search(key, base, count, size, cmp))
            }),
        );
        self.register(
            "strlcpy",
            stub_handler(|a, mem, _| {
                let [dest, src, capacity, ..] = a.args;
                let mut len = 0u64;
                while let Some(byte) = src.checked_add(len).and_then(|p| mem.read_u8(p).ok()) {
                    if byte == 0 {
                        if capacity > 0 {
                            let Some(end) = dest.checked_add(len.min(capacity - 1)) else {
                                return StubOutcome::Return(0);
                            };
                            if mem.write_bytes(end, &[0]).is_err() {
                                return StubOutcome::Return(0);
                            }
                        }
                        return StubOutcome::Return(len);
                    }
                    if len < capacity.saturating_sub(1) {
                        let Some(ptr) = dest.checked_add(len) else {
                            return StubOutcome::Return(0);
                        };
                        if mem.write_bytes(ptr, &[byte]).is_err() {
                            return StubOutcome::Return(0);
                        }
                    }
                    len += 1;
                }
                StubOutcome::Return(0)
            }),
        );
        self.register("qsort", stub_handler(|_, _, _| StubOutcome::Sort));
        for name in ["setjmp", "longjmp"] {
            self.register(
                name,
                stub_handler(move |_, _, _| StubOutcome::JumpBuffer(name == "longjmp")),
            );
        }
        self.register(
            "_tlv_bootstrap",
            stub_handler(|_, _, _| StubOutcome::TlvBootstrap),
        );
        self.register(
            "_tlv_atexit",
            stub_handler(|_, _, _| StubOutcome::TlvAtExit),
        );
        self.register("__error", stub_handler(|_, _, _| StubOutcome::ErrnoAddress));
        self.register(
            "pthread_mutexattr_init",
            stub_handler(|a, mem, _| {
                StubOutcome::Return(if a.args[0] != 0 && mem.write_u32(a.args[0], 0).is_ok() {
                    0
                } else {
                    22
                })
            }),
        );
        self.register(
            "pthread_mutexattr_settype",
            stub_handler(|a, mem, _| {
                StubOutcome::Return(
                    if a.args[0] != 0
                        && a.args[1] <= 3
                        && mem.write_u32(a.args[0], a.args[1] as u32).is_ok()
                    {
                        0
                    } else {
                        22
                    },
                )
            }),
        );
        // Synchronization and lifecycle run on Machine, which owns both
        // the worker CPU contexts and shared guest memory.
        for name in [
            "dispatch_retain",
            "dispatch_release",
            "dispatch_semaphore_create",
            "$sSo21OS_dispatch_semaphoreC8DispatchE4waityyF",
            "$sSo21OS_dispatch_semaphoreC8DispatchE6signalSiyF",
            "dispatch_semaphore_signal",
            "dispatch_semaphore_wait",
            "semaphore_create",
            "semaphore_destroy",
            "semaphore_signal",
            "semaphore_wait",
            "usleep",
            "nanosleep",
            "pthread_create",
            "pthread_join",
            "pthread_detach",
            "pthread_self",
            "pthread_setcancelstate",
            "pthread_get_stackaddr_np",
            "pthread_get_stacksize_np",
            "pthread_threadid_np",
            "pthread_setname_np",
            "pthread_key_create",
            "pthread_key_delete",
            "pthread_getspecific",
            "pthread_setspecific",
            "pthread_cond_init",
            "pthread_cond_destroy",
            "pthread_cond_wait",
            "pthread_cond_signal",
            "pthread_cond_broadcast",
            "pthread_mutex_init",
            "pthread_mutex_destroy",
            "pthread_mutex_lock",
            "pthread_mutex_trylock",
            "pthread_mutex_unlock",
            "sched_yield",
            "mach_thread_self",
            "mach_port_deallocate",
            "objc_sync_enter",
            "objc_sync_exit",
            "os_unfair_lock_lock",
            "os_unfair_lock_trylock",
            "os_unfair_lock_unlock",
        ] {
            self.register(name, stub_handler(|_, _, _| StubOutcome::Pthread));
        }
        self.register(
            "pthread_equal",
            stub_handler(|a, _, _| StubOutcome::Return(u64::from(a.args[0] == a.args[1]))),
        );
        self.register(
            "pthread_mutexattr_destroy",
            stub_handler(|a, mem, _| {
                StubOutcome::Return(
                    if a.args[0] != 0 && mem.write_u32(a.args[0], u32::MAX).is_ok() {
                        0
                    } else {
                        22
                    },
                )
            }),
        );
        pthread_attrs::install(self);
        error_strings::install(self);
        clock_extras::install(self);
        guest_crc32::install(self);
        os_atomic::install(self);
        guest_deflate::install(self);
        guest_zlib::install(self);
        extra_strings::install(self);
        strto_int::install(self);
        // Per-process Park-Miller state for libc rand/srand.
        let seed = std::sync::Arc::new(std::sync::Mutex::new(1u32));
        let setter = seed.clone();
        self.register(
            "srand",
            stub_handler(move |a, _, _| {
                *setter.lock().unwrap() = a.args[0] as u32;
                StubOutcome::Return(0)
            }),
        );
        self.register(
            "rand",
            stub_handler(move |_, _, _| {
                let mut s = seed.lock().unwrap();
                let x = if *s == 0 { 123459876 } else { *s };
                *s = ((x as u64 * 16807) % 2147483647) as u32;
                StubOutcome::Return(*s as u64)
            }),
        );
        // write(fd, buf, len) — Darwin/BSD semantics, capture = guest stdout.
        self.register(
            "write",
            stub_handler(|a: &StubArgs, mem: &mut GuestMemory, out: &mut Vec<u8>| {
                let (fd, buf, len) = (a.args[0], a.args[1], a.args[2] as usize);
                let bytes = mem.read_bytes(buf, len).unwrap_or_default();
                if fd == 1 || fd == 2 {
                    out.extend_from_slice(&bytes);
                    eprintln!(
                        "[wineglass:stub] write(fd={fd}, len={len}) {:?} call_site=0x{:x}",
                        String::from_utf8_lossy(&bytes),
                        a.call_site
                    );
                }
                StubOutcome::Return(len as u64)
            }),
        );
        // dyld's lazy-binding resolver: Wineglass pre-binds lazy slots, so this
        // should never be called. If guest code reaches it anyway, log loudly.
        self.register(
            "dyld_stub_binder",
            stub_handler(|a: &StubArgs, _, _| {
                eprintln!("[wineglass:stub] dyld_stub_binder reached call_site=0x{:x} (lazy binds are pre-resolved by the loader)", a.call_site);
                StubOutcome::Return(0)
            }),
        );
        self.register(
            "exit",
            stub_handler(|a: &StubArgs, _, _| StubOutcome::Exit(a.args[0] as i64)),
        );
        self.register(
            "_exit",
            stub_handler(|a: &StubArgs, _, _| StubOutcome::Exit(a.args[0] as i64)),
        );
        self.register(
            "__exit",
            stub_handler(|a: &StubArgs, _, _| StubOutcome::Exit(a.args[0] as i64)),
        );
        self.register(
            "putchar",
            stub_handler(|a: &StubArgs, _, out: &mut Vec<u8>| {
                out.push(a.args[0] as u8);
                eprintln!(
                    "[wineglass:stub] putchar({:?}) call_site=0x{:x}",
                    a.args[0] as u8 as char, a.call_site
                );
                StubOutcome::Return(a.args[0])
            }),
        );
        self.register(
            "puts",
            stub_handler(|a: &StubArgs, mem: &mut GuestMemory, out: &mut Vec<u8>| {
                let s = mem.read_cstring(a.args[0], 8192).unwrap_or_default();
                out.extend_from_slice(s.as_bytes());
                out.push(b'\n');
                eprintln!("[wineglass:stub] puts({s:?}) call_site=0x{:x}", a.call_site);
                StubOutcome::Return(0)
            }),
        );
        self.register(
            "printf",
            stub_handler(|a: &StubArgs, mem: &mut GuestMemory, out: &mut Vec<u8>| {
                let fmt = mem.read_cstring(a.args[0], 8192).unwrap_or_default();
                let mut idx = 0usize; // variadic index: 0 -> first vararg
                let text = format_guest(&fmt, mem, &mut |m: &GuestMemory| {
                    let v = stack_variadic_arg(a, m, idx);
                    idx += 1;
                    v
                });
                out.extend_from_slice(text.as_bytes());
                eprintln!(
                    "[wineglass:stub] printf({text:?}) call_site=0x{:x}",
                    a.call_site
                );
                StubOutcome::Return(text.len() as u64)
            }),
        );
        for symbol in [
            "snprintf",
            "vsnprintf",
            "sprintf",
            "vsprintf",
            "__sprintf_chk",
        ] {
            self.register(
                symbol,
                stub_handler(
                    move |a: &StubArgs, mem: &mut GuestMemory, _out: &mut Vec<u8>| {
                        let (dst, cap, fmt_ptr) = if symbol == "__sprintf_chk" {
                            (a.args[0], a.args[2] as usize, a.args[3])
                        } else if matches!(symbol, "sprintf" | "vsprintf") {
                            (a.args[0], usize::MAX, a.args[1])
                        } else {
                            (a.args[0], a.args[1] as usize, a.args[2])
                        };
                        let fmt = mem.read_cstring(fmt_ptr, 8192).unwrap_or_default();
                        let mut idx = 0usize;
                        let text = format_guest(&fmt, mem, &mut |m: &GuestMemory| {
                            let v = if matches!(symbol, "vsnprintf" | "vsprintf") {
                                let list = a.args[if symbol == "vsprintf" { 2 } else { 3 }];
                                m.read_u64(list.wrapping_add(idx as u64 * 8)).unwrap_or(0)
                            } else {
                                stack_variadic_arg(a, m, idx)
                            };
                            idx += 1;
                            v
                        });
                        if cap > 0 && dst != 0 {
                            let n = text.len().min(cap - 1);
                            let mut bytes = text.as_bytes()[..n].to_vec();
                            bytes.push(0);
                            if mem.write_bytes(dst, &bytes).is_err() {
                                return StubOutcome::Return(u32::MAX as u64);
                            }
                        }
                        if verbose_runtime_trace {
                            eprintln!(
                                "[wineglass:stub] snprintf -> {text:?} call_site=0x{:x}",
                                a.call_site
                            );
                        }
                        StubOutcome::Return(text.len() as u64)
                    },
                ),
            );
        }
        // ---- string / memory stubs (phase 2) ----
        self.register(
            "strstr",
            stub_handler(|a, mem, _| {
                let bytes =
                    |p| guest_strlen(mem, p).and_then(|n| mem.read_bytes(p, n as usize).ok());
                let found = bytes(a.args[0])
                    .zip(bytes(a.args[1]))
                    .and_then(|(text, pattern)| {
                        if pattern.is_empty() {
                            Some(0)
                        } else {
                            text.windows(pattern.len()).position(|v| v == pattern)
                        }
                    });
                StubOutcome::Return(found.map_or(0, |i| a.args[0] + i as u64))
            }),
        );
        self.register(
            "strlen",
            stub_handler(|a: &StubArgs, mem: &mut GuestMemory, _o| {
                StubOutcome::Return(guest_strlen(mem, a.args[0]).unwrap_or(0))
            }),
        );
        self.register(
            "strcmp",
            stub_handler(|a: &StubArgs, mem: &mut GuestMemory, _o| {
                StubOutcome::Return(guest_strcmp(mem, a.args[0], a.args[1]) as u64)
            }),
        );
        self.register(
            "strncmp",
            stub_handler(|a: &StubArgs, mem: &mut GuestMemory, _o| {
                StubOutcome::Return(guest_strncmp(mem, a.args[0], a.args[1], a.args[2]) as u64)
            }),
        );
        self.register(
            "strcpy",
            stub_handler(|a: &StubArgs, mem: &mut GuestMemory, _o| {
                let dst = a.args[0];
                let mut cur = a.args[1];
                loop {
                    let b = mem.read_bytes(cur, 1).unwrap_or_else(|_| vec![0]);
                    let _ = mem.write_bytes(dst + (cur - a.args[1]), &b);
                    if b[0] == 0 {
                        break;
                    }
                    cur += 1;
                }
                StubOutcome::Return(dst)
            }),
        );
        self.register(
            "strncpy",
            stub_handler(|a: &StubArgs, mem: &mut GuestMemory, _o| {
                let (dst, src, n) = (a.args[0], a.args[1], a.args[2]);
                for i in 0..n {
                    let b = mem.read_bytes(src + i, 1).map(|v| v[0]).unwrap_or(0);
                    let _ = mem.write_bytes(dst + i, &[b]);
                    if b == 0 {
                        // pad remainder with zeros
                        if i + 1 < n {
                            let pad = vec![0u8; (n - i - 1) as usize];
                            let _ = mem.write_bytes(dst + i + 1, &pad);
                        }
                        break;
                    }
                }
                StubOutcome::Return(dst)
            }),
        );
        self.register(
            "strcat",
            stub_handler(|a: &StubArgs, mem: &mut GuestMemory, _o| {
                let dst = a.args[0];
                let dlen = guest_strlen(mem, dst).unwrap_or(0);
                let mut cur = a.args[1];
                loop {
                    let b = mem.read_bytes(cur, 1).unwrap_or_else(|_| vec![0]);
                    let _ = mem.write_bytes(dst + dlen + (cur - a.args[1]), &b);
                    if b[0] == 0 {
                        break;
                    }
                    cur += 1;
                }
                StubOutcome::Return(dst)
            }),
        );
        self.register(
            "memcpy",
            stub_handler(|a: &StubArgs, mem: &mut GuestMemory, _o| {
                let (dst, src, n) = (a.args[0], a.args[1], a.args[2] as usize);
                if n == 16_000 && (!mem.is_mapped(src,n as u64) || !mem.is_mapped(dst,n as u64)) && std::env::var_os("WINEGLASS_TRACE_COPY_SPANS").is_some() {
                    static REPORTS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
                    if REPORTS.fetch_add(1,std::sync::atomic::Ordering::Relaxed) < 128 {
                        eprintln!("[copy-spans] {} dst={dst:#x} src={src:#x} len={n} site={:#x} src_single={} dst_single={}",a.name,a.call_site,mem.is_mapped(src,n as u64),mem.is_mapped(dst,n as u64));
                    }
                }
                let _ = mem.move_bytes(dst, src, n);
                StubOutcome::Return(dst)
            }),
        );
        self.register(
            "memmove",
            stub_handler(|a: &StubArgs, mem: &mut GuestMemory, _o| {
                let (dst, src, n) = (a.args[0], a.args[1], a.args[2] as usize);
                if n == 16_000 && (!mem.is_mapped(src,n as u64) || !mem.is_mapped(dst,n as u64)) && std::env::var_os("WINEGLASS_TRACE_COPY_SPANS").is_some() {
                    static REPORTS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
                    if REPORTS.fetch_add(1,std::sync::atomic::Ordering::Relaxed) < 128 {
                        eprintln!("[copy-spans] {} dst={dst:#x} src={src:#x} len={n} site={:#x} src_single={} dst_single={}",a.name,a.call_site,mem.is_mapped(src,n as u64),mem.is_mapped(dst,n as u64));
                    }
                }
                let _ = mem.move_bytes(dst, src, n);
                StubOutcome::Return(dst)
            }),
        );
        let trace_fill_size = std::env::var("WINEGLASS_TRACE_BZERO_BYTES")
            .ok()
            .and_then(|s| s.parse::<u64>().ok())
            .filter(|n| *n > 0);
        let mut traced_crosses = 0u32;
        self.register(
                "bzero",
                stub_handler(move |a, mem, _| {
                    let [dst, n, ..] = a.args;
                    let result = mem.libc_fill(dst,n,&[0;16]);
                    if trace_fill_size==Some(n) && result.as_ref().map_or(true,|&spans|spans>1) && traced_crosses<64 {
                        traced_crosses+=1;
                        eprintln!("[wineglass:vm] bzero dst={dst:#x} bytes={n} covered_spans={:?} call_site={:#x}",result.ok(),a.call_site);
                    }
                    StubOutcome::Return(0)
                }),
            );
        self.register(
            "memset_pattern16",
            stub_handler(|a, mem, _| {
                let [dst, pattern, n, ..] = a.args;
                if let Ok(bytes) = mem.read_array::<16>(pattern) {
                    let _ = mem.libc_fill(dst, n, &bytes);
                }
                StubOutcome::Return(0)
            }),
        );
        self.register(
            "memset",
            stub_handler(|a: &StubArgs, mem: &mut GuestMemory, _o| {
                let (dst, c, n) = (a.args[0], a.args[1] as u8, a.args[2]);
                let _ = mem.libc_fill(dst, n, &[c; 16]);
                StubOutcome::Return(dst)
            }),
        );
        self.register(
            "memcmp",
            stub_handler(|a: &StubArgs, mem: &mut GuestMemory, _o| {
                match mem.compare_bytes(a.args[0], a.args[1], a.args[2]) {
                    Ok(value) => StubOutcome::Return(i64::from(value) as u64),
                    Err(_) => StubOutcome::ReturnWithErrno {
                        value: u64::MAX,
                        errno: 14,
                    },
                }
            }),
        );
        self.register(
            "memchr",
            stub_handler(|a: &StubArgs, mem: &mut GuestMemory, _o| {
                let (ptr, c, n) = (a.args[0], a.args[1] as u8, a.args[2] as usize);
                let data = mem.read_bytes(ptr, n).unwrap_or_default();
                match data.iter().position(|b| *b == c) {
                    Some(i) => StubOutcome::Return(ptr + i as u64),
                    None => StubOutcome::Return(0),
                }
            }),
        );
        self.register(
            "atoi",
            stub_handler(|a, mem, _| {
                let s = mem.read_cstring(a.args[0], 128).unwrap_or_default();
                let text = s.trim_start();
                let digits = text.strip_prefix(['-', '+']).unwrap_or(text);
                let val = digits
                    .bytes()
                    .take_while(u8::is_ascii_digit)
                    .fold(0u32, |n, b| {
                        n.wrapping_mul(10).wrapping_add((b - b'0') as u32)
                    });
                StubOutcome::Return(if text.starts_with('-') {
                    val.wrapping_neg()
                } else {
                    val
                } as u64)
            }),
        );
        for name in ["strtod", "strtof", "atof"] {
            self.register(
                name,
                stub_handler(move |a, mem, _| {
                    let s = mem.read_cstring(a.args[0], 4096).unwrap_or_default();
                    let text = s.trim_start_matches(|c: char| c.is_ascii_whitespace());
                    let (v, consumed) = (1..=text.len().min(256))
                        .rev()
                        .find_map(|n| {
                            let v = text.get(..n)?.parse::<f64>().ok()?;
                            Some((v, s.len() - text.len() + n))
                        })
                        .unwrap_or((0.0, 0));
                    if name != "atof" && a.args[1] != 0 {
                        let _ = mem.write_u64(a.args[1], a.args[0].wrapping_add(consumed as u64));
                    }
                    StubOutcome::ReturnFloat(if name == "strtof" {
                        u64::from((v as f32).to_bits())
                    } else {
                        v.to_bits()
                    })
                }),
            );
        }
        // Darwin's two-double homogenous aggregate returns in d0 and d1.
        self.register(
            "__sincos_stret",
            stub_handler(|a, _, _| {
                let (s, c) = f64::from_bits(a.fp[0]).sin_cos();
                StubOutcome::ReturnRect([s.to_bits(), c.to_bits(), 0, 0])
            }),
        );

        self.register(
            "__sincosf_stret",
            stub_handler(|a, _, _| {
                let (s, c) = f32::from_bits(a.fp[0] as u32).sin_cos();
                StubOutcome::ReturnRect([s.to_bits() as u64, c.to_bits() as u64, 0, 0])
            }),
        );
        self.register("__exp10f",stub_handler(|a,_,_|StubOutcome::ReturnFloat(10f32.powf(f32::from_bits(a.fp[0]as u32)).to_bits()as u64)));
        for name in ["__tolower", "__toupper", "tolower", "toupper"] {
            self.register(
                name,
                stub_handler(move |a, _, _| {
                    let c = a.args[0] as u32;
                    let output = if c > 127 {
                        c
                    } else if name.ends_with("lower") {
                        (c as u8).to_ascii_lowercase() as u32
                    } else {
                        (c as u8).to_ascii_uppercase() as u32
                    };
                    StubOutcome::Return(output as u64)
                }),
            );
        }
        // Darwin assigns FP and integer argument registers independently:
        // ldexp takes d0 (s0 for float) plus w0; frexp takes d0 plus x0.
        self.register(
            "ldexp",
            stub_handler(|a, _, _| {
                let x = f64::from_bits(a.fp[0]);
                // SAFETY: standard host C ABI with only scalar arguments.
                let y = if x.is_finite() && x != 0.0 {
                    unsafe { host_ldexp(x, a.args[0] as i32) }
                } else {
                    x
                };
                if x.is_finite() && x != 0.0 && (y.is_infinite() || y == 0.0) {
                    StubOutcome::ReturnFloatWithErrno {
                        bits: y.to_bits(),
                        errno: 34,
                    }
                } else {
                    StubOutcome::ReturnFloat(y.to_bits())
                }
            }),
        );
        self.register(
            "ldexpf",
            stub_handler(|a, _, _| {
                let x = f32::from_bits(a.fp[0] as u32);
                // SAFETY: standard host C ABI with only scalar arguments.
                let y = if x.is_finite() && x != 0.0 {
                    unsafe { host_ldexpf(x, a.args[0] as i32) }
                } else {
                    x
                };
                let bits = u64::from(y.to_bits());
                if x.is_finite() && x != 0.0 && (y.is_infinite() || y == 0.0) {
                    StubOutcome::ReturnFloatWithErrno { bits, errno: 34 }
                } else {
                    StubOutcome::ReturnFloat(bits)
                }
            }),
        );
        self.register(
            "modff",
            stub_handler(|a, mem, _| {
                // AArch64 passes the float in s0 and the output pointer in x0.
                let x = f32::from_bits(a.fp[0] as u32);
                let dst = a.args[0];
                if dst == 0
                    || !mem.is_mapped(dst, 4)
                    || mem.write_u32(dst, x.trunc().to_bits()).is_err()
                {
                    return StubOutcome::ReturnFloatWithErrno {
                        bits: u64::from(f32::NAN.to_bits()),
                        errno: 14,
                    };
                }
                let frac = if x.is_infinite() { 0.0 } else { x.fract() };
                StubOutcome::ReturnFloat(u64::from(frac.copysign(x).to_bits()))
            }),
        );
        self.register(
            "modf",
            stub_handler(|a, mem, _| {
                let x = f64::from_bits(a.fp[0]);
                let dst = a.args[0];
                if dst == 0 || mem.write_u64(dst, x.trunc().to_bits()).is_err() {
                    return StubOutcome::ReturnFloatWithErrno {
                        bits: f64::NAN.to_bits(),
                        errno: 14,
                    };
                }
                let frac = if x.is_infinite() { 0.0 } else { x.fract() };
                StubOutcome::ReturnFloat(frac.copysign(x).to_bits())
            }),
        );
        self.register(
            "frexp",
            stub_handler(|a, mem, _| {
                let dst = a.args[0];
                if dst == 0 || !mem.is_mapped(dst, 4) {
                    return StubOutcome::ReturnFloatWithErrno {
                        bits: f64::NAN.to_bits(),
                        errno: 14,
                    };
                }
                let x = f64::from_bits(a.fp[0]);
                let mut exponent = 0i32;
                // SAFETY: the C out pointer targets our own stack, never guest memory.
                let y = if x.is_finite() && x != 0.0 {
                    unsafe { host_frexp(x, &mut exponent) }
                } else {
                    x
                };
                if mem.write_u32(dst, exponent as u32).is_err() {
                    return StubOutcome::ReturnFloatWithErrno {
                        bits: f64::NAN.to_bits(),
                        errno: 14,
                    };
                }
                StubOutcome::ReturnFloat(y.to_bits())
            }),
        );
        // Darwin scalar math calls pass their values in s0/s1 or d0/d1.
        for symbol in [
            "sinf", "cosf", "acosf", "tanf", "tanhf", "log2f", "log2", "log10f", "logf", "powf",
            "fmodf", "sin", "cos", "pow", "log", "fmod", "exp", "exp2", "exp2f", "expf", "atan2f",
            "atanf", "asinhf", "asinf",
        ] {
            self.register(
                symbol,
                stub_handler(move |a, _, _| {
                    macro_rules! evaluate {
                        ($op:expr,$x:expr,$y:expr) => {
                            match $op {
                                "exp" => $x.exp(),
                                "exp2" => $x.exp2(),
                                "atan2" => $x.atan2($y),
                                "atan" => $x.atan(),
                                "asinh" => $x.asinh(),
                                "asin" => $x.asin(),
                                "sin" => $x.sin(),
                                "cos" => $x.cos(),
                                "acos" => $x.acos(),
                                "tan" => $x.tan(),
                                "tanh" => $x.tanh(),
                                "log" => $x.ln(),
                                "log10" => $x.log10(),
                                "log2" => $x.log2(),
                                "pow" => $x.powf($y),
                                "fmod" => $x % $y,
                                _ => unreachable!(),
                            }
                        };
                    }
                    let bits = if let Some(op) = symbol.strip_suffix('f') {
                        evaluate!(
                            op,
                            f32::from_bits(a.fp[0] as u32),
                            f32::from_bits(a.fp[1] as u32)
                        )
                        .to_bits() as u64
                    } else {
                        evaluate!(symbol, f64::from_bits(a.fp[0]), f64::from_bits(a.fp[1]))
                            .to_bits()
                    };
                    StubOutcome::ReturnFloat(bits)
                }),
            );
        }
        self.register(
            "fabs",
            stub_handler(|a: &StubArgs, _m, _o| {
                let v = f64::from_bits(a.fp[0]).abs();
                StubOutcome::ReturnFloat(v.to_bits())
            }),
        );
        self.register(
            "trunc",
            stub_handler(|a: &StubArgs, _m, _o| {
                let v = f64::from_bits(a.fp[0]).trunc();
                StubOutcome::ReturnFloat(v.to_bits())
            }),
        );
        // ---- Darwin os_log / stdio / dlopen / dyld stubs (hit by Xcode Debug launcher) ----
        self.register(
            "os_log_create",
            stub_handler(|a: &StubArgs, mem: &mut GuestMemory, _o| {
                let subsys = mem.read_cstring(a.args[0], 128).unwrap_or_default();
                let cat = mem.read_cstring(a.args[1], 128).unwrap_or_default();
                eprintln!("[wineglass:os_log] os_log_create({subsys:?}, {cat:?})");
                StubOutcome::Return(1)
            }),
        );
        self.register(
            "os_log_type_enabled",
            stub_handler(|_a: &StubArgs, _m, _o| StubOutcome::Return(0)),
        );
        self.register(
            "_os_log_impl",
            stub_handler(|_a: &StubArgs, _m, _o| StubOutcome::Return(0)),
        );
        self.register(
            "_os_log_error_impl",
            stub_handler(|_a: &StubArgs, _m, _o| StubOutcome::Return(0)),
        );
        self.register(
            "strchr",
            stub_handler(|a: &StubArgs, mem: &mut GuestMemory, _o| {
                let needle = a.args[1] as u8;
                let mut cur = a.args[0];
                for _ in 0..4096 {
                    let Ok(b) = mem.read_bytes(cur, 1) else {
                        break;
                    };
                    if b[0] == needle {
                        return StubOutcome::Return(cur);
                    }
                    if b[0] == 0 {
                        break;
                    }
                    cur += 1;
                }
                StubOutcome::Return(0)
            }),
        );
        self.register(
            "fwrite",
            stub_handler(|a: &StubArgs, mem: &mut GuestMemory, out: &mut Vec<u8>| {
                let (ptr, size, nmemb) = (a.args[0], a.args[1] as usize, a.args[2] as usize);
                let total = size.saturating_mul(nmemb).min(8192);
                if let Ok(bytes) = mem.read_bytes(ptr, total) {
                    out.extend_from_slice(&bytes);
                }
                StubOutcome::Return(nmemb as u64)
            }),
        );
        self.register(
            "freopen",
            stub_handler(|a: &StubArgs, _m, _o| StubOutcome::Return(a.args[2])),
        );
        self.register(
            "__stderrp",
            stub_handler(|_a: &StubArgs, _m, _o| StubOutcome::Return(0)),
        );
        calendar_time::install(self);
        self.register(
            "_dyld_image_count",
            stub_handler(|_a: &StubArgs, _m, _o| StubOutcome::Return(1)),
        );
        self.register(
            "_dyld_get_image_header",
            stub_handler(|_a: &StubArgs, _m, _o| StubOutcome::Return(0x1_0000_0000)),
        );
        self.register(
            "_dyld_get_image_name",
            stub_handler(|_a: &StubArgs, _m, _o| StubOutcome::Return(0)),
        );
        self.register(
            "_dyld_get_dlopen_image_header",
            stub_handler(|_a: &StubArgs, _m, _o| StubOutcome::Return(0)),
        );
        self.register(
            "getsectiondata",
            stub_handler(|_a: &StubArgs, _m, _o| StubOutcome::Return(0)),
        );
        // A virtual libc handle exposes only implemented guest functions.
        // Never consult the host dynamic linker or load arbitrary guest paths.
        const LIBC_HANDLE: u64 = 0x7f6f_ff00;
        const PROCESS_HANDLE: u64 = 0x7f6f_ff10;
        self.register(
            "dlopen",
            stub_handler(|a, mem, _| {
                if a.args[0] == 0 {
                    eprintln!("[wineglass:dlopen] virtual process symbol namespace");
                    return StubOutcome::Return(PROCESS_HANDLE);
                }
                let path = mem.read_cstring(a.args[0], 512).unwrap_or_default();
                if matches!(
                    path.as_str(),
                    "libc"
                        | "/libc"
                        | "libc.dylib"
                        | "/libc.dylib"
                        | "libc.so"
                        | "libSystem"
                        | "libSystem.B.dylib"
                        | "/usr/lib/libSystem.B.dylib"
                        | "/usr/lib/libc.dylib"
                ) {
                    eprintln!("[wineglass:dlopen] virtual system library {path:?}");
                    StubOutcome::Return(LIBC_HANDLE)
                } else {
                    eprintln!("[wineglass:dlopen] unloaded guest library {path:?}");
                    StubOutcome::Return(0)
                }
            }),
        );
        self.register(
            "dlclose",
            stub_handler(|a, _, _| {
                StubOutcome::Return(if matches!(a.args[0], LIBC_HANDLE | PROCESS_HANDLE) {
                    0
                } else {
                    u64::MAX
                })
            }),
        );
        self.register(
            "dlsym",
            stub_handler(|a, mem, _| {
                let sym = mem.read_cstring(a.args[1], 256).unwrap_or_default();
                let process_namespace =
                    a.args[0] == PROCESS_HANDLE || matches!(a.args[0] as i64, -1 | -2 | -3);
                if a.args[0] != LIBC_HANDLE && !process_namespace {
                    return StubOutcome::Return(0);
                }
                // UIKit/Unity load Metal's real emulated function via the process
                // namespace. Only the explicit export is allowed; dispatch still
                // requires a registered handler and never loads native libraries.
                if process_namespace && sym == "MTLCreateSystemDefaultDevice" {
                    return StubOutcome::ResolveGuestSymbol(sym);
                }
                let allowed = matches!(
                    sym.as_str(),
                    "getpid"
                        | "getuid"
                        | "geteuid"
                        | "getgid"
                        | "getegid"
                        | "getppid"
                        | "uname"
                        | "getenv"
                        | "sysconf"
                        | "getpagesize"
                        | "getdomainname"
                        | "gethostname"
                        | "open"
                        | "close"
                        | "read"
                        | "write"
                        | "lseek"
                        | "pread"
                        | "pwrite"
                        | "stat"
                        | "lstat"
                        | "fstat"
                        | "access"
                        | "mkdir"
                        | "rmdir"
                        | "unlink"
                        | "remove"
                        | "rename"
                        | "chmod"
                        | "fchmod"
                        | "fcntl"
                        | "flock"
                        | "fsync"
                        | "ftruncate"
                        | "truncate"
                        | "opendir"
                        | "readdir"
                        | "closedir"
                        | "realpath"
                        | "getcwd"
                        | "chdir"
                        | "readlink"
                        | "symlink"
                        | "link"
                        | "malloc"
                        | "calloc"
                        | "realloc"
                        | "free"
                        | "memcpy"
                        | "memmove"
                        | "memset"
                        | "memcmp"
                        | "strlen"
                        | "strerror"
                        | "fopen"
                        | "fclose"
                        | "fread"
                        | "fwrite"
                        | "fseek"
                        | "ftell"
                        | "fflush"
                        | "__error"
                        | "ioctl"
                        | "poll"
                        | "select"
                        | "socket"
                        | "connect"
                        | "shutdown"
                        | "send"
                        | "recv"
                        | "getsockopt"
                        | "setsockopt"
                        | "getaddrinfo"
                        | "freeaddrinfo"
                        | "mmap"
                        | "munmap"
                        | "mprotect"
                        | "msync"
                        | "gettimeofday"
                        | "clock_gettime"
                        | "nanosleep"
                        | "sleep"
                        | "usleep"
                        | "pthread_self"
                        | "pthread_setname_np"
                        | "pthread_create"
                        | "pthread_join"
                        | "pthread_detach"
                        | "pthread_mutex_lock"
                        | "pthread_mutex_unlock"
                        | "pthread_mutex_init"
                        | "pthread_mutex_destroy"
                        | "sched_yield"
                );
                if allowed {
                    StubOutcome::ResolveGuestSymbol(sym)
                } else {
                    eprintln!("[wineglass:dlsym] unavailable {sym:?}");
                    StubOutcome::Return(0)
                }
            }),
        );
        // Isolated guest identity; never reveal host account or process identifiers.
        for (name, value) in [
            ("getdomainname", b"\0".as_slice()),
            ("gethostname", b"wineglass-guest\0".as_slice()),
        ] {
            self.register(
                name,
                stub_handler(move |a, mem, _| {
                    let len = a.args[1];
                    if len < value.len() as u64 {
                        return StubOutcome::ReturnWithErrno {
                            value: u64::MAX,
                            errno: 63,
                        };
                    }
                    if mem.write_bytes(a.args[0], value).is_err() {
                        return StubOutcome::ReturnWithErrno {
                            value: u64::MAX,
                            errno: 14,
                        };
                    }
                    StubOutcome::Return(0)
                }),
            );
        }
        self.register("getpid", stub_handler(|_, _, _| StubOutcome::Return(1)));
        self.register("getppid", stub_handler(|_, _, _| StubOutcome::Return(0)));
        for name in ["getuid", "geteuid", "getgid", "getegid"] {
            self.register(name, stub_handler(|_, _, _| StubOutcome::Return(501)));
        }
        self.register(
            "dlerror",
            stub_handler(|_a: &StubArgs, _m, _o| StubOutcome::Return(0)),
        );
        self.register(
            "getpagesize",
            stub_handler(|_, _, _| StubOutcome::Return(4096)),
        );
        self.register(
            "sysconf",
            stub_handler(|a, _, _| match a.args[0] as u32 {
                29 => StubOutcome::Return(4096),
                57 | 58 => StubOutcome::Return(1),
                _ => StubOutcome::ReturnWithErrno {
                    value: u64::MAX,
                    errno: 22,
                },
            }),
        );
        // MAP_ANON mappings use zero-filled guest pages only. Track ownership
        // separately so munmap can never revoke other runtime scratch buffers.
        let mappings = std::sync::Arc::new(std::sync::Mutex::new(
            std::collections::BTreeMap::<u64, u64>::new(), // private mmap base -> exclusive end
        ));
        let allocated = mappings.clone();
        let mut mmap_failures = 0u64;
        self.register("mmap",stub_handler(move|a,mem,_|{
            let [_,len,_,flags,_,offset,..]=a.args;
            if flags&0x1010!=0x1000 || len==0 || offset!=0 {
                return StubOutcome::ReturnWithErrno{value:u64::MAX,errno:22};
            }
            if let Some(base)=mem.allocate_mmap(len){
                allocated.lock().unwrap().insert(base, mem.scratch_end(base).expect("new mapping"));
                StubOutcome::Return(base)
            } else {
                mmap_failures = mmap_failures.saturating_add(1);
                if mmap_failures <= 4 || mmap_failures.is_power_of_two() {
                    let mmap_reserved=mem.mmap_reserved_bytes();
                    eprintln!("[wineglass:vm] mmap ENOMEM bytes={len} mmap_reserved={mmap_reserved} runtime_scratch_reserved={} call_site={:#x}",
                        mem.scratch_reserved_bytes().saturating_sub(mmap_reserved), a.call_site);
                }
                StubOutcome::ReturnWithErrno { value: u64::MAX, errno: 12 }
            }
        }));
        self.register(
            "munmap",
            stub_handler(move |a, mem, _| {
                use crate::memory::PAGE_SIZE;
                let [base, len, ..] = a.args;
                let invalid = StubOutcome::ReturnWithErrno {
                    value: u64::MAX,
                    errno: 22,
                };
                if base % PAGE_SIZE != 0 || len == 0 {
                    return invalid;
                }
                let Some(end) = len
                    .checked_add(PAGE_SIZE - 1)
                    .and_then(|n| base.checked_add(n & !(PAGE_SIZE - 1)))
                else {
                    return invalid;
                };
                let mut active = mappings.lock().unwrap();
                let mut cursor = base;
                let mut cuts = Vec::new();
                // Preflight everything. A request crossing a stack, Metal buffer,
                // hole or unrelated scratch allocation must not partially succeed.
                while cursor < end {
                    let Some((&owner, &owner_end)) = active.range(..=cursor).next_back() else {
                        return invalid;
                    };
                    if cursor >= owner_end || mem.scratch_end(owner) != Some(owner_end) {
                        return invalid;
                    }
                    let cut_end = end.min(owner_end);
                    cuts.push((owner, owner_end, cursor, cut_end));
                    cursor = cut_end;
                }
                for (owner, owner_end, lo, hi) in cuts {
                    mem.release_scratch_pages(owner, lo, hi);
                    active.remove(&owner);
                    if owner < lo {
                        active.insert(owner, lo);
                    }
                    if hi < owner_end {
                        active.insert(hi, owner_end);
                    }
                }
                StubOutcome::Return(0)
            }),
        );
        // ---- heap stubs (shared bump + free-list allocator) ----
        let heap = std::sync::Arc::new(std::sync::Mutex::new(HeapState::new()));
        let trace_allocations = std::env::var_os("WINEGLASS_ALLOCATIONS").is_some();
        let sizes = heap.clone();
        self.register(
            "malloc_size",
            stub_handler(move |a, _, _| {
                let heap = sizes.lock().unwrap();
                StubOutcome::Return(heap.live.get(&a.args[0]).copied().unwrap_or(0))
            }),
        );
        let aligned = heap.clone();
        let mut align_failures = 0u64;
        self.register("posix_memalign",stub_handler(move|a,mem,_|{
            let [out,align,size,..]=a.args;
            if !align.is_power_of_two() || align<8 || !mem.is_mapped(out,8){return StubOutcome::Return(22);}
            let mut heap=aligned.lock().unwrap();
            let ptr=heap.alloc_aligned(size,align);
            if ptr == 0 {
                align_failures = align_failures.saturating_add(1);
                if align_failures <= 4 || align_failures.is_power_of_two() {
                    eprintln!("[wineglass:vm] posix_memalign ENOMEM bytes={size} alignment={align} call_site={:#x}", a.call_site);
                }
                if align_failures == 1 {
                    let frames = vm_failure_frames(mem, a.sp, a.all_regs[29]);
                    let tail = HEAP_BASE + HEAP_SIZE - 0x3000 - heap.bump;
                    let free = heap.freed.total_size() + tail;
                    eprintln!("[wineglass:vm] heap free={free} largest={} live_blocks={}", heap.free_upper_bound.max(tail), heap.live.len());
                    eprintln!("[wineglass:vm] first ENOMEM guest_sp={:#x} (frame,return_pc)={frames:x?}", a.sp);
                }
                return StubOutcome::Return(12);
            }
            if mem.write_u64(out,ptr).is_err(){heap.free(ptr);return StubOutcome::Return(22);}
            StubOutcome::Return(0)
        }));
        // Swift's slow-path allocator takes a byte count and an alignment
        // mask (alignment minus one). The all-ones mask requests default alignment.
        {
            let h = heap.clone();
            self.register(
                "swift_slowAlloc",
                stub_handler(move |a, _, _| {
                    let size = a.args[0];
                    let mask = a.args[1];
                    let alignment = if mask == u64::MAX { 16 } else { mask + 1 };
                    if !alignment.is_power_of_two() || size > HEAP_SIZE || alignment > HEAP_SIZE {
                        return StubOutcome::Exit(134);
                    };
                    let ptr = h.lock().unwrap().alloc_aligned(size, alignment.max(16));
                    if ptr == 0 {
                        eprintln!("[Swift] guest allocation failed size={size} align={alignment}");
                        StubOutcome::Exit(134)
                    } else {
                        StubOutcome::Return(ptr)
                    }
                }),
            );
            let h = heap.clone();
            self.register(
                "swift_slowDealloc",
                stub_handler(move |a, _, _| {
                    h.lock().unwrap().free(a.args[0]);
                    StubOutcome::Return(0)
                }),
            );
        }
        strdup::install(self, heap.clone());
        libcxx::install(self, heap.clone());
        libcxx_threads::install(self, heap.clone());
        for symbol in ["_ZnwmSt11align_val_t", "_ZnamSt11align_val_t"] {
            let h = heap.clone();
            self.register(
                symbol,
                stub_handler(move |a, _, _| {
                    let [size, alignment, ..] = a.args;
                    if !alignment.is_power_of_two() {
                        return StubOutcome::Return(0);
                    }
                    StubOutcome::Return(h.lock().unwrap().alloc_aligned(size, alignment))
                }),
            );
        }
        for symbol in ["malloc", "_Znwm", "_Znam"] {
            let h = heap.clone();
            self.register(
                symbol,
                stub_handler(move |a: &StubArgs, _m, _o| {
                    let mut g = h.lock().unwrap();
                    let p = g.alloc(a.args[0]);
                    if trace_allocations || (p == 0) {
                        eprintln!(
                            "[wineglass:stub] malloc({}) -> 0x{p:x} call_site=0x{:x}",
                            a.args[0], a.call_site
                        );
                    }
                    StubOutcome::Return(p)
                }),
            );
        }
        {
            let h = heap.clone();
            self.register(
                "calloc",
                stub_handler(move |a: &StubArgs, mem: &mut GuestMemory, _o| {
                    let total = a.args[0].saturating_mul(a.args[1]);
                    let mut g = h.lock().unwrap();
                    let p = g.alloc(total);
                    drop(g);
                    if p != 0 {
                        let _ = mem.write_bytes(p, &vec![0u8; total as usize]);
                    }
                    if trace_allocations || (p == 0) {
                        eprintln!(
                            "[wineglass:stub] calloc({}, {}) -> 0x{p:x} call_site=0x{:x}",
                            a.args[0], a.args[1], a.call_site
                        );
                    }
                    StubOutcome::Return(p)
                }),
            );
        }
        {
            let h = heap.clone();
            self.register("realloc", stub_handler(move |a: &StubArgs, mem: &mut GuestMemory, _o| {
                let (ptr, new_size) = (a.args[0], a.args[1]);
                let old_size = {
                    let g = h.lock().unwrap();
                    g.live.get(&ptr).copied().unwrap_or(0)
                };
                if ptr == 0 {
                    let mut g = h.lock().unwrap();
                    return StubOutcome::Return(g.alloc(new_size));
                }
                if new_size == 0 {
                    let mut g = h.lock().unwrap();
                    g.free(ptr);
                    return StubOutcome::Return(0);
                }
                let new_ptr = {
                    let mut g = h.lock().unwrap();
                    g.alloc(new_size)
                };
                if new_ptr != 0 && old_size > 0 {
                    let n = old_size.min(new_size) as usize;
                    if let Ok(data) = mem.read_bytes(ptr, n) {
                        let _ = mem.write_bytes(new_ptr, &data);
                    }
                }
                let mut g = h.lock().unwrap();
                g.free(ptr);
                if new_ptr == 0 || verbose_runtime_trace || trace_allocations {
                    eprintln!("[wineglass:stub] realloc(0x{ptr:x}, {new_size}) -> 0x{new_ptr:x} call_site=0x{:x}", a.call_site);
                }
                StubOutcome::Return(new_ptr)
            }));
        }
        for symbol in [
            "free",
            "_ZdlPv",
            "_ZdaPv",
            "_ZdlPvm",
            "_ZdaPvm",
            "_ZdlPvSt11align_val_t",
            "_ZdaPvSt11align_val_t",
            "_ZdlPvmSt11align_val_t",
            "_ZdaPvmSt11align_val_t",
        ] {
            let h = heap.clone();
            self.register(
                symbol,
                stub_handler(move |a: &StubArgs, _m, _o| {
                    if a.args[0] != 0 {
                        let mut g = h.lock().unwrap();
                        g.free(a.args[0]);
                    }
                    StubOutcome::Return(0)
                }),
            );
        }
        self.register(
            "abort",
            stub_handler(|a: &StubArgs, mem, _| {
                crate::crash_summary::event(
                    crate::crash_summary::Event::Abort,
                    a.on_main_thread,
                    a.call_site,
                    a.sp,
                    a.all_regs[29],
                    |p| mem.read_u64(p).ok(),
                    |p, n| mem.is_mapped(p, n),
                );
                if std::env::var_os("WINEGLASS_TRACE_THREAD_STARTUP").is_some() {
                    let mut frame = a.all_regs[29];
                    let mut stack = Vec::new();
                    for _ in 0..14 {
                        let Ok(pc) = mem.read_u64(frame.wrapping_add(8)) else {
                            break;
                        };
                        stack.push(pc);
                        let Ok(next) = mem.read_u64(frame) else { break };
                        frame = next;
                    }
                    eprintln!("[wineglass:abort] guest stack={stack:x?}");
                }
                eprintln!("[wineglass:stub] abort() call_site=0x{:x}", a.call_site);
                StubOutcome::Exit(134)
            }),
        );
        // Match Foundation's virtual paths without exposing the host environment.
        let mut environment = std::collections::BTreeMap::new();
        self.register(
            "getenv",
            stub_handler(move |a, mem, _| {
                let name = mem.read_cstring(a.args[0], 256).unwrap_or_default();
                let value: &[u8] = match name.as_str() {
                    "HOME" => b"/home\0",
                    "TMPDIR" => b"/home/tmp/\0",
                    _ => return StubOutcome::Return(0),
                };
                if let Some(&ptr) = environment.get(&name) {
                    return StubOutcome::Return(ptr);
                }
                let Some(ptr) = mem.allocate_scratch(value.len() as u64) else {
                    return StubOutcome::Return(0);
                };
                if mem.write_bytes(ptr, value).is_err() {
                    mem.release_scratch(ptr);
                    return StubOutcome::Return(0);
                }
                environment.insert(name, ptr);
                StubOutcome::Return(ptr)
            }),
        );
        // ---- Real host time (no fixed epoch!) ----
        self.register(
            "time",
            stub_handler(|a: &StubArgs, mem: &mut GuestMemory, _o| {
                let secs = wineglass_host::unix_time().secs as u64;
                if a.args[0] != 0 {
                    let _ = mem.write_u64(a.args[0], secs);
                }
                StubOutcome::Return(secs)
            }),
        );
        self.register(
            "clock",
            stub_handler(|_, _, _| {
                // Darwin CLOCKS_PER_SEC = 1_000_000 (microseconds)
                let us = wineglass_host::monotonic_nanos() / 1_000;
                StubOutcome::Return(us)
            }),
        );
        self.register(
            "ftime",
            stub_handler(|a, mem, _| {
                let t = wineglass_host::unix_time();
                let minutes_west = (-wineglass_host::local_time().utc_offset_secs / 60) as i16;
                // Darwin ARM64 timeb: time_t, unsigned short, short, short,
                // followed by two padding bytes that are not written.
                let mut record = [0; 14];
                record[..8].copy_from_slice(&t.secs.to_le_bytes());
                record[8..10].copy_from_slice(&((t.nanos / 1_000_000) as u16).to_le_bytes());
                record[10..12].copy_from_slice(&minutes_west.to_le_bytes());
                StubOutcome::Return(
                    if a.args[0] != 0 && mem.write_bytes(a.args[0], &record).is_ok() {
                        0
                    } else {
                        u64::MAX
                    },
                )
            }),
        );
        self.register(
            "gettimeofday",
            stub_handler(|a: &StubArgs, mem: &mut GuestMemory, _o| {
                let tv = a.args[0];
                let t = wineglass_host::unix_time();
                if tv != 0 {
                    let _ = mem.write_u64(tv, t.secs as u64);
                    let _ = mem.write_u64(tv + 8, (t.nanos / 1_000) as u64);
                }
                let tz = a.args[1];
                if tz != 0 {
                    let lt = wineglass_host::local_time();
                    let _ = mem.write_u32(tz, (-lt.utc_offset_secs / 60) as u32);
                    let _ = mem.write_u32(tz + 4, 0);
                }
                StubOutcome::Return(0)
            }),
        );
        self.register(
            "clock_gettime_nsec_np",
            stub_handler(|a, _, _| {
                StubOutcome::Return(if a.args[0] == 0 {
                    let t = wineglass_host::unix_time();
                    (t.secs as u64) * 1_000_000_000 + t.nanos as u64
                } else {
                    wineglass_host::monotonic_nanos()
                })
            }),
        );
        self.register(
            "clock_gettime",
            stub_handler(|a: &StubArgs, mem: &mut GuestMemory, _o| {
                let clk_id = a.args[0];
                let tp = a.args[1];
                if tp == 0 {
                    return StubOutcome::Return(u64::MAX);
                }
                // Darwin: CLOCK_REALTIME = 0, CLOCK_MONOTONIC = 6
                let (secs, nanos) = if clk_id == 6 || clk_id == 4 {
                    let ns = wineglass_host::monotonic_nanos();
                    (ns / 1_000_000_000, (ns % 1_000_000_000) as u64)
                } else {
                    let t = wineglass_host::unix_time();
                    (t.secs as u64, t.nanos as u64)
                };
                let _ = mem.write_u64(tp, secs);
                let _ = mem.write_u64(tp + 8, nanos);
                StubOutcome::Return(0)
            }),
        );
        self.register(
            "mach_absolute_time",
            stub_handler(|_, _, _| StubOutcome::Return(wineglass_host::monotonic_nanos())),
        );
        self.register(
            "mach_timebase_info",
            stub_handler(|a: &StubArgs, mem: &mut GuestMemory, _o| {
                if a.args[0] != 0 {
                    let _ = mem.write_u32(a.args[0], 1); // numer = 1
                    let _ = mem.write_u32(a.args[0] + 4, 1); // denom = 1 (nanoseconds)
                }
                StubOutcome::Return(0)
            }),
        );
        // ---- Mediated BSD socket stubs (default-deny local/private) ----
        let sockets = std::sync::Arc::new(std::sync::Mutex::new(wineglass_host::SocketTable::new(
            wineglass_host::NetworkPolicy::default(),
        )));
        {
            let st = sockets.clone();
            self.register(
                "socket",
                stub_handler(move |_a: &StubArgs, _m, _o| {
                    let fd = st.lock().unwrap().socket();
                    StubOutcome::Return(fd as u64)
                }),
            );
        }
        {
            let st = sockets.clone();
            self.register(
                "connect",
                stub_handler(move |a: &StubArgs, mem: &mut GuestMemory, _o| {
                    let fd = a.args[0] as i32;
                    let sa = a.args[1];
                    let Ok(bytes) = mem.read_bytes(sa, 16) else {
                        return StubOutcome::Return(u64::MAX);
                    };
                    // Darwin sockaddr_in: len(u8), family(u8), port(u16 BE), addr(4 bytes)
                    if bytes[1] != 2 {
                        return StubOutcome::Return(u64::MAX);
                    }
                    let port = u16::from_be_bytes([bytes[2], bytes[3]]);
                    let host = format!("{}.{}.{}.{}", bytes[4], bytes[5], bytes[6], bytes[7]);
                    match st.lock().unwrap().connect_host(fd, &host, port) {
                        Ok(()) => StubOutcome::Return(0),
                        Err(e) => {
                            eprintln!("[wineglass:net] connect({host}:{port}) denied/failed: {e}");
                            StubOutcome::Return(u64::MAX)
                        }
                    }
                }),
            );
        }
        {
            let st = sockets.clone();
            self.register(
                "send",
                stub_handler(move |a: &StubArgs, mem: &mut GuestMemory, _o| {
                    let (fd, buf, len) = (a.args[0] as i32, a.args[1], a.args[2] as usize);
                    let Ok(data) = mem.read_bytes(buf, len) else {
                        return StubOutcome::Return(u64::MAX);
                    };
                    match st.lock().unwrap().send(fd, &data) {
                        Ok(n) => StubOutcome::Return(n as u64),
                        Err(_) => StubOutcome::Return(u64::MAX),
                    }
                }),
            );
        }
        {
            let st = sockets.clone();
            self.register(
                "recv",
                stub_handler(move |a: &StubArgs, mem: &mut GuestMemory, _o| {
                    let (fd, buf_ptr, len) = (a.args[0] as i32, a.args[1], a.args[2] as usize);
                    let mut tmp = vec![0u8; len.min(65536)];
                    match st.lock().unwrap().recv(fd, &mut tmp) {
                        Ok(n) => {
                            let _ = mem.write_bytes(buf_ptr, &tmp[..n]);
                            StubOutcome::Return(n as u64)
                        }
                        Err(_) => StubOutcome::Return(u64::MAX),
                    }
                }),
            );
        }
        {
            let st = sockets;
            self.register(
                "close",
                stub_handler(move |a: &StubArgs, _m, _o| {
                    let fd = a.args[0] as i32;
                    StubOutcome::Return(st.lock().unwrap().close(fd) as i64 as u64)
                }),
            );
        }
        self.register("setsockopt", stub_handler(|_, _, _| StubOutcome::Return(0)));
        self.register("getsockopt", stub_handler(|_, _, _| StubOutcome::Return(0)));
        self.register(
            "inet_pton",
            stub_handler(|a, mem, _| {
                let af = a.args[0] as i32;
                if !matches!(af, 2 | 30) {
                    return StubOutcome::ReturnWithErrno {
                        value: u64::MAX,
                        errno: 47,
                    }; // EAFNOSUPPORT
                }
                // Numeric address literals only; never perform DNS or host networking.
                let Ok(text) = mem.read_cstring(a.args[1], 46) else {
                    return StubOutcome::ReturnWithErrno {
                        value: u64::MAX,
                        errno: 14,
                    }; // EFAULT
                };
                let bytes = if af == 2 {
                    text.parse::<std::net::Ipv4Addr>()
                        .ok()
                        .map(|addr| addr.octets().to_vec())
                } else {
                    text.parse::<std::net::Ipv6Addr>()
                        .ok()
                        .map(|addr| addr.octets().to_vec())
                };
                let Some(bytes) = bytes else {
                    return StubOutcome::Return(0);
                };
                if mem.write_bytes(a.args[2], &bytes).is_err() {
                    return StubOutcome::ReturnWithErrno {
                        value: u64::MAX,
                        errno: 14,
                    };
                }
                StubOutcome::Return(1)
            }),
        );
        self.install_guest_addrinfo(wineglass_host::net::bounded_dns::BoundedDns::offline());
    }
}

/// Diagnostic only: a normal Darwin ARM64 frame record is a 16-byte aligned
/// pair of saved FP and LR. Leaf or optimized frames can be absent, so this is
/// a bounded hint and must never affect guest behavior.
fn vm_failure_frames(mem: &GuestMemory, sp: u64, mut fp: u64) -> Vec<(u64, u64)> {
    let mut frames = Vec::new();
    if sp == 0 {
        return frames;
    }
    for _ in 0..12 {
        let Some(len) = fp.checked_sub(sp).and_then(|n| n.checked_add(16)) else {
            break;
        };
        if fp % 16 != 0 || len > 16 * 1024 * 1024 || !mem.is_mapped(sp, len) {
            break;
        }
        let (Ok(next), Ok(pc)) = (mem.read_u64(fp), mem.read_u64(fp + 8)) else {
            break;
        };
        if pc == 0 || pc % 4 != 0 || !mem.is_mapped(pc, 4) {
            break;
        }
        frames.push((fp, pc));
        if next <= fp {
            break;
        }
        fp = next;
    }
    frames
}

#[cfg(test)]
#[test]
fn vm_failure_frames_stop_at_invalid_and_cyclic_records() {
    let mut m = GuestMemory::new();
    m.map_region(0x1000, 0x1000);
    m.map_region(0x5000, 0x1000);
    m.write_u64(0x5010, 0x5040).unwrap();
    m.write_u64(0x5018, 0x1104).unwrap();
    m.write_u64(0x5040, 0x5010).unwrap();
    m.write_u64(0x5048, 0x1208).unwrap();
    assert_eq!(
        vm_failure_frames(&m, 0x5000, 0x5010),
        [(0x5010, 0x1104), (0x5040, 0x1208)]
    );
    m.write_u64(0x5048, 0xffff_fff0).unwrap();
    assert_eq!(vm_failure_frames(&m, 0x5000, 0x5010), [(0x5010, 0x1104)]);
    assert!(vm_failure_frames(&m, 0x5020, 0x5010).is_empty());
    assert!(vm_failure_frames(&m, 0x5000, 0x5018).is_empty());
    assert!(vm_failure_frames(&m, 0, u64::MAX).is_empty());
    for i in 0..16 {
        let fp = 0x5100 + i * 16;
        m.write_u64(fp, fp + 16).unwrap();
        m.write_u64(fp + 8, 0x1104).unwrap();
    }
    assert_eq!(vm_failure_frames(&m, 0x5000, 0x5100).len(), 12);
}

/// Guest heap region (mapped by the loader; handlers only hand out pointers).
pub const HEAP_BASE: u64 = 0x3000_0000;
pub const HEAP_SIZE: u64 = 0x3000_0000; // 768 MiB, ending at scratch start 0x6000_0000

pub struct HeapState {
    bump: u64,
    freed: heap_free::FreeList,
    // May be stale above the true maximum; never lower. Tighten after a miss.
    free_upper_bound: u64,
    reclaim_dirty: bool,
    #[cfg(test)]
    free_probes: u64,
    live: std::collections::HashMap<u64, u64>,
}
impl HeapState {
    pub fn new() -> Self {
        Self {
            // Keep general allocations clear of framework metadata and objects.
            bump: HEAP_BASE + 0x10_0000,
            freed: heap_free::FreeList::new(),
            free_upper_bound: 0,
            reclaim_dirty: false,
            #[cfg(test)]
            free_probes: 0,
            live: std::collections::HashMap::new(),
        }
    }
    fn round16(n: u64) -> u64 {
        ((n.max(1)) + 15) & !15u64
    }
    fn push_free(&mut self, ptr: u64, size: u64) {
        self.reclaim_dirty = true;
        self.free_upper_bound = self.free_upper_bound.max(size);
        self.freed.push_back((ptr, size));
    }

    fn first_fit(&mut self, want: u64) -> Option<usize> {
        if self.free_upper_bound < want {
            return None;
        }
        match &self.freed {
            heap_free::FreeList::Large(index) => {
                self.free_upper_bound = index.max();
                index.first_fit(want)
            }
            heap_free::FreeList::Small(queue) => {
                let mut largest = 0;
                #[cfg(test)]
                let probes = &mut self.free_probes;
                let pos = queue.iter().position(|&(_, size)| {
                    #[cfg(test)]
                    {
                        *probes += 1;
                    }
                    largest = largest.max(size);
                    size >= want
                });
                if pos.is_none() {
                    self.free_upper_bound = largest;
                }
                pos
            }
        }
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
        // Immediately after reclaim the list is sorted, merged and contains
        // no free tail. Without a list mutation, monotonically increasing bump
        // cannot create a new free tail, so repeat reclamation is a no-op.
        if !self.reclaim_dirty {
            return;
        }
        self.free_upper_bound = self.freed.reclaim(&mut self.bump);
        self.reclaim_dirty = false;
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
            self.reclaim_dirty = true;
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
impl Default for HeapState {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
#[test]
fn heap_first_fit_keeps_free_order_and_skips_repeated_impossible_scans() {
    let mut heap = HeapState::new();
    let first = heap.alloc(16);
    let largest = heap.alloc(128);
    let second = heap.alloc(16);
    let third = heap.alloc(16);
    for ptr in [first, largest, second, third] {
        heap.free(ptr);
    }
    assert_eq!(heap.alloc(128), largest);
    assert_eq!(heap.free_probes, 2);

    // Stale 128-byte bound permits one scan, then shrinks to 16.
    let before = heap.free_probes;
    assert_ne!(heap.alloc(64), 0);
    assert_eq!(heap.free_probes - before, 3);
    let before = heap.free_probes;
    for _ in 0..50 {
        assert_ne!(heap.alloc(64), 0);
    }
    assert_eq!(heap.free_probes, before);

    // Interior removals never change the first-fit order among remaining blocks.
    assert_eq!(heap.alloc(16), first);
    assert_eq!(heap.alloc(16), second);
    assert_eq!(heap.alloc(16), third);

    // Freeing a larger block raises the bound back to a useful value.
    heap.free(largest);
    assert_eq!(heap.alloc(32), largest);
    assert_eq!(heap.alloc(32), largest + 32);
}

#[cfg(test)]
#[test]
fn heap_recovers_serialization_request_without_moving_live_blocks() {
    let mut heap = HeapState::new();
    let chunk = 9 * 1024 * 1024;
    let a = heap.alloc(chunk);
    let b = heap.alloc(chunk);
    let c = heap.alloc(chunk);
    let guard = heap.alloc(16);
    let tail = heap.alloc(HEAP_BASE + HEAP_SIZE - 0x3000 - heap.bump);
    assert_ne!(tail, 0);
    heap.free(c);
    heap.free(a);
    heap.free(b);
    let size = 26_214_423;
    assert_eq!(heap.alloc_aligned(size, 16), a);
    assert_eq!(heap.live[&guard], 16);
    assert!(heap.live.contains_key(&tail));
    assert_eq!(heap.alloc(chunk), 0);
    heap.free(a);
    assert_eq!(heap.alloc(3 * chunk), a);
}

#[cfg(test)]
#[test]
fn heap_reuses_last_quantum_and_joins_tail_with_unused_space() {
    let mut heap = HeapState::new();
    let start = heap.alloc(48);
    heap.free(start);
    assert_eq!(heap.alloc(32), start);
    assert_eq!(heap.alloc(16), start + 32);
    let tail = heap.alloc(4096);
    let limit = HEAP_BASE + HEAP_SIZE - 0x3000;
    heap.free(tail);
    assert_eq!(heap.alloc(limit - tail), tail);
    assert_eq!(heap.alloc(1), 0);
}

fn guest_strlen(mem: &GuestMemory, ptr: u64) -> Option<u64> {
    // The limit is a maximum string length; include its possible terminator.
    mem.find_nul(ptr, HEAP_SIZE + 1).ok().flatten()
}
fn guest_strcmp(mem: &GuestMemory, mut p: u64, mut q: u64) -> i64 {
    loop {
        let a = mem.read_bytes(p, 1).map(|v| v[0]).unwrap_or(0);
        let b = mem.read_bytes(q, 1).map(|v| v[0]).unwrap_or(0);
        if a != b {
            return a as i64 - b as i64;
        }
        if a == 0 {
            return 0;
        }
        p += 1;
        q += 1;
    }
}
fn guest_strncmp(mem: &GuestMemory, mut p: u64, mut q: u64, n: u64) -> i64 {
    for _ in 0..n {
        let a = mem.read_bytes(p, 1).map(|v| v[0]).unwrap_or(0);
        let b = mem.read_bytes(q, 1).map(|v| v[0]).unwrap_or(0);
        if a != b {
            return a as i64 - b as i64;
        }
        if a == 0 {
            return 0;
        }
        p += 1;
        q += 1;
    }
    0
}

/// Darwin AArch64 variadic argument: slots on the guest stack at [sp + idx*8].
/// Falls back to the register file for synthetic (non-guest) callers.
fn stack_variadic_arg(a: &StubArgs, mem: &GuestMemory, idx: usize) -> u64 {
    if a.sp != 0 {
        if let Ok(v) = mem.read_u64(a.sp.wrapping_add((idx as u64) * 8)) {
            return v;
        }
    }
    a.args.get(idx + 1).copied().unwrap_or(0)
}

// Bound guest-controlled field sizes so formatting cannot request huge padding.
const MAX_GUEST_FORMAT_FIELD: usize = 4096;

fn guest_decimal_field(chars: &mut std::iter::Peekable<std::str::Chars<'_>>) -> usize {
    let mut value = 0usize;
    while let Some(digit) = chars.peek().and_then(|c| c.to_digit(10)) {
        chars.next();
        value = (10 * value + digit as usize).min(MAX_GUEST_FORMAT_FIELD);
    }
    value
}

struct GuestIntegerField {
    width: usize,
    precision: Option<usize>,
    left: bool,
    zero: bool,
}

impl GuestIntegerField {
    fn append(&self, out: &mut String, prefix: &str, digits: &str, is_zero: bool) {
        let digits = if is_zero && self.precision == Some(0) {
            ""
        } else {
            digits
        };
        let precision_zeros = self.precision.unwrap_or(0).saturating_sub(digits.len());
        let padding = self
            .width
            .saturating_sub(prefix.len() + digits.len() + precision_zeros);
        let width_zeros = self.zero && !self.left && self.precision.is_none();
        if !self.left && !width_zeros {
            out.extend(std::iter::repeat_n(' ', padding));
        }
        out.push_str(prefix);
        out.extend(std::iter::repeat_n(
            '0',
            precision_zeros + if width_zeros { padding } else { 0 },
        ));
        out.push_str(digits);
        if self.left {
            out.extend(std::iter::repeat_n(' ', padding));
        }
    }
}

/// Minimal C-format expansion shared by printf/snprintf.
/// `next_arg` yields successive variadic argument values (raw 64-bit slots).
fn format_guest(
    fmt: &str,
    mem: &GuestMemory,
    next_arg: &mut dyn FnMut(&GuestMemory) -> u64,
) -> String {
    let mut out = String::new();
    let mut chars = fmt.chars().peekable();
    while let Some(c) = chars.next() {
        if c != '%' {
            out.push(c);
            continue;
        }
        if chars.peek() == Some(&'%') {
            chars.next();
            out.push('%');
            continue;
        }
        let mut left = false;
        let mut zero = false;
        let mut plus = false;
        let mut space = false;
        let mut alternate = false;
        while let Some(flag @ ('-' | '+' | ' ' | '#' | '0')) = chars.peek().copied() {
            chars.next();
            match flag {
                '-' => left = true,
                '+' => plus = true,
                ' ' => space = true,
                '#' => alternate = true,
                '0' => zero = true,
                _ => unreachable!(),
            }
        }
        let width = if chars.peek() == Some(&'*') {
            chars.next();
            let requested = next_arg(mem) as i32;
            left |= requested < 0;
            (requested.unsigned_abs() as usize).min(MAX_GUEST_FORMAT_FIELD)
        } else {
            guest_decimal_field(&mut chars)
        };
        let mut precision = None;
        if chars.peek() == Some(&'.') {
            chars.next();
            precision = if chars.peek() == Some(&'*') {
                chars.next();
                let requested = next_arg(mem) as i32;
                (requested >= 0).then(|| (requested as usize).min(MAX_GUEST_FORMAT_FIELD))
            } else {
                Some(guest_decimal_field(&mut chars))
            };
        }

        // length modifiers
        let mut long: u32 = 0;
        loop {
            match chars.peek() {
                Some('l') => {
                    chars.next();
                    long += 1;
                }
                // Darwin LP64: size_t, intmax_t, ptrdiff_t and quad are 64-bit.
                Some('z') | Some('j') | Some('t') | Some('q') => {
                    chars.next();
                    long = 1;
                }
                Some('h') => {
                    chars.next();
                }
                _ => break,
            }
        }
        let Some(spec) = chars.next() else {
            out.push('%');
            break;
        };
        let raw = next_arg(mem);
        let field = GuestIntegerField {
            width,
            precision,
            left,
            zero,
        };
        match spec {
            '%' => out.push('%'),
            's' => out.push_str(&mem.read_cstring(raw, 8192).unwrap_or_default()),
            'c' => out.push((raw as u8) as char),
            'd' | 'i' => {
                let v = if long > 0 {
                    raw as i64
                } else {
                    raw as i32 as i64
                };
                let prefix = if v < 0 {
                    "-"
                } else if plus {
                    "+"
                } else if space {
                    " "
                } else {
                    ""
                };
                field.append(&mut out, prefix, &v.unsigned_abs().to_string(), v == 0);
            }
            'u' | 'x' | 'X' => {
                let v = if long > 0 { raw } else { raw as u32 as u64 };
                let prefix = if alternate && v != 0 {
                    match spec {
                        'x' => "0x",
                        'X' => "0X",
                        _ => "",
                    }
                } else {
                    ""
                };
                let digits = match spec {
                    'x' => format!("{v:x}"),
                    'X' => format!("{v:X}"),
                    _ => v.to_string(),
                };
                field.append(&mut out, prefix, &digits, v == 0);
            }

            'p' => out.push_str(&format!("0x{raw:x}")),
            'f' | 'F' | 'e' | 'E' | 'g' | 'G' => {
                let d = f64::from_bits(raw);
                let p = precision.unwrap_or(6);
                match spec {
                    'e' | 'E' => out.push_str(&format!("{d:.p$e}")),
                    'g' | 'G' => out.push_str(&format!("{d}")),
                    _ => out.push_str(&format!("{d:.p$}")),
                }
            }
            other => {
                out.push('%');
                out.push(other);
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    #[test]
    fn dispatch_borrows_call_name_and_resolves_current_handler_each_time() {
        let mut registry = StubRegistry::new();
        let mut memory = GuestMemory::new();
        let name = String::from("_alias_probe");
        let pointer = name.as_ptr() as usize;
        let new_handler = |value| {
            stub_handler(move |args, _, _| {
                assert_eq!(args.name.as_ptr() as usize, pointer);
                StubOutcome::Return(value)
            })
        };

        registry.register("alias_probe", new_handler(1));
        assert_eq!(
            registry.dispatch(&name, [0; 8], 7, 0, 0, &mut memory),
            Some(StubOutcome::Return(1))
        );
        registry.register("_alias_probe", new_handler(2));
        assert_eq!(
            registry.dispatch(&name, [1; 8], 8, 0, 0, &mut memory),
            Some(StubOutcome::Return(2))
        );
        registry.register("_alias_probe", new_handler(3));
        assert_eq!(
            registry.dispatch(&name, [2; 8], 9, 0, 0, &mut memory),
            Some(StubOutcome::Return(3))
        );
        assert_eq!(
            registry.dispatch("_not_registered", [3; 8], 10, 0, 0, &mut memory),
            None
        );
        let history = registry.log.snapshot();
        assert_eq!(history.len(), 4);
        assert_eq!(history[0].name, name);
        assert_eq!(history[0].call_site, 7);
        assert_eq!(history[2].args, [2; 8]);
        assert_eq!(history[3].name, "_not_registered");
    }

    #[test]
    fn memcmp_preserves_unsigned_order_and_rejects_unmapped_ranges() {
        let mut r = StubRegistry::with_builtins();
        let mut mem = GuestMemory::new();
        mem.map_region(0x1000, 0x3000);
        mem.map_region(0x5000, 0x3000);
        let mut call = |a, b, n, m: &mut GuestMemory| {
            r.dispatch("_memcmp", [a, b, n, 0, 0, 0, 0, 0], 0, 0, 0, m)
                .unwrap()
        };
        assert_eq!(call(0, 0, 0, &mut mem), StubOutcome::Return(0));
        assert_eq!(call(0x1ffe, 0x5ffb, 6400, &mut mem), StubOutcome::Return(0));
        mem.write_bytes(0x2001, &[250]).unwrap();
        mem.write_bytes(0x5ffe, &[2]).unwrap();
        assert_eq!(
            call(0x1ffe, 0x5ffb, 6400, &mut mem),
            StubOutcome::Return(248)
        );
        assert_eq!(
            call(0x5ffb, 0x1ffe, 6400, &mut mem),
            StubOutcome::Return((-248i64) as u64)
        );
        assert_eq!(
            call(0x1ffe, 0x8000, 1, &mut mem),
            StubOutcome::ReturnWithErrno {
                value: u64::MAX,
                errno: 14
            }
        );
    }

    use super::*;
    use crate::memory::GuestMemory;

    #[test]
    fn localeconv_has_stable_decimal_and_grouping_strings() {
        let mut reg = StubRegistry::with_builtins();
        let mut mem = GuestMemory::new();
        let mut last = None;
        for _ in 0..2 {
            let Some(StubOutcome::Return(base)) =
                reg.dispatch("localeconv", [0; 8], 0, 0, 0, &mut mem)
            else {
                panic!()
            };
            assert_eq!(last.get_or_insert(base), &base);
            assert_eq!(
                mem.read_cstring(mem.read_u64(base).unwrap(), 2).unwrap(),
                "."
            );
            assert_eq!(
                mem.read_cstring(mem.read_u64(base + 8).unwrap(), 2)
                    .unwrap(),
                ""
            );
        }
    }

    #[test]
    fn write_stub_captures_guest_stdout() {
        let mut reg = StubRegistry::with_builtins();
        let mut mem = GuestMemory::new();
        mem.map_region(0x1000, 0x1000);
        mem.write_bytes(0x1000, b"hello from iOS\n").unwrap();
        let out = reg
            .dispatch(
                "_write",
                [1, 0x1000, 15, 0, 0, 0, 0, 0],
                0x4000,
                0x4000,
                0,
                &mut mem,
            )
            .unwrap();
        assert_eq!(out, StubOutcome::Return(15));
        assert_eq!(String::from_utf8_lossy(&reg.stdout), "hello from iOS\n");
        assert_eq!(reg.log.len(), 1);
        assert_eq!(reg.log[0].name, "_write");
    }

    #[test]
    fn unknown_import_has_no_handler() {
        let reg = StubRegistry::with_builtins();
        assert!(!reg.has_handler("_definitely_not_a_real_symbol"));
        assert!(reg.has_handler("_write"));
        assert!(reg.has_handler("write"));
    }

    #[test]
    fn heap_can_hold_a_large_surface_and_keep_boundaries() {
        let mut heap = HeapState::new();
        let image = heap.alloc(24 * 1024 * 1024);
        assert!(image >= HEAP_BASE + 0x10_0000);
        let object = heap.alloc(328);
        assert!(object >= image + 24 * 1024 * 1024);
        assert!(object + 328 < HEAP_BASE + HEAP_SIZE - 0x3000);
        assert_eq!(heap.alloc(HEAP_SIZE), 0);
    }

    #[test]
    fn heap_can_cross_the_old_512_mib_boundary_without_mapping_scratch() {
        let mut heap = HeapState::new();
        let mut mem = GuestMemory::new();
        mem.map_region(HEAP_BASE, HEAP_SIZE);
        let large = heap.alloc(512 * 1024 * 1024);
        assert_ne!(large, 0);
        let atlas = heap.alloc(4 * 1024 * 1024);
        assert!(atlas >= 0x5000_0000);
        mem.write_u32(atlas, 0x12345678).unwrap();
        assert_eq!(mem.read_u32(atlas).unwrap(), 0x12345678);
        assert_eq!(mem.allocate_scratch(4096), Some(0x6000_0000));
        assert!(!mem.is_mapped(0x7000_0000, 4));
    }

    #[test]
    fn strdup_owns_a_raw_byte_copy_and_can_be_freed_by_libc() {
        let mut stubs = StubRegistry::with_builtins();
        let mut mem = GuestMemory::new();
        mem.map_region(0x1000, 0x1000);
        mem.map_region(0x2000, 0x1000);
        mem.map_region(HEAP_BASE, HEAP_SIZE);
        mem.write_bytes(0x1fff, &[0x80]).unwrap();
        mem.write_bytes(0x2000, &[0xff, b'x', 0, b'!']).unwrap();
        let duplicate = stubs.dispatch("_strdup", [0x1fff, 0, 0, 0, 0, 0, 0, 0], 0, 0, 0, &mut mem);
        let Some(StubOutcome::Return(pointer)) = duplicate else {
            panic!("expected strdup to return a guest pointer, got {duplicate:?}");
        };
        assert_ne!(pointer, 0);
        assert_ne!(pointer, 0x1fff);
        assert_eq!(mem.read_bytes(pointer, 4).unwrap(), [0x80, 0xff, b'x', 0]);
        mem.write_bytes(0x2000, b"z").unwrap();
        assert_eq!(mem.read_bytes(pointer, 4).unwrap(), [0x80, 0xff, b'x', 0]);
        let call = |r: &mut StubRegistry, m: &mut GuestMemory, name, x| {
            r.dispatch(name, [x, 0, 0, 0, 0, 0, 0, 0], 0, 0, 0, m)
        };
        assert_eq!(
            call(&mut stubs, &mut mem, "_free", pointer),
            Some(StubOutcome::Return(0))
        );
        assert_eq!(
            call(&mut stubs, &mut mem, "_malloc", 4),
            Some(StubOutcome::Return(pointer))
        );
        let Some(StubOutcome::Return(empty)) = call(&mut stubs, &mut mem, "_strdup", 0x2100) else {
            panic!("strdup of an empty string must still allocate");
        };
        assert_ne!(empty, 0);
        assert_eq!(mem.read_bytes(empty, 1).unwrap(), [0]);
    }

    #[test]
    fn strdup_reports_bad_memory_and_allocation_exhaustion_without_a_partial_copy() {
        let mut stubs = StubRegistry::with_builtins();
        let mut mem = GuestMemory::new();
        mem.map_region(0x1000, 0x1000);
        mem.map_region(HEAP_BASE, HEAP_SIZE);
        mem.write_bytes(0x1fff, b"x").unwrap();
        let call = |r: &mut StubRegistry, m: &mut GuestMemory, name, x| {
            r.dispatch(name, [x, 0, 0, 0, 0, 0, 0, 0], 0, 0, 0, m)
        };
        for source in [0, 0x1fff] {
            assert_eq!(
                call(&mut stubs, &mut mem, "_strdup", source),
                Some(StubOutcome::ReturnWithErrno {
                    value: 0,
                    errno: 14
                })
            );
        }
        let Some(StubOutcome::Return(last_allocation)) = call(
            &mut stubs,
            &mut mem,
            "_malloc",
            HEAP_SIZE - 0x10_0000 - 0x3000,
        ) else {
            panic!("malloc must exist")
        };
        assert_ne!(
            last_allocation, 0,
            "invalid source did not consume guest heap"
        );
        assert_eq!(
            call(&mut stubs, &mut mem, "_strdup", 0x1000),
            Some(StubOutcome::ReturnWithErrno {
                value: 0,
                errno: 12
            })
        );
    }

    #[test]
    fn libc_fill_clears_the_full_dirty_four_page_gc_request_without_merging_owners() {
        use crate::memory::PAGE_SIZE as P;
        let mut reg = StubRegistry::with_builtins();
        let mut m = GuestMemory::new();
        let a = m.allocate_scratch(2 * P).unwrap();
        let b = m.allocate_scratch(2 * P).unwrap();
        let neighbor = m.allocate_scratch(P).unwrap();
        assert_eq!(b, a + 2 * P);
        assert_eq!(neighbor, a + 4 * P);
        for p in [a, b] {
            m.write_bytes(p, &vec![0xa5; (2 * P) as usize]).unwrap();
        }
        m.write_u64(a + 16, 0x0073_0061_0000_000a).unwrap();
        m.write_u32(neighbor, 77).unwrap();
        assert!(!m.is_mapped(a, 4 * P), "ownership predicate remains strict");
        assert_eq!(
            reg.dispatch("_bzero", [a, 4 * P, 0, 0, 0, 0, 0, 0], 123, 0, 0, &mut m),
            Some(StubOutcome::Return(0))
        );
        for p in [a, b] {
            assert!(m
                .read_bytes(p, (2 * P) as usize)
                .unwrap()
                .iter()
                .all(|&v| v == 0))
        }
        assert_eq!(m.read_u64(a + 16).unwrap(), 0);
        assert_eq!(m.read_u32(neighbor).unwrap(), 77);
        m.release_scratch(a);
        assert!(!m.is_mapped(a, 1));
        assert!(m.is_mapped(b, 2 * P));
    }

    #[test]
    fn libc_fill_preserves_pattern_phase_and_fails_before_touching_holes_or_overflow() {
        let mut m = GuestMemory::new();
        let mut r = StubRegistry::with_builtins();
        let base = 0x10000;
        m.map_region(base + 11, 26);
        m.map_region(base, 8);
        m.map_region(base + 7, 4);
        m.map_region(base + 38, 10); // one-byte hole at +37, even on the same host page
        let patt: [u8; 16] = std::array::from_fn(|i| i as u8 + 1);
        m.map_region(0x20000, 16);
        m.write_bytes(0x20000, &patt).unwrap();
        r.dispatch(
            "memset_pattern16",
            [base + 2, 0x20000, 35, 0, 0, 0, 0, 0],
            0,
            0,
            0,
            &mut m,
        )
        .unwrap();
        for n in 0..35 {
            assert_eq!(m.read_u8(base + 2 + n).unwrap(), patt[(n % 16) as usize]);
        }
        r.dispatch(
            "_memset",
            [base + 6, 0x58, 30, 0, 0, 0, 0, 0],
            0,
            0,
            0,
            &mut m,
        )
        .unwrap();
        for n in 6..36 {
            assert_eq!(m.read_u8(base + n).unwrap(), 0x58);
        }
        assert!(m.libc_fill(base + 6, 33, &[0; 16]).is_err());
        assert!(m.libc_fill(base + 6, u64::MAX, &[0; 16]).is_err());
        assert_eq!(m.libc_fill(u64::MAX, 0, &[0; 16]).unwrap(), 0);
        assert_eq!(m.read_u8(base + 6).unwrap(), 0x58);
        assert_eq!(m.read_u8(base + 38).unwrap(), 0);
    }

    #[test]
    fn anonymous_pages_are_zeroed_and_cannot_revoke_unrelated_memory() {
        let mut reg = StubRegistry::with_builtins();
        let mut mem = GuestMemory::new();
        let other = mem.allocate_scratch(4096).unwrap();
        let map = |reg: &mut StubRegistry, mem: &mut GuestMemory| {
            reg.dispatch(
                "mmap",
                [0, 4097, 3, 0x1002, u64::MAX, 0, 0, 0],
                0,
                0,
                0,
                mem,
            )
            .unwrap()
        };
        let StubOutcome::Return(base) = map(&mut reg, &mut mem) else {
            panic!()
        };
        assert_eq!(base % 4096, 0);
        mem.write_u32(base + 4096, 42).unwrap();
        let unmap = |reg: &mut StubRegistry, p, mem: &mut GuestMemory| {
            reg.dispatch("munmap", [p, 4097, 0, 0, 0, 0, 0, 0], 0, 0, 0, mem)
                .unwrap()
        };
        assert!(matches!(
            unmap(&mut reg, other, &mut mem),
            StubOutcome::ReturnWithErrno { .. }
        ));
        assert_eq!(unmap(&mut reg, base, &mut mem), StubOutcome::Return(0));
        assert!(!mem.is_mapped(base, 1));
        assert_eq!(map(&mut reg, &mut mem), StubOutcome::Return(base));
        assert_eq!(mem.read_u32(base + 4096).unwrap(), 0);
    }
    #[test]
    fn vm_trim_keeps_neighbors_and_reclaims_the_rounded_hole() {
        use crate::memory::PAGE_SIZE as P;
        let mut reg = StubRegistry::with_builtins();
        let mut mem = GuestMemory::new();
        let mut op = |mem: &mut GuestMemory, name: &str, p: u64, n: u64| {
            reg.dispatch(name, [p, n, 3, 0x1002, u64::MAX, 0, 0, 0], 0, 0, 0, mem)
                .unwrap()
        };
        let StubOutcome::Return(base) = op(&mut mem, "mmap", 0, 5 * P) else {
            panic!("mmap")
        };
        for i in 0..5 {
            mem.write_u32(base + i * P, 10 + i as u32).unwrap();
        }
        let foreign = mem.allocate_scratch(P).unwrap();
        mem.write_u32(foreign, 71).unwrap();
        let invalid = StubOutcome::ReturnWithErrno {
            value: u64::MAX,
            errno: 22,
        };
        assert_eq!(op(&mut mem, "munmap", base + 3, P), invalid);
        assert_eq!(op(&mut mem, "munmap", base, 0), invalid);
        assert_eq!(op(&mut mem, "munmap", base, u64::MAX), invalid);
        assert_eq!(op(&mut mem, "munmap", base + 4 * P, 2 * P), invalid);
        assert_eq!(mem.read_u32(base + 4 * P).unwrap(), 14);
        assert_eq!(mem.read_u32(foreign).unwrap(), 71);
        assert_eq!(
            op(&mut mem, "munmap", base + P, P + 1),
            StubOutcome::Return(0)
        );
        assert_eq!(mem.read_u32(base).unwrap(), 10);
        assert_eq!(mem.read_u32(base + 3 * P).unwrap(), 13);
        assert!(mem.read_u32(base + P).is_err());
        assert!(mem.read_u32(base + 2 * P).is_err());
        assert_eq!(
            op(&mut mem, "mmap", 0, 2 * P),
            StubOutcome::Return(base + P)
        );
        assert_eq!(mem.read_u32(base + P).unwrap(), 0);
        assert_eq!(mem.read_u32(base + 2 * P).unwrap(), 0);
        // Model the aligned allocator: trim front/back; release multiple
        // contiguous owned fragments, leaving the adjacent worker storage.
        assert_eq!(op(&mut mem, "munmap", base, P), StubOutcome::Return(0));
        assert_eq!(
            op(&mut mem, "munmap", base + 4 * P, P),
            StubOutcome::Return(0)
        );
        assert_eq!(
            op(&mut mem, "munmap", base + P, 3 * P),
            StubOutcome::Return(0)
        );
        assert_eq!(mem.scratch_reserved_bytes(), P);
        assert_eq!(mem.read_u32(foreign).unwrap(), 71);
    }

    #[test]
    fn anonymous_vm_can_exceed_old_scratch_cap_without_eager_backing_or_overlap() {
        use crate::memory::{MMAP_ARENA_END as END, MMAP_ARENA_START as START, PAGE_SIZE as P};
        let mut reg = StubRegistry::with_builtins();
        let mut mem = GuestMemory::new();
        let old_scratch = mem.allocate_scratch(P).unwrap();
        mem.write_u32(old_scratch, 0xfeedface).unwrap();
        // A genuine image/ordinary allocation in the arena is never reused.
        mem.map_region(START, 2 * P);
        mem.write_u32(START, 0x12345678).unwrap();
        let mut op = |mem: &mut GuestMemory, name: &str, addr: u64, len: u64| {
            reg.dispatch(
                name,
                [addr, len, 3, 0x1002, u64::MAX, 0, 0, 0],
                0,
                0,
                0,
                mem,
            )
            .unwrap()
        };
        let large = 272 * 1024 * 1024;
        let StubOutcome::Return(base) = op(&mut mem, "mmap", 0, large) else {
            panic!("large mmap")
        };
        assert_eq!(base, START + 2 * P);
        assert_eq!(mem.mmap_reserved_bytes(), large);
        assert_eq!(mem.read_u32(base).unwrap(), 0);
        assert_eq!(mem.read_u32(base + large - 4).unwrap(), 0);
        mem.write_u32(base + large - 4, 17).unwrap();
        let StubOutcome::Return(more) = op(&mut mem, "mmap", 0, 16 * 1024 * 1024) else {
            panic!("next mmap")
        };
        assert_eq!(more, base + large);
        assert_eq!(mem.allocate_scratch(P).unwrap(), old_scratch + P);
        let oom = StubOutcome::ReturnWithErrno {
            value: u64::MAX,
            errno: 12,
        };
        assert_eq!(op(&mut mem, "mmap", 0, END - START + P), oom);
        assert_eq!(
            op(&mut mem, "munmap", START, 3 * P),
            StubOutcome::ReturnWithErrno {
                value: u64::MAX,
                errno: 22
            }
        );
        assert_eq!(
            op(&mut mem, "munmap", base + large - P, P),
            StubOutcome::Return(0)
        );
        assert!(!mem.is_mapped(base + large - P, 1));
        let StubOutcome::Return(reused) = op(&mut mem, "mmap", 0, P) else {
            panic!("recycle")
        };
        assert_eq!(reused, base + large - P);
        assert_eq!(mem.read_u32(reused + P - 4).unwrap(), 0);
        assert_eq!(mem.read_u32(START).unwrap(), 0x12345678);
        assert_eq!(mem.read_u32(old_scratch).unwrap(), 0xfeedface);
    }

    #[test]
    fn vm_size_report_preserves_full_darwin_size_t() {
        let mem = GuestMemory::new();
        let mut args = [0x1_8000_0000, (-5_000_000_000i64) as u64].into_iter();
        assert_eq!(
            format_guest("%zu %td", &mem, &mut |_| args.next().unwrap()),
            "6442450944 -5000000000"
        );
    }

    #[test]
    fn aligned_heap_allocations_survive_free_and_reuse() {
        let mut heap = HeapState::new();
        heap.alloc(16);
        let ptr = heap.alloc_aligned(100, 4096);
        assert_ne!(ptr, 0);
        assert_eq!(ptr % 4096, 0);
        heap.free(ptr);
        assert_ne!(heap.alloc(100), 0);
        assert_eq!(heap.alloc_aligned(u64::MAX, 4096), 0);
    }
    #[test]
    fn search_uses_signed_comparisons_and_strlcpy_bounds_the_copy() {
        let mut reg = StubRegistry::with_builtins();
        let mut mem = GuestMemory::new();
        mem.map_region(0x1000, 4096);
        mem.write_bytes(0x1000, b"abcd\0").unwrap();
        mem.write_bytes(0x1080, b"xxxx").unwrap();
        assert_eq!(
            reg.dispatch(
                "_strlcpy",
                [0x1080, 0x1000, 3, 0, 0, 0, 0, 0],
                0,
                0,
                0,
                &mut mem
            ),
            Some(StubOutcome::Return(4))
        );
        assert_eq!(mem.read_bytes(0x1080, 4).unwrap(), b"ab\0x");
        for key in [96u8, 97, 98, 99, 100, 101] {
            let args = [0x1100, 0x1000, 4, 1, 0x2000, 0, 0, 0];
            let Some(StubOutcome::GuestCallback(mut cb)) =
                reg.dispatch("_bsearch", args, 0, 0, 0, &mut mem)
            else {
                panic!("expected comparator")
            };
            let ptr = loop {
                let mut x = [0; 8];
                x[0] = (key as i32 - mem.read_u8(cb.args[1]).unwrap() as i32) as u32 as u64;
                match (cb.resume)(GuestCallbackReturn { x, fp: [0; 8] }, &mut mem) {
                    GuestCallbackResult::Call(next) => cb = next,
                    GuestCallbackResult::Return(ptr) => break ptr,
                    _ => panic!("search failure"),
                }
            };
            assert_eq!(
                ptr,
                if (97..=100).contains(&key) {
                    0x1000 + u64::from(key - 97)
                } else {
                    0
                }
            );
        }
    }

    #[test]
    fn virtual_environment_and_aligned_new() {
        let mut reg = StubRegistry::with_builtins();
        let mut mem = GuestMemory::new();
        mem.map_region(0x1000, 4096);
        mem.write_bytes(0x1000, b"HOME\0PATH\0").unwrap();
        let mut call = |symbol: &str, a, b| {
            let args = [a, b, 0, 0, 0, 0, 0, 0];
            let Some(StubOutcome::Return(value)) = reg.dispatch(symbol, args, 0, 0, 0, &mut mem)
            else {
                panic!("unexpected stub result")
            };
            value
        };
        let home = call("_getenv", 0x1000, 0);
        assert_eq!(home, call("_getenv", 0x1000, 0));
        assert_eq!(call("_getenv", 0x1005, 0), 0);
        call("_malloc", 16, 0);
        let p = call("__ZnwmSt11align_val_t", 65, 4096);
        assert!(p != 0 && p % 4096 == 0);
        call("__ZdlPvSt11align_val_t", p, 4096);
        assert_eq!(mem.read_cstring(home, 32).unwrap(), "/home");
    }

    #[test]
    fn string_and_heap_stubs() {
        let mut reg = StubRegistry::with_builtins();
        let mut mem = GuestMemory::new();
        mem.map_region(0x1000, 0x2000);
        mem.map_region(crate::stubs::HEAP_BASE, crate::stubs::HEAP_SIZE);
        mem.write_bytes(0x1000, b"hello\0").unwrap();
        let out = reg
            .dispatch("strlen", [0x1000, 0, 0, 0, 0, 0, 0, 0], 0, 0, 0, &mut mem)
            .unwrap();
        assert_eq!(out, StubOutcome::Return(5));
        // malloc -> memcpy -> strcmp roundtrip through the guest heap
        let p = reg
            .dispatch("malloc", [32, 0, 0, 0, 0, 0, 0, 0], 0, 0, 0, &mut mem)
            .unwrap();
        let StubOutcome::Return(ptr) = p else {
            panic!("malloc")
        };
        assert!(ptr >= crate::stubs::HEAP_BASE);
        reg.dispatch("memcpy", [ptr, 0x1000, 6, 0, 0, 0, 0, 0], 0, 0, 0, &mut mem)
            .unwrap();
        let cmp = reg
            .dispatch("strcmp", [ptr, 0x1000, 0, 0, 0, 0, 0, 0], 0, 0, 0, &mut mem)
            .unwrap();
        assert_eq!(cmp, StubOutcome::Return(0));
        reg.dispatch("free", [ptr, 0, 0, 0, 0, 0, 0, 0], 0, 0, 0, &mut mem)
            .unwrap();
    }

    #[test]
    fn string_at_returns_checked_guest_character_references() {
        let mut reg = StubRegistry::with_builtins();
        let mut mem = GuestMemory::new();
        mem.map_region(0x1000, 0x1000);
        let mut short = [0; 24];
        short[..3].copy_from_slice(b"abc");
        short[23] = 3;
        mem.write_bytes(0x1000, &short).unwrap();
        let mut long = [0; 24];
        long[..8].copy_from_slice(&0x1800u64.to_le_bytes());
        long[8..16].copy_from_slice(&32u64.to_le_bytes());
        long[16..].copy_from_slice(&((1u64 << 63) | 48).to_le_bytes());
        mem.write_bytes(0x1100, &long).unwrap();
        mem.write_bytes(0x1800, &[b'x'; 32]).unwrap();
        let mut at =
            |sig, ptr, idx| reg.dispatch(sig, [ptr, idx, 0, 0, 0, 0, 0, 0], 0, 0, 0, &mut mem);
        let mutable = "__ZNSt3__112basic_stringIcNS_11char_traitsIcEENS_9allocatorIcEEE2atEm";
        let constant = "__ZNKSt3__112basic_stringIcNS_11char_traitsIcEENS_9allocatorIcEEE2atEm";
        assert_eq!(at(mutable, 0x1000, 1), Some(StubOutcome::Return(0x1001)));
        assert_eq!(at(constant, 0x1100, 31), Some(StubOutcome::Return(0x181f)));
        assert_eq!(at(mutable, 0x1000, 3), Some(StubOutcome::Exit(134)));
        assert_eq!(at(constant, 0x1100, 32), Some(StubOutcome::Exit(134)));
        assert_eq!(at(constant, 0x2000, 0), Some(StubOutcome::Exit(134)));
    }

    #[test]
    fn strtok_updates_guest_bytes_and_resumes_with_current_delimiters() {
        let mut reg = StubRegistry::with_builtins();
        let mut independent = StubRegistry::with_builtins();
        let mut mem = GuestMemory::new();
        mem.map_region(0x1000, 0x1000);
        mem.write_bytes(0x1000, b",a,,b;c\0").unwrap();
        mem.write_bytes(0x1100, b",\0").unwrap();
        mem.write_bytes(0x1110, b",;\0").unwrap();
        mem.write_bytes(0x1120, b"\0").unwrap();
        let next = |reg: &mut StubRegistry, mem: &mut GuestMemory, p, delim| match reg.dispatch(
            "_strtok",
            [p, delim, 0, 0, 0, 0, 0, 0],
            0,
            0,
            0,
            mem,
        ) {
            Some(StubOutcome::Return(out)) => out,
            result => panic!("missing strtok: {result:?}"),
        };
        assert_eq!(next(&mut reg, &mut mem, 0x1000, 0x1100), 0x1001);
        assert_eq!(mem.read_bytes(0x1002, 1).unwrap(), [0]);
        assert_eq!(next(&mut independent, &mut mem, 0, 0x1110), 0);
        assert_eq!(next(&mut reg, &mut mem, 0, 0x1110), 0x1004);
        assert_eq!(mem.read_bytes(0x1005, 1).unwrap(), [0]);
        assert_eq!(next(&mut reg, &mut mem, 0, 0x1120), 0x1006);
        assert_eq!(next(&mut reg, &mut mem, 0, 0x1100), 0);
        mem.write_bytes(0x1200, &[0xff, b';', b'Z', 0]).unwrap();
        assert_eq!(next(&mut reg, &mut mem, 0x1200, 0x1110), 0x1200);
        assert_eq!(mem.read_bytes(0x1200, 2).unwrap(), [0xff, 0]);
        assert_eq!(next(&mut reg, &mut mem, 0, 0x1110), 0x1202);
        assert_eq!(next(&mut reg, &mut mem, 0, 0x1110), 0);
    }

    #[test]
    fn sscanf_reads_bitmap_font_numbers_from_darwin_destinations() {
        let mut reg = StubRegistry::with_builtins();
        let mut mem = GuestMemory::new();
        mem.map_region(0x1000, 0x2000);
        mem.map_region(0x8000, 0x1000);
        mem.write_bytes(0x1000, b"padding=1,-2,3,4\r\n\0").unwrap();
        mem.write_bytes(0x1100, b" padding=%d,%d,%d,%d\0").unwrap();
        for (i, dst) in [0x1800, 0x1804, 0x1808, 0x180c].into_iter().enumerate() {
            mem.write_u64(0x8000 + i as u64 * 8, dst).unwrap();
        }
        let args = [0x1000, 0x1100, 0, 0, 0, 0, 0, 0];
        assert_eq!(
            reg.dispatch("_sscanf", args, 0, 0, 0x8000, &mut mem),
            Some(StubOutcome::Return(4))
        );
        assert_eq!(mem.read_u32(0x1804).unwrap() as i32, -2);
        assert_eq!(mem.read_u32(0x180c).unwrap(), 4);

        mem.write_bytes(0x1000, b"id=23 x=1.25e1 xoffset=-7\0")
            .unwrap();
        mem.write_bytes(0x1100, b"id=%u x=%f xoffset=%hd\0")
            .unwrap();
        mem.write_u32(0x1808, u32::MAX).unwrap();
        assert_eq!(
            reg.dispatch("_sscanf", args, 0, 0, 0x8000, &mut mem),
            Some(StubOutcome::Return(3))
        );
        assert_eq!(mem.read_u32(0x1800).unwrap(), 23);
        assert_eq!(f32::from_bits(mem.read_u32(0x1804).unwrap()), 12.5);
        assert_eq!(mem.read_u32(0x1808).unwrap(), 0xffff_fff9);

        mem.write_bytes(0x1000, b"id=24 !\0").unwrap();
        mem.write_u32(0x1804, 0xdecafbad).unwrap();
        assert_eq!(
            reg.dispatch("_sscanf", args, 0, 0, 0x8000, &mut mem),
            Some(StubOutcome::Return(1))
        );
        assert_eq!(mem.read_u32(0x1804).unwrap(), 0xdecafbad);

        mem.write_bytes(0x1000, b" \t\0").unwrap();
        mem.write_bytes(0x1100, b"%d\0").unwrap();
        assert_eq!(
            reg.dispatch("_sscanf", args, 0, 0, 0x8000, &mut mem),
            Some(StubOutcome::Return(u32::MAX as u64))
        );
        mem.write_bytes(0x1000, b"x\0").unwrap();
        assert_eq!(
            reg.dispatch("_sscanf", args, 0, 0, 0x8000, &mut mem),
            Some(StubOutcome::Return(0))
        );
    }

    #[test]
    fn hot_libc_success_trace_is_opt_in() {
        // A subprocess lets this test inspect actual stderr without mutating
        // process-wide environment or capturing unrelated parallel tests.
        const CHILD: &str = "WINEGLASS_RUNTIME_TRACE_TEST_CHILD";
        const VERBOSE: &str = "WINEGLASS_VERBOSE_RUNTIME_TRACE";
        if let Ok(iterations) = std::env::var(CHILD) {
            let count = iterations.parse::<usize>().unwrap().clamp(1, 10_000);
            let mut reg = StubRegistry::with_builtins();
            let mut mem = GuestMemory::new();
            mem.map_region(0x1000, 0x1000);
            mem.map_region(HEAP_BASE, HEAP_SIZE);
            mem.write_bytes(0x1000, b"frame_%02d\0").unwrap();
            mem.write_u64(0x1010, 7).unwrap();
            let Some(StubOutcome::Return(mut p)) =
                reg.dispatch("malloc", [16, 0, 0, 0, 0, 0, 0, 0], 0, 0, 0, &mut mem)
            else {
                panic!("invalid malloc outcome");
            };
            assert_ne!(p, 0);
            mem.write_u32(p, 0x1234_5678).unwrap();
            let start = std::time::Instant::now();
            for _ in 0..count {
                assert_eq!(
                    reg.dispatch(
                        "snprintf",
                        [0x1040, 32, 0x1000, 0, 0, 0, 0, 0],
                        0xcafe,
                        0,
                        0x1010,
                        &mut mem
                    ),
                    Some(StubOutcome::Return(8))
                );
                let Some(StubOutcome::Return(new)) =
                    reg.dispatch("realloc", [p, 32, 0, 0, 0, 0, 0, 0], 0xbeef, 0, 0, &mut mem)
                else {
                    panic!("invalid realloc outcome");
                };
                assert_ne!(new, 0);
                p = new;
            }
            if count > 1 {
                println!(
                    "stub_trace_bench={count} pairs elapsed_us={}",
                    start.elapsed().as_micros()
                );
            }
            assert_eq!(mem.read_cstring(0x1040, 32).unwrap(), "frame_07");
            assert_eq!(mem.read_u32(p).unwrap(), 0x1234_5678);
            assert_eq!(
                reg.dispatch(
                    "realloc",
                    [p, HEAP_SIZE + 1, 0, 0, 0, 0, 0, 0],
                    0xf00d,
                    0,
                    0,
                    &mut mem
                ),
                Some(StubOutcome::Return(0))
            );
            return;
        }

        for (verbose, allocations, formatting_expected, allocations_expected) in [
            (None, false, false, false),
            (Some("0"), false, false, false),
            (Some("1"), false, true, true),
            (None, true, false, true),
        ] {
            let mut cmd = std::process::Command::new(std::env::current_exe().unwrap());
            cmd.args([
                "--exact",
                "stubs::tests::hot_libc_success_trace_is_opt_in",
                "--nocapture",
            ])
            .env(CHILD, "1")
            .env_remove(VERBOSE)
            .env_remove("WINEGLASS_ALLOCATIONS");
            if let Some(value) = verbose {
                cmd.env(VERBOSE, value);
            }
            if allocations {
                cmd.env("WINEGLASS_ALLOCATIONS", "1");
            }
            let out = cmd.output().unwrap();
            let stderr = String::from_utf8_lossy(&out.stderr);
            assert!(out.status.success(), "child test failed: {stderr}");
            assert_eq!(
                stderr.contains("snprintf -> \"frame_07\" call_site=0xcafe"),
                formatting_expected,
                "{stderr}"
            );
            assert_eq!(
                stderr.contains("call_site=0xbeef"),
                allocations_expected,
                "{stderr}"
            );
            assert!(stderr.contains("-> 0x0 call_site=0xf00d"), "{stderr}");
        }
    }

    #[test]
    fn strtod_returns_the_first_unconsumed_guest_byte() {
        let mut reg = StubRegistry::with_builtins();
        let mut mem = GuestMemory::new();
        mem.map_region(0x1000, 0x2000);
        mem.write_bytes(0x1000, b" -1.5e2,42\0").unwrap();
        let val = reg.dispatch(
            "strtod",
            [0x1000, 0x1100, 0, 0, 0, 0, 0, 0],
            0,
            0,
            0,
            &mut mem,
        );
        assert_eq!(val, Some(StubOutcome::ReturnFloat((-150f64).to_bits())));
        assert_eq!(mem.read_u64(0x1100).unwrap(), 0x1007);
    }

    #[test]
    fn vsprintf_uses_the_darwin_va_list_and_terminates_guest_output() {
        let mut reg = StubRegistry::with_builtins();
        let mut mem = GuestMemory::new();
        mem.map_region(0x1000, 0x2000);
        mem.write_bytes(0x1000, b"atlas_%02d_%s\0").unwrap();
        mem.write_bytes(0x1100, b"background\0").unwrap();
        mem.write_u64(0x1200, 3).unwrap();
        mem.write_u64(0x1208, 0x1100).unwrap();
        let out = reg.dispatch(
            "_vsprintf",
            [0x1800, 0x1000, 0x1200, 0, 0, 0, 0, 0],
            0,
            0,
            0,
            &mut mem,
        );
        assert_eq!(out, Some(StubOutcome::Return(19)));
        assert_eq!(mem.read_cstring(0x1800, 64).unwrap(), "atlas_03_background");
    }

    #[test]
    fn snprintf_pads_guest_integer_fields() {
        let mut reg = StubRegistry::with_builtins();
        let mut mem = GuestMemory::new();
        mem.map_region(0x1000, 0x2000);
        mem.map_region(0x8000, 0x1000);
        mem.write_bytes(0x1000, b"frame_%02d_%03i.png\0").unwrap();
        mem.write_u64(0x8000, 1).unwrap();
        mem.write_u64(0x8008, 1).unwrap();
        let output = reg
            .dispatch(
                "snprintf",
                [0x1800, 64, 0x1000, 0, 0, 0, 0, 0],
                0,
                0,
                0x8000,
                &mut mem,
            )
            .unwrap();
        assert_eq!(output, StubOutcome::Return(16));
        assert_eq!(mem.read_cstring(0x1800, 64).unwrap(), "frame_01_001.png");
        let truncated = reg
            .dispatch(
                "snprintf",
                [0x1800, 9, 0x1000, 0, 0, 0, 0, 0],
                0,
                0,
                0x8000,
                &mut mem,
            )
            .unwrap();
        assert_eq!(truncated, StubOutcome::Return(16));
        assert_eq!(mem.read_bytes(0x1800, 9).unwrap(), b"frame_01\0");

        mem.write_bytes(0x1000, b"%+06d|%0*d|%-5u|%05.3x|%%|%d\0")
            .unwrap();
        for (i, slot) in [(-12i32) as u32 as u64, 4, 9, 3, 10, 7]
            .into_iter()
            .enumerate()
        {
            mem.write_u64(0x8000 + i as u64 * 8, slot).unwrap();
        }
        reg.dispatch(
            "snprintf",
            [0x1800, 64, 0x1000, 0, 0, 0, 0, 0],
            0,
            0,
            0x8000,
            &mut mem,
        )
        .unwrap();
        assert_eq!(
            mem.read_cstring(0x1800, 64).unwrap(),
            "-00012|0009|3    |  00a|%|7"
        );
    }

    #[test]
    fn printf_reads_darwin_stack_variadics() {
        let mut reg = StubRegistry::with_builtins();
        let mut mem = GuestMemory::new();
        mem.map_region(0x1000, 0x2000);
        mem.map_region(0x8000, 0x1000); // fake stack at 0x8000
        mem.write_bytes(0x1000, b"n=%d s=%s\n\0").unwrap();
        mem.write_bytes(0x1100, b"stack\0").unwrap();
        // x0 = fmt, variadics on stack: [sp]=42, [sp+8]="stack"
        mem.write_u64(0x8000, 42).unwrap();
        mem.write_u64(0x8008, 0x1100).unwrap();
        reg.dispatch(
            "printf",
            [0x1000, 0, 0, 0, 0, 0, 0, 0],
            0,
            0,
            0x8000,
            &mut mem,
        )
        .unwrap();
        assert_eq!(String::from_utf8_lossy(&reg.stdout), "n=42 s=stack\n");
    }

    #[test]
    fn ftime_writes_darwin_timeb_and_preserves_padding() {
        let mut reg = StubRegistry::with_builtins();
        let mut mem = GuestMemory::new();
        mem.map_region(0x1000, 0x1000);
        mem.write_bytes(0x1100, &[0xa5; 16]).unwrap();
        let before = wineglass_host::unix_time().secs;
        let result = reg.dispatch("ftime", [0x1100, 0, 0, 0, 0, 0, 0, 0], 0, 0, 0, &mut mem);
        let after = wineglass_host::unix_time().secs;
        assert_eq!(result, Some(StubOutcome::Return(0)));
        let record = mem.read_bytes(0x1100, 16).unwrap();
        let sec = i64::from_le_bytes(record[..8].try_into().unwrap());
        assert!((before..=after).contains(&sec));
        assert!(u16::from_le_bytes(record[8..10].try_into().unwrap()) < 1000);
        assert_eq!(
            i16::from_le_bytes(record[10..12].try_into().unwrap()),
            (-wineglass_host::local_time().utc_offset_secs / 60) as i16
        );
        assert_eq!(&record[12..], &[0, 0, 0xa5, 0xa5]);
        mem.write_bytes(0x1ff8, &[0xa5; 8]).unwrap();
        for ptr in [0, 0x1ff8] {
            assert_eq!(
                reg.dispatch("ftime", [ptr, 0, 0, 0, 0, 0, 0, 0], 0, 0, 0, &mut mem),
                Some(StubOutcome::Return(u64::MAX))
            );
        }
        assert_eq!(mem.read_bytes(0x1ff8, 8).unwrap(), [0xa5; 8]);
    }

    #[test]
    fn double_sincos_stret_uses_two_fp_registers() {
        let mut reg = StubRegistry::with_builtins();
        let mut mem = GuestMemory::new();
        let mut dispatch = |radians: f64| {
            let Some(StubOutcome::ReturnRect([sin, cos, _, _])) = reg.dispatch_fp(
                "___sincos_stret",
                [2.0f64.to_bits(); 8],
                [radians.to_bits(); 8],
                0,
                0,
                0,
                [0; 31],
                &mut mem,
            ) else {
                panic!("expected Darwin double sine and cosine in d0 and d1");
            };
            (f64::from_bits(sin), f64::from_bits(cos))
        };

        let (sin, cos) = dispatch(std::f64::consts::FRAC_PI_6);
        assert!((sin - 0.5).abs() < 1e-14);
        assert!((cos - 0.866_025_403_784_438_6).abs() < 1e-14);
        let (sin, cos) = dispatch(-std::f64::consts::FRAC_PI_2);
        assert!((sin + 1.0).abs() < 1e-14 && cos.abs() < 1e-14);
        let (sin, cos) = dispatch(-0.0);
        assert_eq!((sin.to_bits(), cos), ((-0.0f64).to_bits(), 1.0));
        for invalid in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
            let (sin, cos) = dispatch(invalid);
            assert!(sin.is_nan() && cos.is_nan());
        }
    }

    #[test]
    fn scaling_math_uses_mixed_darwin_registers_and_checked_exponent_storage() {
        let mut reg = StubRegistry::with_builtins();
        let mut mem = GuestMemory::new();
        mem.map_region(0x1000, 0x100);
        mem.write_bytes(0x1040, &[0xa5; 12]).unwrap();
        let mut call = |name, arg, bits| {
            reg.dispatch_fp(name, [arg; 8], [bits; 8], 0, 0, 0, [0; 31], &mut mem)
                .unwrap_or_else(|| panic!("missing Darwin math import: {name}"))
        };

        assert_eq!(
            call("_ldexp", u64::from((-6i32) as u32), 1.5f64.to_bits()),
            StubOutcome::ReturnFloat((3.0f64 / 128.0).to_bits())
        );
        assert_eq!(
            call("_ldexp", 1074, 1),
            StubOutcome::ReturnFloat(1.0f64.to_bits())
        );
        assert_eq!(
            call("_ldexp", u64::from((-1074i32) as u32), 1.0f64.to_bits()),
            StubOutcome::ReturnFloat(1)
        );
        assert_eq!(
            call("_ldexp", i32::MAX as u64, (-0.0f64).to_bits()),
            StubOutcome::ReturnFloat((-0.0f64).to_bits())
        );
        assert_eq!(
            call("_ldexp", i32::MAX as u64, (-1.0f64).to_bits()),
            StubOutcome::ReturnFloatWithErrno {
                bits: f64::NEG_INFINITY.to_bits(),
                errno: 34
            },
        );
        assert_eq!(
            call("_ldexp", u64::from(i32::MIN as u32), (-1.0f64).to_bits()),
            StubOutcome::ReturnFloatWithErrno {
                bits: (-0.0f64).to_bits(),
                errno: 34
            },
        );
        assert_eq!(
            call("_ldexpf", 128, u64::from(1f32.to_bits())),
            StubOutcome::ReturnFloatWithErrno {
                bits: u64::from(f32::INFINITY.to_bits()),
                errno: 34
            },
        );
        let StubOutcome::ReturnFloatWithErrno { bits, errno: 14 } =
            call("_frexp", 0x10fe, 2.0f64.to_bits())
        else {
            panic!("invalid exponent storage must not write or panic");
        };
        assert!(f64::from_bits(bits).is_nan());
        let min_subnormal = 1u64;
        assert_eq!(
            call("_ldexpf", 149, min_subnormal),
            StubOutcome::ReturnFloat(u64::from(1f32.to_bits()))
        );
        assert_eq!(
            call(
                "_ldexpf",
                u64::from((-149i32) as u32),
                u64::from(1f32.to_bits())
            ),
            StubOutcome::ReturnFloat(min_subnormal)
        );
        let StubOutcome::ReturnFloat(nan) = call("_ldexp", 12, f64::NAN.to_bits()) else {
            panic!("NaN should remain a float result");
        };
        assert!(f64::from_bits(nan).is_nan());
        assert_eq!(
            call("_modf", 0x1050, (-12.75f64).to_bits()),
            StubOutcome::ReturnFloat((-0.75f64).to_bits())
        );
        assert_eq!(
            call("_modf", 0x1058, f64::NEG_INFINITY.to_bits()),
            StubOutcome::ReturnFloat((-0.0f64).to_bits())
        );
        assert_eq!(
            call("_frexp", 0x1044, (-12.0f64).to_bits()),
            StubOutcome::ReturnFloat((-0.75f64).to_bits())
        );
        for (addr, x, fraction) in [
            (0x1060, -12.75f32, -0.75f32),
            (0x1064, f32::NEG_INFINITY, -0.0),
            (0x1068, -0.0, -0.0),
        ] {
            assert_eq!(
                call("_modff", addr, u64::from(x.to_bits())),
                StubOutcome::ReturnFloat(u64::from(fraction.to_bits()))
            );
        }
        assert!(matches!(
            call("_modff", 0x10fe, 0),
            StubOutcome::ReturnFloatWithErrno { errno: 14, .. }
        ));
        assert_eq!(mem.read_u32(0x1060).unwrap(), (-12f32).to_bits());
        assert_eq!(mem.read_u32(0x1064).unwrap(), f32::NEG_INFINITY.to_bits());
        assert_eq!(mem.read_u32(0x1068).unwrap(), (-0.0f32).to_bits());
        assert_eq!(mem.read_u64(0x1050).unwrap(), (-12.0f64).to_bits());
        assert_eq!(mem.read_u64(0x1058).unwrap(), f64::NEG_INFINITY.to_bits());
        assert_eq!(mem.read_u32(0x1044).unwrap(), 4);
        assert_eq!(mem.read_bytes(0x1040, 4).unwrap(), [0xa5; 4]);
        assert_eq!(mem.read_bytes(0x1048, 4).unwrap(), [0xa5; 4]);

        let args = [0x1044; 8];
        let run = |mem: &mut GuestMemory, reg: &mut StubRegistry, raw: u64| {
            reg.dispatch_fp("_frexp", args, [raw; 8], 0, 0, 0, [0; 31], mem)
        };
        assert_eq!(
            run(&mut mem, &mut reg, 1),
            Some(StubOutcome::ReturnFloat(0.5f64.to_bits()))
        );
        assert_eq!(mem.read_u32(0x1044).unwrap() as i32, -1073);
        assert_eq!(
            run(&mut mem, &mut reg, (-0.0f64).to_bits()),
            Some(StubOutcome::ReturnFloat((-0.0f64).to_bits()))
        );
        assert_eq!(mem.read_u32(0x1044).unwrap(), 0);
    }

    #[test]
    fn exit_stub_requests_exit() {
        let mut reg = StubRegistry::with_builtins();
        let mut mem = GuestMemory::new();
        let out = reg
            .dispatch("exit", [7, 0, 0, 0, 0, 0, 0, 0], 0, 0, 0, &mut mem)
            .unwrap();
        assert_eq!(out, StubOutcome::Exit(7));
    }
}

#[cfg(test)]
#[test]
fn swift_slow_alloc_uses_guest_heap_and_alignment_masks() {
    let mut r = StubRegistry::with_builtins();
    let mut m = GuestMemory::new();
    m.map_region(HEAP_BASE, HEAP_SIZE);
    let mut call = |name: &str, args: [u64; 8]| r.dispatch(name, args, 0, 0, 0, &mut m).unwrap();
    let StubOutcome::Return(p) = call("swift_slowAlloc", [64, 63, 0, 0, 0, 0, 0, 0]) else {
        panic!("alloc")
    };
    assert_eq!(p % 64, 0);
    assert!(p >= HEAP_BASE);
    let StubOutcome::Return(q) = call("swift_slowAlloc", [1, u64::MAX, 0, 0, 0, 0, 0, 0]) else {
        panic!("default")
    };
    assert_eq!(q % 16, 0);
    assert_ne!(q, p);
    assert_eq!(
        call("swift_slowAlloc", [1, 5, 0, 0, 0, 0, 0, 0]),
        StubOutcome::Exit(134)
    );
    assert_eq!(
        call("swift_slowDealloc", [p, 64, 63, 0, 0, 0, 0, 0]),
        StubOutcome::Return(0)
    );
    assert_eq!(
        call("swift_slowDealloc", [q, 1, u64::MAX, 0, 0, 0, 0, 0]),
        StubOutcome::Return(0)
    );
}
