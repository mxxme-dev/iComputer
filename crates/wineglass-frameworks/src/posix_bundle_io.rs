//! Read-only Darwin POSIX descriptors backed by AppContainer.files and virtual entropy devices.
//! No host path is opened, canonicalized, or used to resolve guest input.
pub(super) mod temporary;
pub(super) mod persistent_home;
use super::{AppContainer, FrameworkState};
use std::sync::{Arc, Mutex};
use wineglass_runtime::stubs::{stub_handler, StubHandler, StubOutcome, StubRegistry};
use wineglass_runtime::GuestMemory;

// Darwin values, not the host CRT flags or errno namespace.
const ENOENT: u32 = 2;
const EIO: u32 = 5;
const ESPIPE: u32 = 29;
const EBADF: u32 = 9;
const EACCES: u32 = 13;
const EFAULT: u32 = 14;
const ENOTDIR: u32 = 20;
const EISDIR: u32 = 21;
const EINVAL: u32 = 22;
const EMFILE: u32 = 24;
const EROFS: u32 = 30;
const ENAMETOOLONG: u32 = 63;
const EOVERFLOW: u32 = 84;

const O_ACCMODE: u32 = 0x0003;
const O_NONBLOCK: u32 = 0x0004;
const O_APPEND: u32 = 0x0008;
const O_NOFOLLOW: u32 = 0x0100;
const O_CREAT: u32 = 0x0200;
const O_TRUNC: u32 = 0x0400;
const O_EXCL: u32 = 0x0800;
const O_NOCTTY: u32 = 0x0002_0000;
const O_DIRECTORY: u32 = 0x0010_0000;
const O_CLOEXEC: u32 = 0x0100_0000;
const OPEN_ALLOWED: u32 = O_NONBLOCK | O_NOFOLLOW | O_NOCTTY | O_DIRECTORY | O_CLOEXEC;
const OPEN_MUTATES: u32 = O_APPEND | O_CREAT | O_TRUNC | O_EXCL;
const X_OK: u32 = 1;
const W_OK: u32 = 2;
const R_OK: u32 = 4;
const PATH_MAX: usize = 1024;
const MAX_READ: u64 = 4 * 1024 * 1024;
fn trace_io() -> bool {
    use std::sync::atomic::{AtomicUsize, Ordering};
    static N: AtomicUsize = AtomicUsize::new(0);
    std::env::var_os("WINEGLASS_TRACE_FILES").is_some() && N.fetch_add(1, Ordering::Relaxed) < 1200
}

// Keep a separate small budget for actual asset bundles so a large catalog
// cannot exhaust all diagnostics before local scenes start loading.
fn trace_resource_io(path: &str) -> bool {
    if path.ends_with(".bundle") {
        use std::sync::atomic::{AtomicUsize, Ordering};
        static N: AtomicUsize = AtomicUsize::new(0);
        std::env::var_os("WINEGLASS_TRACE_FILES").is_some()
            && N.fetch_add(1, Ordering::Relaxed) < 512
    } else {
        trace_io()
    }
}

// Separate from standard streams, FILE* handles, and the SocketTable's normal
// descriptor sequence. This range belongs only to the per-registry provider.
const FIRST_FD: i32 = 0x4000_0000;
const FD_COUNT: usize = 128;

fn fail(errno: u32) -> StubOutcome {
    StubOutcome::ReturnWithErrno {
        value: u64::MAX,
        errno,
    }
}

#[derive(Clone)]
struct Entry {
    path: String,
    offset: Arc<Mutex<u64>>,
}

#[derive(Clone)]
pub(super) struct BundleDescriptors(Arc<Mutex<[Option<Entry>; FD_COUNT]>>);

fn random_device(path: &str) -> bool {
    matches!(path, "/dev/urandom" | "/dev/random")
}

fn entropy_read(mem: &mut GuestMemory, output: u64, count: u64) -> StubOutcome {
    if count > i64::MAX as u64 {
        return fail(EINVAL);
    }
    let n = count.min(MAX_READ);
    if n == 0 {
        return StubOutcome::Return(0);
    }
    if output == 0 || !mem.is_mapped(output, n) {
        return fail(EFAULT);
    }
    let mut buffer = [0u8; 4096];
    let mut filled = 0u64;
    while filled < n {
        let chunk = (n - filled).min(buffer.len() as u64) as usize;
        if getrandom::fill(&mut buffer[..chunk]).is_err() {
            return if filled == 0 {
                fail(EIO)
            } else {
                StubOutcome::Return(filled)
            };
        }
        if mem.write_bytes(output + filled, &buffer[..chunk]).is_err() {
            return if filled == 0 {
                fail(EFAULT)
            } else {
                StubOutcome::Return(filled)
            };
        }
        filled += chunk as u64;
    }
    StubOutcome::Return(filled)
}

fn device_stat(mem: &mut GuestMemory, dst: u64) -> StubOutcome {
    let mut stat = [0u8; 144];
    stat[4..6].copy_from_slice(&0o020444u16.to_le_bytes());
    stat[6..8].copy_from_slice(&1u16.to_le_bytes());
    if mem.write_bytes(dst, &stat).is_err() {
        return fail(EFAULT);
    }
    StubOutcome::Return(0)
}

fn slot(fd: i32) -> Option<usize> {
    let index = fd.checked_sub(FIRST_FD)?;
    (0..FD_COUNT as i32)
        .contains(&index)
        .then_some(index as usize)
}

impl BundleDescriptors {
    fn new() -> Self {
        Self(Arc::new(Mutex::new(std::array::from_fn(|_| None))))
    }

    fn close(&self, fd: i32) -> Option<StubOutcome> {
        let index = slot(fd)?;
        Some(if self.0.lock().unwrap()[index].take().is_some() {
            StubOutcome::Return(0)
        } else {
            fail(EBADF)
        })
    }

