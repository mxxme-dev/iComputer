//! Bounded session-local writable guest directories and files. Guest paths never reach the host filesystem.
use super::*;
use std::collections::{HashMap, HashSet};
use wineglass_runtime::stubs::StubArgs;

const START: u64 = 0x4100_0000;
const LIMIT: usize = 64;
const MAX_SIZE: usize = 1024 * 1024;
const DIR_LIMIT: usize = 128;
const DIR_STREAM_LIMIT: usize = 64;
const BUNDLE_DIR_ENTRY_LIMIT: usize = 4096;
const BUNDLE_DIR_NAME_BYTES_LIMIT: usize = 1024 * 1024;
const DIRENT64_SIZE: usize = 1048;
const EEXIST: u32 = 17;
const ENOSPC: u32 = 28;
const ENOTEMPTY: u32 = 66;
const ROOTS: [&str; 4] = [
    "/home/tmp",
    "/home/Documents",
    "/home/Library",
    "/home/Library/Preferences",
];
type File = Arc<Mutex<Vec<u8>>>;

struct Handle {
    file: File,
    flags: u32,
    pos: usize,
}

// Darwin's arm64 dirent uses 64-bit inode/seek fields and a 1024-byte name.
// A directory stream owns a snapshot of immediate children and one guest buffer.
struct DirStream {
    entries: Vec<(String, bool)>,
    next: usize,
}

pub(super) struct Temp {
    files: HashMap<String, File>,
    dirs: HashSet<String>,
    handles: HashMap<u64, Handle>,
    streams: HashMap<u64, DirStream>,
}

impl Default for Temp {
    fn default() -> Self {
        Self {
            files: HashMap::new(),
            dirs: ROOTS
                .into_iter()
                .chain(["/home"])
                .map(str::to_owned)
                .collect(),
            handles: HashMap::new(),
            streams: HashMap::new(),
        }
    }
}

fn stat(mem: &mut GuestMemory, addr: u64, size: usize, directory: bool) -> StubOutcome {
    let mut record = [0; 144];
    let mode = if directory { 0o040700u16 } else { 0o100600u16 };
    record[4..6].copy_from_slice(&mode.to_le_bytes());
    record[6..8].copy_from_slice(&1u16.to_le_bytes());
    record[96..104].copy_from_slice(&(size as u64).to_le_bytes());
    if mem.write_bytes(addr, &record).is_err() {
        return fail(EFAULT);
    }
    StubOutcome::Return(0)
}

// Only the guest's own writable mounts. No path is joined to or opened on the
// host; reject traversal and platform separators even inside this namespace.
fn normalize_home(raw: &str) -> Option<Result<String, u32>> {
    let path = raw.trim_end_matches('/');
    if path != "/home"
        && !ROOTS.iter().any(|root| {
            path == *root
                || path
                    .strip_prefix(*root)
                    .is_some_and(|tail| tail.starts_with('/'))
        })
    {
        return None;
    }
    if path.contains(['\\', ':', '\0'])
        || path[1..].split('/').any(|p| matches!(p, "" | "." | ".."))
    {
        return Some(Err(EACCES));
    }
    Some(Ok(path.to_owned()))
}

impl Temp {
    fn parent_exists(&self, path: &str) -> Result<(), u32> {
        let parent = path.rsplit_once('/').map(|(p, _)| p).ok_or(ENOENT)?;
        if self.dirs.contains(parent) {
            Ok(())
        } else if self.files.contains_key(parent) {
            Err(ENOTDIR)
        } else {
            Err(ENOENT)
        }
    }

    fn open_dir(&mut self, path: &str, mem: &mut GuestMemory) -> StubOutcome {
        let error = |errno| StubOutcome::ReturnWithErrno { value: 0, errno };
        if !self.dirs.contains(path) {
            return error(if self.files.contains_key(path) {
                ENOTDIR
            } else {
                ENOENT
            });
        }
        let prefix = format!("{path}/");
        let mut children = self
            .dirs
            .iter()
            .map(|p| (p, true))
            .chain(self.files.keys().map(|p| (p, false)))
            .filter_map(|(p, directory)| {
                let name = p.strip_prefix(&prefix)?;
                if name.is_empty() || name.contains('/') || name.len() >= 1024 {
                    return None;
                }
                Some((name.to_owned(), directory))
            })
            .collect::<Vec<_>>();
        children.sort();
        self.open_entries(children, mem)
    }