    /// Keep the registry's original socket close handler. Obtain the old
    /// StubHandler before replacing it and pass that exact shared handler here.
    pub(super) fn wrap_close(&self, prior: Option<StubHandler>) -> StubHandler {
        let files = self.clone();
        stub_handler(move |a, mem, stdout| {
            if let Some(result) = files.close(a.args[0] as i32) {
                return result;
            }
            if let Some(handler) = &prior {
                return (handler.lock().unwrap())(a, mem, stdout);
            }
            fail(EBADF)
        })
    }
}

/// Install bundle open/read/lseek/access only. Wire the returned close adapter
/// before exposing the new descriptors; this function deliberately does not
/// replace the socket provider's existing close handler by itself.
pub(super) fn install(
    reg: &mut StubRegistry,
    state: Arc<Mutex<FrameworkState>>,
) -> BundleDescriptors {
    temporary::install_bundle(reg, state.clone());
    let descriptors = BundleDescriptors::new();
    let files = descriptors.clone();
    let fw = state.clone();
    let open = stub_handler(move |a, mem, _| {
        let raw = match guest_path(mem, a.args[0]) {
            Ok(raw) => raw,
            Err(error) => return fail(error),
        };
        if std::env::var_os("WINEGLASS_TRACE_FILES").is_some() {
            eprintln!("[bundle-io] {} {raw:?} flags={:#x}", a.name, a.args[1]);
        }
        let device = random_device(&raw);
        let path = if device {
            raw.as_str()
        } else {
            match bundle_path(&raw) {
                Ok(path) => path,
                Err(error) => return fail(error),
            }
        };
        let flags = a.args[1] as u32;
        let mode = flags & O_ACCMODE;
        if mode == O_ACCMODE {
            return fail(EINVAL);
        }
        if mode != 0 || flags & OPEN_MUTATES != 0 {
            return fail(EROFS);
        }
        if flags & !OPEN_ALLOWED != 0 {
            return fail(EINVAL);
        }
        if device {
            if flags & O_DIRECTORY != 0 {
                return fail(ENOTDIR);
            }
        } else {
            let fw = fw.lock().unwrap();
            let Some(container) = &fw.container else {
                return fail(ENOENT);
            };
            match path_kind(container, path) {
                Some(PathKind::Directory) => return fail(EISDIR),
                None => return fail(ENOENT),
                Some(PathKind::File) if flags & O_DIRECTORY != 0 => return fail(ENOTDIR),
                Some(PathKind::File) => {}
            }
        }
        let mut table = files.0.lock().unwrap();
        let Some(index) = table.iter().position(Option::is_none) else {
            return fail(EMFILE);
        };
        table[index] = Some(Entry {
            path: path.to_owned(),
            offset: Arc::default(),
        });
        if device {
            eprintln!("[entropy] opened virtual random device");
        }
        StubOutcome::Return((FIRST_FD as usize + index) as u64)
    });
    reg.register("open", open.clone());
    reg.register("open$NOCANCEL", open);

    let files = descriptors.clone();
    let prior = reg.registered_handler("dup");
    reg.register(
        "dup",
        stub_handler(move |a, mem, out| {
            let Some(index) = slot(a.args[0] as i32) else {
                return match &prior {
                    Some(handler) => handler.lock().unwrap()(a, mem, out),
                    None => fail(EBADF),
                };
            };
            let mut table = files.0.lock().unwrap();
            let Some(entry) = table[index].clone() else {
                return fail(EBADF);
            };
            let Some(next) = table.iter().position(Option::is_none) else {
                return fail(EMFILE);
            };
            table[next] = Some(entry);
            StubOutcome::Return(FIRST_FD as u64 + next as u64)
        }),
    );

    // Copy immutable bundle data into a private guest mapping. Reuse the
    // runtime's mapping registry so munmap still works after both FDs close.
    if let Some(prior) = reg.registered_handler("mmap") {
        let files = descriptors.clone();
        let fw = state.clone();
        reg.register(
            "mmap",
            stub_handler(move |a, mem, out| {
                let [_, len, prot, flags, fd, offset, ..] = a.args;
                let Some(index) = slot(fd as i32).filter(|_| flags & 0x1000 == 0) else {
                    return prior.lock().unwrap()(a, mem, out);
                };
                if len == 0
                    || offset % 4096 != 0
                    || flags & 0x10 != 0
                    || !matches!(flags & 3, 1 | 2)
                {
                    return fail(EINVAL);
                }
                if flags & 1 != 0 && prot & 2 != 0 {
                    return fail(EACCES);
                }
                let bytes = {
                    let fw = fw.lock().unwrap();
                    let table = files.0.lock().unwrap();
                    let Some(entry) = &table[index] else {
                        return fail(EBADF);
                    };
                    let Some(bytes) = fw.container.as_ref().and_then(|c| c.files.get(&entry.path))
                    else {
                        return fail(EBADF);
                    };
                    bytes.clone()
                };
                if offset >= bytes.len() as u64 {
                    return fail(EINVAL);
                }
                let mut request = a.clone();
                request.args = [0, len, prot, 0x1002, u64::MAX, 0, 0, 0];
                let result = prior.lock().unwrap()(&request, mem, out);
                if trace_io() {
                    eprintln!(
                        "[bundle-io] mmap fd={fd} offset={offset} len={len} total={}",
                        bytes.len()
                    );
                }
                if let StubOutcome::Return(base) = result {
                    let end = offset.saturating_add(len).min(bytes.len() as u64);
                    if mem
                        .write_bytes(base, &bytes[offset as usize..end as usize])
                        .is_err()
                    {
                        return fail(EFAULT);
                    }
                }
                result
            }),
        );
    }

    for name in ["stat", "lstat"] {
        let fw = state.clone();
        reg.register(
            name,
            stub_handler(move |a, mem, _| {
                let raw = match guest_path(mem, a.args[0]) {
                    Ok(raw) => raw,
                    Err(error) => return fail(error),
                };
                if std::env::var_os("WINEGLASS_TRACE_FILES").is_some() {
                    eprintln!("[bundle-io] {} {raw:?}", a.name);
                }
                if random_device(&raw) {
                    return device_stat(mem, a.args[1]);
                }
                let fw = fw.lock().unwrap();
                let Some(container) = &fw.container else {
                    return fail(ENOENT);
                };
                let (mode, size) = if home_directory(&raw) {
                    (0o040700u16, 0)
                } else {
                    let path = match bundle_path(&raw) {
                        Ok(path) => path,
                        Err(error) => return fail(error),
                    };
                    match path_kind(container, path) {
                        Some(PathKind::Directory) => (0o040555u16, 0),
                        Some(PathKind::File) => (0o100444u16, container.files[path].len() as u64),
                        None => return fail(ENOENT),
                    }
                };
                let mut stat = [0u8; 144];
                stat[4..6].copy_from_slice(&mode.to_le_bytes());
                stat[6..8].copy_from_slice(&1u16.to_le_bytes());
                stat[96..104].copy_from_slice(&size.to_le_bytes());
                if mem.write_bytes(a.args[1], &stat).is_err() {
                    return fail(EFAULT);
                }
                StubOutcome::Return(0)
            }),
        );
    }

    let fallback = reg.registered_handler("fstat");
    let files = descriptors.clone();
    let fw = state.clone();
    reg.register(
        "fstat",
        stub_handler(move |a, mem, out| {
            let Some(index) = slot(a.args[0] as i32) else {
                return if let Some(handler) = &fallback {
                    handler.lock().unwrap()(a, mem, out)
                } else {
                    fail(EBADF)
                };
            };
            let fw = fw.lock().unwrap();
            let table = files.0.lock().unwrap();
            let Some(entry) = table[index].as_ref() else {
                return fail(EBADF);
            };
            if random_device(&entry.path) {
                return device_stat(mem, a.args[1]);
            }
            let Some(bytes) = fw.container.as_ref().and_then(|c| c.files.get(&entry.path)) else {
                return fail(EBADF);
            };
            let mut stat = [0u8; 144];
            stat[4..6].copy_from_slice(&0o100444u16.to_le_bytes());
            stat[6..8].copy_from_slice(&1u16.to_le_bytes());
            stat[96..104].copy_from_slice(&(bytes.len() as u64).to_le_bytes());
            if mem.write_bytes(a.args[1], &stat).is_err() {
                return fail(EFAULT);
            }
            StubOutcome::Return(0)
        }),
    );

    // The bundle namespace is intentionally disjoint from TCP and stdio.
    // Preserve both previous read symbols for every non-bundle FD.
    let prior = reg.registered_handler("read");
    let prior_nocancel = reg
        .registered_handler("read$NOCANCEL")
        .or_else(|| prior.clone());
    for (name, fallback) in [("read", prior), ("read$NOCANCEL", prior_nocancel)] {
        let files = descriptors.clone();
        let fw = state.clone();
        reg.register(
            name,
            stub_handler(move |a, mem, out| {
                let Some(index) = slot(a.args[0] as i32) else {
                    return if let Some(handler) = &fallback {
                        handler.lock().unwrap()(a, mem, out)
                    } else {
                        fail(EBADF)
                    };
                };
                let fw = fw.lock().unwrap();
                let mut table = files.0.lock().unwrap();
                let Some(entry) = table[index].as_mut() else {
                    return fail(EBADF);
                };
                if random_device(&entry.path) {
                    return entropy_read(mem, a.args[1], a.args[2]);
                }
                let Some(bytes) = fw.container.as_ref().and_then(|c| c.files.get(&entry.path))
                else {
                    return fail(EBADF);
                };
                let count = a.args[2];
                if count > i64::MAX as u64 {
                    return fail(EINVAL);
                }
                let mut cursor = entry.offset.lock().unwrap();
                if count == 0 || *cursor >= bytes.len() as u64 {
                    return StubOutcome::Return(0);
                }
                let start = *cursor as usize;
                let n = count.min(MAX_READ).min((bytes.len() - start) as u64) as usize;
                let output = a.args[1];
                if output == 0 || mem.write_bytes(output, &bytes[start..start + n]).is_err() {
                    return fail(EFAULT);
                }
                *cursor += n as u64;
                if trace_resource_io(&entry.path) {
                    eprintln!(
                        "[bundle-io] read {:?} offset={start} requested={count} returned={n}",
                        entry.path
                    );
                }
                StubOutcome::Return(n as u64)
            }),
        );
    }

    let files = descriptors.clone();
    let fw = state.clone();
    reg.register(
        "lseek",
        stub_handler(move |a, _, _| {
            let Some(index) = slot(a.args[0] as i32) else {
                return fail(EBADF);
            };
            let fw = fw.lock().unwrap();
            let mut table = files.0.lock().unwrap();
            let Some(entry) = table[index].as_mut() else {
                return fail(EBADF);
            };
            if random_device(&entry.path) {
                return fail(ESPIPE);
            }
            let Some(bytes) = fw.container.as_ref().and_then(|c| c.files.get(&entry.path)) else {
                return fail(EBADF);
            };
            let mut cursor = entry.offset.lock().unwrap();
            let base = match a.args[2] as i32 {
                0 => 0,
                1 => *cursor,
                2 => bytes.len() as u64,
                _ => return fail(EINVAL),
            };
            let offset = i128::from(base) + i128::from(a.args[1] as i64);
            if offset < 0 {
                return fail(EINVAL);
            }
            if offset > i128::from(i64::MAX) {
                return fail(EOVERFLOW);
            }
            // POSIX allows seeking beyond EOF without extending a file.
            *cursor = offset as u64;
            if trace_resource_io(&entry.path) {
                eprintln!("[bundle-io] seek {:?} offset={offset}", entry.path);
            }
            StubOutcome::Return(*cursor)
        }),
    );

    reg.register(
        "access",
        stub_handler(move |a, mem, _| {
            let mode = a.args[1] as u32;
            if mode & !(X_OK | W_OK | R_OK) != 0 {
                return fail(EINVAL);
            }
            let raw = match guest_path(mem, a.args[0]) {
                Ok(raw) => raw,
                Err(error) => return fail(error),
            };
            if std::env::var_os("WINEGLASS_TRACE_FILES").is_some() {
                eprintln!("[bundle-io] {} {raw:?} flags={:#x}", a.name, a.args[1]);
            }
            if random_device(&raw) {
                return if mode & (X_OK | W_OK) != 0 {
                    fail(EACCES)
                } else {
                    StubOutcome::Return(0)
                };
            }
            if home_directory(&raw) && state.lock().unwrap().container.is_some() {
                return StubOutcome::Return(0);
            }
            let path = match bundle_path(&raw) {
                Ok(path) => path,
                Err(error) => return fail(error),
            };
            let fw = state.lock().unwrap();
            let Some(kind) = fw.container.as_ref().and_then(|c| path_kind(c, path)) else {
                return fail(ENOENT);
            };
            if mode & W_OK != 0 {
                return fail(EROFS);
            }
            if mode & X_OK != 0 && kind == PathKind::File {
                return fail(EACCES);
            }
            StubOutcome::Return(0)
        }),
    );
    descriptors
}

fn guest_path(memory: &GuestMemory, address: u64) -> Result<String, u32> {
    if address == 0 {
        return Err(EFAULT);
    }
    let mut bytes = Vec::new();
    for offset in 0..PATH_MAX {
        let at = address.checked_add(offset as u64).ok_or(EFAULT)?;
        let byte = memory.read_bytes(at, 1).map_err(|_| EFAULT)?[0];
        if byte == 0 {
            return String::from_utf8(bytes).map_err(|_| EINVAL);
        }
        bytes.push(byte);
    }
    Err(ENAMETOOLONG)
}

// These directories are created by the CLI for every app container.
fn home_directory(raw: &str) -> bool {
    matches!(
        raw.trim_end_matches('/'),
        "/home" | "/home/tmp" | "/home/Library" | "/home/Library/Preferences" | "/home/Documents"
    )
}

fn bundle_path(raw: &str) -> Result<&str, u32> {
    if raw.is_empty() {
        return Err(ENOENT);
    }
    if matches!(raw, "/app" | "/app/" | "." | "./") {
        return Ok("");
    }
    let path = if raw.starts_with('/') {
        raw.strip_prefix("/app/").ok_or(ENOENT)?
    } else {
        raw.strip_prefix("./").unwrap_or(raw)
    };
    if path.contains(['\\', ':']) || path.split('/').any(|part| matches!(part, "" | "." | "..")) {
        return Err(EACCES);
    }
    Ok(path)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum PathKind {
    File,
    Directory,
}

fn path_kind(container: &AppContainer, name: &str) -> Option<PathKind> {
    if name.is_empty() {
        return Some(PathKind::Directory);
    }
    if container.files.contains_key(name) {
        return Some(PathKind::File);
    }
    // A directory can be demonstrated by a descendant in the in-memory map.
    let prefix = format!("{name}/");
    container
        .files
        .range(prefix.clone()..)
        .next()
        .filter(|(candidate, _)| candidate.starts_with(&prefix))
        .map(|_| PathKind::Directory)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn fixture() -> (StubRegistry, GuestMemory, Arc<AtomicUsize>) {
        let mut fw = FrameworkState::new();
        fw.container = Some(AppContainer {
            landscape: false,
            hidden: false,
            id: "fixture".into(),
            root: "<unused synthetic root>".into(),
            files: BTreeMap::from([
                ("levels/one.bin".into(), Arc::new(b"abcdef".to_vec())),
                (
                    "levels/nested/child.bin".into(),
                    Arc::new(b"child".to_vec()),
                ),
                (
                    "levels/nested/deep/leaf.bin".into(),
                    Arc::new(b"leaf".to_vec()),
                ),
                ("levels/second.bin".into(), Arc::new(b"second".to_vec())),
            ]),
        });
        let mut registry = StubRegistry::with_builtins();

        let old_calls = Arc::new(AtomicUsize::new(0));
        let count = old_calls.clone();
        let old = stub_handler(move |a, _, _| {
            count.fetch_add(1, Ordering::Relaxed);
            StubOutcome::Return(a.args[0] + 1)
        });
        registry.register("fstat", old.clone());
        let descriptors = install(&mut registry, Arc::new(Mutex::new(fw)));
        registry.register("close", descriptors.wrap_close(Some(old)));
        let mut memory = GuestMemory::new();
        memory.map_region(0x1000, 0x1000);
        memory
            .write_bytes(0x1000, b"/app/levels/one.bin\0")
            .unwrap();
        memory.write_bytes(0x1100, b"levels/one.bin\0").unwrap();
        (registry, memory, old_calls)
    }

    fn call(
        r: &mut StubRegistry,
        m: &mut GuestMemory,
        symbol: &str,
        a: u64,
        b: u64,
        c: u64,
    ) -> StubOutcome {
        r.dispatch(symbol, [a, b, c, 0, 0, 0, 0, 0], 0, 0, 0, m)
            .unwrap()
    }

    #[test]
    fn virtual_random_device_reads_secure_entropy_and_preserves_fd_semantics() {
        let (mut r, mut m, _) = fixture();
        temporary::install(&mut r);
        m.write_bytes(0x1000, b"/dev/urandom\0").unwrap();
        m.write_bytes(0x1100, b"/dev/urandom/extra\0").unwrap();
        assert_eq!(call(&mut r, &mut m, "open", 0x1100, 0, 0), fail(ENOENT));
        assert_eq!(call(&mut r, &mut m, "open", 0x1000, 2, 0), fail(EROFS));
        let StubOutcome::Return(fd) = call(&mut r, &mut m, "open", 0x1000, 0, 0) else {
            panic!("entropy device open failed")
        };
        assert!(fd > 0);
        assert_eq!(
            call(&mut r, &mut m, "read", fd, 0x1500, 32),
            StubOutcome::Return(32)
        );
        assert_eq!(call(&mut r, &mut m, "read", fd, 0x1ff0, 32), fail(EFAULT));
        assert_eq!(call(&mut r, &mut m, "lseek", fd, 0, 0), fail(ESPIPE));
        assert_eq!(
            call(&mut r, &mut m, "fstat", fd, 0x1800, 0),
            StubOutcome::Return(0)
        );
        assert_eq!(m.read_u32(0x1804).unwrap() & 0xf000, 0x2000);
        let StubOutcome::Return(dup) = call(&mut r, &mut m, "dup", fd, 0, 0) else {
            panic!("dup")
        };
        assert_eq!(
            call(&mut r, &mut m, "close", fd, 0, 0),
            StubOutcome::Return(0)
        );
        assert_eq!(call(&mut r, &mut m, "read", fd, 0x1500, 32), fail(EBADF));
        assert_eq!(
            call(&mut r, &mut m, "read", dup, 0x1500, 32),
            StubOutcome::Return(32)
        );
        assert_eq!(
            call(&mut r, &mut m, "close", dup, 0, 0),
            StubOutcome::Return(0)
        );
    }

    #[test]
    fn temporary_files_are_case_sensitive_and_survive_unlink_until_close() {
        let (mut r, mut m, _) = fixture();
        temporary::install(&mut r);
        m.write_bytes(0x1000, b"/home/tmp/Test\0").unwrap();
        m.write_bytes(0x1100, b"/home/tmp/test\0").unwrap();
        m.write_bytes(0x1200, b"/home/tmp/../escape\0").unwrap();
        let flags = u64::from(O_EXCL | O_CREAT | 2);
        let StubOutcome::Return(fd) = call(&mut r, &mut m, "_open", 0x1000, flags, 0) else {
            panic!("open")
        };
        assert_eq!(call(&mut r, &mut m, "_open", 0x1000, flags, 0), fail(17));
        assert_eq!(
            call(&mut r, &mut m, "_open", 0x1200, flags, 0),
            fail(EACCES)
        );
        assert_eq!(
            call(&mut r, &mut m, "_stat", 0x1100, 0x1400, 0),
            fail(ENOENT)
        );
        assert_eq!(
            call(&mut r, &mut m, "_write", fd, 0x1000, 5),
            StubOutcome::Return(5)
        );
        assert_eq!(
            call(&mut r, &mut m, "_unlink", 0x1000, 0, 0),
            StubOutcome::Return(0)
        );
        assert_eq!(
            call(&mut r, &mut m, "_lseek", fd, 0, 0),
            StubOutcome::Return(0)
        );
        assert_eq!(
            call(&mut r, &mut m, "_read", fd, 0x1500, 5),
            StubOutcome::Return(5)
        );
        assert_eq!(m.read_bytes(0x1500, 5).unwrap(), b"/home");
        assert_eq!(
            call(&mut r, &mut m, "_close", fd, 0, 0),
            StubOutcome::Return(0)
        );
        assert_eq!(call(&mut r, &mut m, "_read", fd, 0x1500, 5), fail(EBADF));
    }

    #[test]
    fn writable_home_directories_support_real_mkdir_and_manifest_io() {
        let (mut r, mut m, _) = fixture();
        temporary::install(&mut r);
        for (addr, path) in [
            (0x1000, "/home/Documents/pregamepopups"),
            (0x1100, "/home/Documents/pregamepopups/nested"),
            (0x1200, "/home/Documents/pregamepopups/manifest.json"),
            (0x1300, "/home/Documents/../outside"),
            (0x1400, "/app/nope"),
            (0x1500, "/home/Library/Caches"),
        ] {
            m.write_bytes(addr, format!("{path}\0").as_bytes()).unwrap();
        }
        assert_eq!(
            call(&mut r, &mut m, "_mkdir", 0x1100, 0o700, 0),
            fail(ENOENT)
        );
        assert_eq!(
            call(&mut r, &mut m, "_open", 0x1200, u64::from(O_CREAT | 2), 0),
            fail(ENOENT)
        );
        assert_eq!(
            call(&mut r, &mut m, "_mkdir", 0x1000, 0o700, 0),
            StubOutcome::Return(0)
        );
        assert_eq!(call(&mut r, &mut m, "_mkdir", 0x1000, 0o700, 0), fail(17));
        assert_eq!(
            call(&mut r, &mut m, "_stat", 0x1000, 0x1700, 0),
            StubOutcome::Return(0)
        );
        assert_eq!(m.read_u32(0x1704).unwrap() & 0xf000, 0x4000);
        assert_eq!(
            call(&mut r, &mut m, "_mkdir", 0x1100, 0o700, 0),
            StubOutcome::Return(0)
        );
        assert_eq!(call(&mut r, &mut m, "_rmdir", 0x1000, 0, 0), fail(66));
        assert_eq!(
            call(&mut r, &mut m, "_rmdir", 0x1100, 0, 0),
            StubOutcome::Return(0)
        );
        assert_eq!(
            call(&mut r, &mut m, "_mkdir", 0x1300, 0o700, 0),
            fail(EACCES)
        );
        assert_eq!(
            call(&mut r, &mut m, "_mkdir", 0x1400, 0o700, 0),
            fail(EROFS)
        );
        assert_eq!(
            call(&mut r, &mut m, "_mkdir", 0x1500, 0o700, 0),
            StubOutcome::Return(0)
        );
        let StubOutcome::Return(fd) = call(
            &mut r,
            &mut m,
            "_open",
            0x1200,
            u64::from(O_CREAT | O_TRUNC | 2),
            0,
        ) else {
            panic!("manifest open");
        };
        let json = b"{\"Entries\":{}}";
        m.write_bytes(0x1800, json).unwrap();
        assert_eq!(
            call(&mut r, &mut m, "_write", fd, 0x1800, json.len() as u64),
            StubOutcome::Return(json.len() as u64)
        );
        assert_eq!(
            call(&mut r, &mut m, "_lseek", fd, 0, 0),
            StubOutcome::Return(0)
        );
        assert_eq!(
            call(&mut r, &mut m, "_read", fd, 0x1900, json.len() as u64),
            StubOutcome::Return(json.len() as u64)
        );
        assert_eq!(m.read_bytes(0x1900, json.len()).unwrap(), json);
        assert_eq!(
            call(&mut r, &mut m, "_close", fd, 0, 0),
            StubOutcome::Return(0)
        );
        assert_eq!(call(&mut r, &mut m, "_rmdir", 0x1000, 0, 0), fail(66));
        assert_eq!(
            call(&mut r, &mut m, "_unlink", 0x1200, 0, 0),
            StubOutcome::Return(0)
        );
        assert_eq!(
            call(&mut r, &mut m, "_rmdir", 0x1000, 0, 0),
            StubOutcome::Return(0)
        );
    }
    #[test]
    fn bundle_dir_stream_lists_real_direct_children_and_preserves_home_overlay() {
        let (mut r, mut m, _) = fixture();
        temporary::install(&mut r);
        for (addr, path) in [
            (0x1000, "/app/levels/"),
            (0x1100, "/app/levels/nested"),
            (0x1200, "/app/levels/one.bin"),
            (0x1300, "/app/levels/missing"),
            (0x1400, "/app/levels/../levels"),
            (0x1500, "/home/Documents"),
            (0x1600, "/app"),
        ] {
            m.write_bytes(addr, format!("{path}\0").as_bytes()).unwrap();
        }
        for (addr, errno) in [(0x1200, ENOTDIR), (0x1300, ENOENT), (0x1400, EACCES)] {
            assert_eq!(
                call(&mut r, &mut m, "_opendir", addr, 0, 0),
                StubOutcome::ReturnWithErrno { value: 0, errno }
            );
        }
        for (path, expected) in [
            (
                0x1000,
                vec![
                    (".", 4),
                    ("..", 4),
                    ("nested", 4),
                    ("one.bin", 8),
                    ("second.bin", 8),
                ],
            ),
            (
                0x1100,
                vec![(".", 4), ("..", 4), ("child.bin", 8), ("deep", 4)],
            ),
            (0x1500, vec![(".", 4), ("..", 4)]),
            (0x1600, vec![(".", 4), ("..", 4), ("levels", 4)]),
        ] {
            let StubOutcome::Return(dir) = call(&mut r, &mut m, "_opendir", path, 0, 0) else {
                panic!("opendir");
            };
            assert_ne!(dir, 0);
            for (name, dtype) in expected {
                assert_eq!(
                    call(&mut r, &mut m, "_readdir", dir, 0, 0),
                    StubOutcome::Return(dir)
                );
                let bytes = m.read_bytes(dir, 1048).unwrap();
                assert_eq!(
                    u16::from_le_bytes(bytes[18..20].try_into().unwrap()) as usize,
                    name.len()
                );
                assert_eq!(bytes[20], dtype);
                assert_eq!(&bytes[21..21 + name.len()], name.as_bytes());
                assert_eq!(bytes[21 + name.len()], 0);
            }
            assert_eq!(
                call(&mut r, &mut m, "_readdir", dir, 0, 0),
                StubOutcome::Return(0)
            );
            assert_eq!(
                call(&mut r, &mut m, "_rewinddir", dir, 0, 0),
                StubOutcome::Return(0)
            );
            assert_eq!(
                call(&mut r, &mut m, "_readdir", dir, 0, 0),
                StubOutcome::Return(dir)
            );
            assert_eq!(m.read_bytes(dir + 21, 2).unwrap(), b".\0");
            assert_eq!(
                call(&mut r, &mut m, "_closedir", dir, 0, 0),
                StubOutcome::Return(0)
            );
            assert_eq!(call(&mut r, &mut m, "_closedir", dir, 0, 0), fail(EBADF));
        }
    }

    #[test]
    fn home_dir_stream_lists_immediate_entries_with_darwin_dirent_layout() {
        let (mut r, mut m, _) = fixture();
        temporary::install(&mut r);
        for (addr, path) in [
            (0x1000, "/home/Documents"),
            (0x1100, "/home/Documents/pregamepopups"),
            (0x1200, "/home/Documents/pregamepopups/manifest.json"),
            (0x1300, "/home/Documents/missing"),
            (0x1400, "/home/Documents/pregamepopups/nested"),
        ] {
            m.write_bytes(addr, format!("{path}\0").as_bytes()).unwrap();
        }
        assert_eq!(
            call(&mut r, &mut m, "_mkdir", 0x1100, 0o700, 0),
            StubOutcome::Return(0)
        );
        assert_eq!(
            call(&mut r, &mut m, "_mkdir", 0x1400, 0o700, 0),
            StubOutcome::Return(0)
        );
        let StubOutcome::Return(fd) =
            call(&mut r, &mut m, "_open", 0x1200, u64::from(O_CREAT | 2), 0)
        else {
            panic!("manifest open");
        };
        assert_eq!(
            call(&mut r, &mut m, "_close", fd, 0, 0),
            StubOutcome::Return(0)
        );
        assert_eq!(
            call(&mut r, &mut m, "_opendir", 0x1300, 0, 0),
            StubOutcome::ReturnWithErrno {
                value: 0,
                errno: ENOENT
            }
        );
        assert_eq!(
            call(&mut r, &mut m, "_opendir", 0x1200, 0, 0),
            StubOutcome::ReturnWithErrno {
                value: 0,
                errno: ENOTDIR
            }
        );
        for (path, expected) in [
            (0x1000, vec![(".", 4), ("..", 4), ("pregamepopups", 4)]),
            (
                0x1100,
                vec![(".", 4), ("..", 4), ("manifest.json", 8), ("nested", 4)],
            ),
        ] {
            let StubOutcome::Return(dir) = call(&mut r, &mut m, "_opendir", path, 0, 0) else {
                panic!("opendir");
            };
            assert_ne!(dir, 0);
            for (name, dtype) in expected {
                assert_eq!(
                    call(&mut r, &mut m, "_readdir", dir, 0, 0),
                    StubOutcome::Return(dir)
                );
                let bytes = m.read_bytes(dir, 1048).unwrap();
                assert_eq!(
                    u16::from_le_bytes(bytes[18..20].try_into().unwrap()) as usize,
                    name.len()
                );
                assert_eq!(bytes[20], dtype);
                assert_eq!(&bytes[21..21 + name.len()], name.as_bytes());
                assert_eq!(bytes[21 + name.len()], 0);
            }
            assert_eq!(
                call(&mut r, &mut m, "_readdir", dir, 0, 0),
                StubOutcome::Return(0)
            );
            assert_eq!(
                call(&mut r, &mut m, "_rewinddir", dir, 0, 0),
                StubOutcome::Return(0)
            );
            assert_eq!(
                call(&mut r, &mut m, "_readdir", dir, 0, 0),
                StubOutcome::Return(dir)
            );
            assert_eq!(
                call(&mut r, &mut m, "_closedir", dir, 0, 0),
                StubOutcome::Return(0)
            );
            assert!(!m.is_mapped(dir, 1048));
            assert_eq!(
                call(&mut r, &mut m, "_readdir", dir, 0, 0),
                StubOutcome::ReturnWithErrno {
                    value: 0,
                    errno: EBADF
                }
            );
        }
    }
    #[test]
    fn stat_reports_bundle_files_directories_and_missing_entries() {
        let (mut r, mut m, _) = fixture();
        assert_eq!(
            call(&mut r, &mut m, "_stat", 0x1000, 0x1200, 0),
            StubOutcome::Return(0)
        );
        assert_eq!(m.read_u64(0x1260).unwrap(), 6);
        m.write_bytes(0x1000, b"/app/levels\0").unwrap();
        assert_eq!(
            call(&mut r, &mut m, "_lstat", 0x1000, 0x1200, 0),
            StubOutcome::Return(0)
        );
        assert_eq!(m.read_u32(0x1204).unwrap() & 0xf000, 0x4000);
        m.write_bytes(0x1000, b"/app/levels/missing\0").unwrap();
        assert_eq!(
            call(&mut r, &mut m, "_stat", 0x1000, 0x1200, 0),
            fail(ENOENT)
        );
    }

    #[test]
    fn duplicate_shares_cursor_and_mapping_outlives_both_descriptors() {
        let (mut r, mut m, _) = fixture();
        let fd = FIRST_FD as u64;
        assert_eq!(
            call(&mut r, &mut m, "_open", 0x1000, 0, 0),
            StubOutcome::Return(fd)
        );
        assert_eq!(
            call(&mut r, &mut m, "_dup", fd, 0, 0),
            StubOutcome::Return(fd + 1)
        );
        call(&mut r, &mut m, "_read", fd, 0x1200, 2);
        call(&mut r, &mut m, "_close", fd, 0, 0);
        call(&mut r, &mut m, "_read", fd + 1, 0x1200, 2);
        assert_eq!(m.read_bytes(0x1200, 2).unwrap(), b"cd");
        let args = [0, 6, 1, 2, fd + 1, 0, 0, 0];
        let Some(StubOutcome::Return(ptr)) = r.dispatch("_mmap", args, 0, 0, 0, &mut m) else {
            panic!("mapping failed")
        };
        call(&mut r, &mut m, "_close", fd + 1, 0, 0);
        assert_eq!(m.read_bytes(ptr, 6).unwrap(), b"abcdef");
        assert_eq!(
            call(&mut r, &mut m, "_munmap", ptr, 6, 0),
            StubOutcome::Return(0)
        );
        assert!(!m.is_mapped(ptr, 1));
    }

    #[test]
    fn bundle_fstat_reports_size_and_preserves_other_descriptor_handlers() {
        let (mut r, mut m, old_calls) = fixture();
        let fd = FIRST_FD as u64;
        assert_eq!(
            call(&mut r, &mut m, "_fstat", 7, 0x1200, 0),
            StubOutcome::Return(8)
        );
        assert_eq!(old_calls.load(Ordering::Relaxed), 1);
        assert_eq!(
            call(&mut r, &mut m, "_open", 0x1000, 0, 0),
            StubOutcome::Return(fd)
        );
        assert_eq!(
            call(&mut r, &mut m, "_fstat", fd, 0x1200, 0),
            StubOutcome::Return(0)
        );
        assert_eq!(m.read_u64(0x1200 + 96).unwrap(), 6);
        assert_eq!(m.read_bytes(0x1200 + 4, 4).unwrap(), [0x24, 0x81, 1, 0]);
        assert_eq!(call(&mut r, &mut m, "_fstat", fd, 0x3000, 0), fail(EFAULT));
        assert_eq!(
            call(&mut r, &mut m, "_close", fd, 0, 0),
            StubOutcome::Return(0)
        );
        assert_eq!(call(&mut r, &mut m, "_fstat", fd, 0x1200, 0), fail(EBADF));
        assert_eq!(old_calls.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn read_seek_fault_and_close_preserve_fd_ownership() {
        let (mut r, mut m, old_calls) = fixture();
        let fd = FIRST_FD as u64;
        assert_eq!(
            call(&mut r, &mut m, "_open", 0x1000, 0, 0),
            StubOutcome::Return(fd)
        );
        assert_eq!(
            call(&mut r, &mut m, "_open$NOCANCEL", 0x1100, 0, 0),
            StubOutcome::Return(fd + 1)
        );
        assert_eq!(
            call(&mut r, &mut m, "_read", fd, 0x1200, 2),
            StubOutcome::Return(2)
        );
        assert_eq!(m.read_bytes(0x1200, 2).unwrap(), b"ab");
        assert_eq!(call(&mut r, &mut m, "_read", fd, 0x3000, 2), fail(EFAULT));
        assert_eq!(
            call(&mut r, &mut m, "_read$NOCANCEL", fd, 0x1200, 2),
            StubOutcome::Return(2)
        );
        assert_eq!(m.read_bytes(0x1200, 2).unwrap(), b"cd");
        assert_eq!(
            call(&mut r, &mut m, "_lseek", fd, (-2i64) as u64, 2),
            StubOutcome::Return(4)
        );
        assert_eq!(
            call(&mut r, &mut m, "_read", fd, 0x1200, 5),
            StubOutcome::Return(2)
        );
        assert_eq!(m.read_bytes(0x1200, 2).unwrap(), b"ef");
        assert_eq!(
            call(&mut r, &mut m, "_read", fd + 1, 0x1200, 1),
            StubOutcome::Return(1)
        );
        assert_eq!(m.read_bytes(0x1200, 1).unwrap(), b"a");
        assert_eq!(
            call(&mut r, &mut m, "_lseek", fd, 999, 0),
            StubOutcome::Return(999)
        );
        assert_eq!(
            call(&mut r, &mut m, "_read", fd, 0, 7),
            StubOutcome::Return(0)
        );
        assert_eq!(
            call(&mut r, &mut m, "_lseek", fd, (-1i64) as u64, 0),
            fail(EINVAL)
        );
        assert_eq!(
            call(&mut r, &mut m, "_lseek", fd, i64::MAX as u64, 2),
            fail(EOVERFLOW)
        );
        assert_eq!(
            call(&mut r, &mut m, "_close", fd, 0, 0),
            StubOutcome::Return(0)
        );
        assert_eq!(call(&mut r, &mut m, "_close", fd, 0, 0), fail(EBADF));
        assert_eq!(call(&mut r, &mut m, "_read", fd, 0x1200, 1), fail(EBADF));
        assert_eq!(old_calls.load(Ordering::Relaxed), 0);
        assert_eq!(
            call(&mut r, &mut m, "_close", 100, 0, 0),
            StubOutcome::Return(101)
        );
        assert_eq!(old_calls.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn installed_framework_preserves_owned_offline_tcp_read_and_close() {
        use wineglass_host::net::{BoundedTcp, TcpAccess};
        use wineglass_runtime::stubs::install_guest_tcp;

        let mut reg = StubRegistry::with_builtins();
        install_guest_tcp(&mut reg, BoundedTcp::new(TcpAccess::Offline));
        super::super::install_framework_stubs(
            &mut reg,
            Arc::new(Mutex::new(FrameworkState::new())),
        );
        let mut mem = GuestMemory::new();
        mem.map_region(0x1000, 0x1000);
        let StubOutcome::Return(fd) = call(&mut reg, &mut mem, "socket", 2, 1, 0) else {
            panic!("owned socket could not be allocated");
        };
        assert_eq!(
            call(&mut reg, &mut mem, "fcntl", fd, 4, u64::from(O_NONBLOCK)),
            StubOutcome::Return(0)
        );
        for name in ["_read", "_read$NOCANCEL"] {
            // The owned live socket is offline/unconnected, not an unknown
            // bundle handle. Its provider's ENOTCONN passes through.
            assert_eq!(call(&mut reg, &mut mem, name, fd, 0x1080, 1), fail(57));
        }
        assert_eq!(
            call(&mut reg, &mut mem, "_close", fd, 0, 0),
            StubOutcome::Return(0)
        );
        assert_eq!(
            call(&mut reg, &mut mem, "_read", fd, 0x1080, 1),
            fail(EBADF)
        );
        assert_eq!(
            call(&mut reg, &mut mem, "_read", 999, 0x1080, 1),
            fail(EBADF)
        );
    }

    #[test]
    fn validates_exact_paths_modes_and_virtual_access() {
        let (mut r, mut m, _) = fixture();
        for (name, errno) in [
            ("/outside/levels/one.bin", ENOENT),
            ("/app/../levels/one.bin", EACCES),
            ("/app//levels/one.bin", EACCES),
            ("levels\\one.bin", EACCES),
            ("levels/ONE.bin", ENOENT),
        ] {
            let raw = format!("{name}\0");
            m.write_bytes(0x1200, raw.as_bytes()).unwrap();
            assert_eq!(call(&mut r, &mut m, "_open", 0x1200, 0, 0), fail(errno));
        }
        assert_eq!(call(&mut r, &mut m, "_open", 0, 0, 0), fail(EFAULT));
        assert_eq!(call(&mut r, &mut m, "_open", 0x1000, 1, 0), fail(EROFS));
        assert_eq!(
            call(&mut r, &mut m, "_open", 0x1000, u64::from(O_CREAT), 0),
            fail(EROFS)
        );
        assert_eq!(
            call(&mut r, &mut m, "_access", 0x1000, u64::from(R_OK), 0),
            StubOutcome::Return(0)
        );
        assert_eq!(
            call(&mut r, &mut m, "_access", 0x1000, u64::from(W_OK), 0),
            fail(EROFS)
        );
        assert_eq!(
            call(&mut r, &mut m, "_access", 0x1000, u64::from(X_OK), 0),
            fail(EACCES)
        );
        m.write_bytes(0x1200, b"/app/levels\0").unwrap();
        assert_eq!(
            call(&mut r, &mut m, "_access", 0x1200, u64::from(X_OK), 0),
            StubOutcome::Return(0)
        );
        assert_eq!(call(&mut r, &mut m, "_open", 0x1200, 0, 0), fail(EISDIR));
        m.write_bytes(0x1400, &[b'x'; PATH_MAX]).unwrap();
        assert_eq!(
            call(&mut r, &mut m, "_open", 0x1400, 0, 0),
            fail(ENAMETOOLONG)
        );
    }

    #[test]
    fn descriptors_are_bounded_reusable_and_private_to_each_registry() {
        let (mut r, mut m, _) = fixture();
        for index in 0..FD_COUNT {
            assert_eq!(
                call(&mut r, &mut m, "_open", 0x1000, 0, 0),
                StubOutcome::Return(FIRST_FD as u64 + index as u64)
            );
        }
        assert_eq!(call(&mut r, &mut m, "_open", 0x1000, 0, 0), fail(EMFILE));
        let (mut other, mut other_mem, _) = fixture();
        assert_eq!(
            call(
                &mut other,
                &mut other_mem,
                "_read",
                FIRST_FD as u64,
                0x1200,
                1
            ),
            fail(EBADF)
        );
        assert_eq!(
            call(&mut r, &mut m, "_close", FIRST_FD as u64, 0, 0),
            StubOutcome::Return(0)
        );
        assert_eq!(
            call(&mut r, &mut m, "_open", 0x1000, 0, 0),
            StubOutcome::Return(FIRST_FD as u64)
        );
    }
}