    pub(super) fn open_entries(
        &mut self,
        children: Vec<(String, bool)>,
        mem: &mut GuestMemory,
    ) -> StubOutcome {
        let error = |errno| StubOutcome::ReturnWithErrno { value: 0, errno };
        if self.streams.len() >= DIR_STREAM_LIMIT {
            return error(EMFILE);
        }
        let mut entries = vec![(".".to_owned(), true), ("..".to_owned(), true)];
        entries.extend(children);
        let Some(stream) = mem.allocate_scratch(DIRENT64_SIZE as u64) else {
            return error(EMFILE);
        };
        self.streams.insert(stream, DirStream { entries, next: 0 });
        StubOutcome::Return(stream)
    }

    pub(super) fn owns_stream(&self, id: u64) -> bool {
        self.streams.contains_key(&id)
    }

    pub(super) fn dir_op(&mut self, op: &str, id: u64, mem: &mut GuestMemory) -> StubOutcome {
        if op == "closedir" {
            if self.streams.remove(&id).is_none() {
                return fail(EBADF);
            }
            mem.release_scratch(id);
            return StubOutcome::Return(0);
        }
        let error = |errno| StubOutcome::ReturnWithErrno { value: 0, errno };
        let Some(stream) = self.streams.get_mut(&id) else {
            return error(EBADF);
        };
        if op == "rewinddir" {
            stream.next = 0;
            return StubOutcome::Return(0);
        }
        let Some((name, dir)) = stream.entries.get(stream.next) else {
            return StubOutcome::Return(0);
        };
        let mut data = [0u8; DIRENT64_SIZE];
        data[..8].copy_from_slice(&((stream.next + 1) as u64).to_le_bytes());
        data[8..16].copy_from_slice(&((stream.next + 1) as u64).to_le_bytes());
        let len = (21 + name.len() + 1).next_multiple_of(4) as u16;
        data[16..18].copy_from_slice(&len.to_le_bytes());
        data[18..20].copy_from_slice(&(name.len() as u16).to_le_bytes());
        data[20] = if *dir { 4 } else { 8 };
        data[21..21 + name.len()].copy_from_slice(name.as_bytes());
        if mem.write_bytes(id, &data).is_err() {
            return error(EFAULT);
        }
        stream.next += 1;
        StubOutcome::Return(id)
    }
    fn path_op(&mut self, op: &str, path: String, arg: u64, mem: &mut GuestMemory) -> StubOutcome {
        let exists = self.files.contains_key(&path);
        let directory = self.dirs.contains(&path);
        if op == "mkdir" {
            if exists || directory {
                return fail(EEXIST);
            }
            if let Err(e) = self.parent_exists(&path) {
                return fail(e);
            }
            if self.dirs.len() >= DIR_LIMIT {
                return fail(ENOSPC);
            }
            self.dirs.insert(path);
            return StubOutcome::Return(0);
        }
        if directory {
            return match op {
                "stat" | "lstat" => stat(mem, arg, 0, true),
                "access" if arg & !u64::from(X_OK | W_OK | R_OK) == 0 => StubOutcome::Return(0),
                "rmdir" | "remove" => {
                    if path == "/home" || ROOTS.contains(&path.as_str()) {
                        return fail(EACCES);
                    }
                    let prefix = format!("{path}/");
                    if self
                        .files
                        .keys()
                        .chain(self.dirs.iter())
                        .any(|p| p.starts_with(&prefix))
                    {
                        return fail(ENOTEMPTY);
                    }
                    self.dirs.remove(&path);
                    StubOutcome::Return(0)
                }
                "open" | "unlink" => fail(EISDIR),
                _ => fail(EINVAL),
            };
        }
        if op == "open" {
            let flags = arg as u32;
            if flags & O_ACCMODE == 3 {
                return fail(EINVAL);
            }
            if flags & O_DIRECTORY != 0 {
                return fail(ENOTDIR);
            }
            if exists && flags & (O_CREAT | O_EXCL) == (O_CREAT | O_EXCL) {
                return fail(EEXIST);
            }
            if !exists && flags & O_CREAT == 0 {
                return fail(ENOENT);
            }
            if let Err(e) = self.parent_exists(&path) {
                return fail(e);
            }
            if !exists && self.files.len() >= LIMIT {
                return fail(ENOSPC);
            }
            let Some(fd) = (START..START + LIMIT as u64).find(|n| !self.handles.contains_key(n))
            else {
                return fail(EMFILE);
            };
            let file = self.files.entry(path).or_default().clone();
            if flags & O_TRUNC != 0 && flags & O_ACCMODE != 0 {
                file.lock().unwrap().clear();
            }
            self.handles.insert(
                fd,
                Handle {
                    file,
                    flags,
                    pos: 0,
                },
            );
            return StubOutcome::Return(fd);
        }
        let Some(file) = self.files.get(&path) else {
            return fail(ENOENT);
        };
        match op {
            "stat" | "lstat" => stat(mem, arg, file.lock().unwrap().len(), false),
            "access" if arg & !u64::from(X_OK | W_OK | R_OK) != 0 => fail(EINVAL),
            "access" if arg & u64::from(X_OK) != 0 => fail(EACCES),
            "access" => StubOutcome::Return(0),
            "unlink" | "remove" => {
                self.files.remove(&path);
                StubOutcome::Return(0)
            }
            "rmdir" => fail(ENOTDIR),
            _ => fail(EINVAL),
        }
    }
    fn fd_op(&mut self, op: &str, a: &StubArgs, mem: &mut GuestMemory) -> StubOutcome {
        let [fd, arg, len, ..] = a.args;
        if op == "close" {
            return if self.handles.remove(&fd).is_some() {
                StubOutcome::Return(0)
            } else {
                fail(EBADF)
            };
        }
        let Some(h) = self.handles.get_mut(&fd) else {
            return fail(EBADF);
        };
        let mut bytes = h.file.lock().unwrap();
        match op {
            "fstat" => stat(mem, arg, bytes.len(), false),
            "fsync" => StubOutcome::Return(0),
            "lseek" => {
                let base = match len {
                    0 => 0,
                    1 => h.pos,
                    2 => bytes.len(),
                    _ => return fail(EINVAL),
                };
                let Some(pos) = base.checked_add_signed(arg as isize) else {
                    return fail(EINVAL);
                };
                h.pos = pos;
                StubOutcome::Return(pos as u64)
            }
            "read" if h.flags & O_ACCMODE != 1 => {
                let n = (len as usize).min(bytes.len().saturating_sub(h.pos));
                if n == 0 {
                    return StubOutcome::Return(0);
                }
                if mem.write_bytes(arg, &bytes[h.pos..h.pos + n]).is_err() {
                    return fail(EFAULT);
                }
                h.pos += n;
                StubOutcome::Return(n as u64)
            }
            "write" if h.flags & O_ACCMODE != 0 => {
                if len == 0 {
                    return StubOutcome::Return(0);
                }
                let pos = if h.flags & O_APPEND != 0 {
                    bytes.len()
                } else {
                    h.pos
                };
                let Some(end) = pos.checked_add(len as usize).filter(|n| *n <= MAX_SIZE) else {
                    return fail(28);
                };
                let Ok(data) = mem.read_bytes(arg, len as usize) else {
                    return fail(EFAULT);
                };
                if end > bytes.len() {
                    bytes.resize(end, 0);
                }
                bytes[pos..end].copy_from_slice(&data);
                h.pos = end;
                StubOutcome::Return(len)
            }
            _ => fail(EBADF),
        }
    }
}

// Infer directory nodes from actual descendants of the immutable IPA map.
// A snapshot is bounded; never truncate a real listing and report success.
fn bundle_children(container: &AppContainer, path: &str) -> Result<Vec<(String, bool)>, u32> {
    match path_kind(container, path) {
        Some(PathKind::Directory) => {}
        Some(PathKind::File) => return Err(ENOTDIR),
        None => return Err(ENOENT),
    }
    let prefix = if path.is_empty() {
        String::new()
    } else {
        format!("{path}/")
    };
    let mut children = std::collections::BTreeMap::new();
    let mut name_bytes = 0usize;
    for (key, _) in container.files.range(prefix.clone()..) {
        let Some(tail) = key.strip_prefix(&prefix) else {
            break;
        };
        let (name, dir) = tail
            .split_once('/')
            .map_or((tail, false), |(name, _)| (name, true));
        if name.is_empty() || name.len() >= 1024 || matches!(name, "." | "..") {
            return Err(ENAMETOOLONG);
        }
        if let Some(previous) = children.get_mut(name) {
            // A valid bundle cannot store both a file and directory of the same name.
            if *previous != dir {
                return Err(EIO);
            }
        } else {
            name_bytes = name_bytes.checked_add(name.len()).ok_or(ENOSPC)?;
            if children.len() >= BUNDLE_DIR_ENTRY_LIMIT || name_bytes > BUNDLE_DIR_NAME_BYTES_LIMIT
            {
                return Err(ENOSPC);
            }
            children.insert(name.to_owned(), dir);
        }
    }
    Ok(children.into_iter().collect())
}

// Register the read-only bundle directory provider before the existing home
// overlay. Both providers use the same Darwin dirent ABI; scratch handles are
// distinct and the home overlay delegates unknown directory handles here.
pub(super) fn install_bundle(reg: &mut StubRegistry, framework: Arc<Mutex<FrameworkState>>) {
    let table = Arc::new(Mutex::new(Temp::default()));
    let streams = table.clone();
    reg.register(
        "opendir",
        stub_handler(move |a, mem, _| {
            let error = |errno| StubOutcome::ReturnWithErrno { value: 0, errno };
            let raw = match guest_path(mem, a.args[0]) {
                Ok(path) => path,
                Err(e) => return error(e),
            };
            if std::env::var_os("WINEGLASS_TRACE_FILES").is_some() {
                eprintln!("[bundle-io] {} {raw:?}", a.name);
            }
            let path = match bundle_path(raw.trim_end_matches('/')) {
                Ok(path) => path,
                Err(e) => return error(e),
            };
            let children = {
                let fw = framework.lock().unwrap();
                match fw.container.as_ref() {
                    Some(container) => bundle_children(container, path),
                    None => Err(ENOENT),
                }
            };
            match children {
                Ok(children) => streams.lock().unwrap().open_entries(children, mem),
                Err(e) => error(e),
            }
        }),
    );
    for op in ["readdir", "closedir", "rewinddir"] {
        let streams = table.clone();
        reg.register(
            op,
            stub_handler(move |a, mem, _| streams.lock().unwrap().dir_op(op, a.args[0], mem)),
        );
    }
}

pub(crate) fn install(reg: &mut StubRegistry) {
    let state = Arc::new(Mutex::new(Temp::default()));
    for symbol in [
        "open",
        "open$NOCANCEL",
        "stat",
        "lstat",
        "access",
        "unlink",
        "remove",
        "mkdir",
        "opendir",
        "readdir",
        "closedir",
        "rewinddir",
        "rmdir",
        "fstat",
        "close",
        "close$NOCANCEL",
        "read",
        "write",
        "read$NOCANCEL",
        "write$NOCANCEL",
        "lseek",
        "fsync",
    ] {
        let prior = reg.registered_handler(symbol);
        let temp = state.clone();
        let op = symbol.trim_end_matches("$NOCANCEL");
        reg.register(
            symbol,
            stub_handler(move |a, mem, out| {
                if op == "opendir" {
                    let raw = match guest_path(mem, a.args[0]) {
                        Ok(raw) => raw,
                        Err(errno) => return StubOutcome::ReturnWithErrno { value: 0, errno },
                    };
                    if let Some(path) = normalize_home(&raw) {
                        return match path {
                            Ok(path) => temp.lock().unwrap().open_dir(&path, mem),
                            Err(errno) => StubOutcome::ReturnWithErrno { value: 0, errno },
                        };
                    }
                    if let Some(handler) = &prior {
                        return handler.lock().unwrap()(a, mem, out);
                    }
                    return StubOutcome::ReturnWithErrno {
                        value: 0,
                        errno: ENOENT,
                    };
                }
                if matches!(op, "readdir" | "closedir" | "rewinddir") {
                    let mut state = temp.lock().unwrap();
                    if state.streams.contains_key(&a.args[0]) || prior.is_none() {
                        return state.dir_op(op, a.args[0], mem);
                    }
                    drop(state);
                    return prior.as_ref().unwrap().lock().unwrap()(a, mem, out);
                }
                if matches!(
                    op,
                    "open" | "stat" | "lstat" | "access" | "unlink" | "remove" | "mkdir" | "rmdir"
                ) {
                    let raw = match guest_path(mem, a.args[0]) {
                        Ok(raw) => raw,
                        Err(e) => return fail(e),
                    };
                    if let Some(path) = normalize_home(&raw) {
                        return match path {
                            Ok(path) => temp.lock().unwrap().path_op(op, path, a.args[1], mem),
                            Err(e) => fail(e),
                        };
                    }
                    if matches!(op, "mkdir" | "rmdir") {
                        return fail(if raw == "/app" || raw.starts_with("/app/") {
                            EROFS
                        } else {
                            EACCES
                        });
                    }
                } else if (START..START + LIMIT as u64).contains(&a.args[0]) {
                    return temp.lock().unwrap().fd_op(op, a, mem);
                }
                if let Some(handler) = &prior {
                    return handler.lock().unwrap()(a, mem, out);
                }
                fail(EBADF)
            }),
        );
    }
}
