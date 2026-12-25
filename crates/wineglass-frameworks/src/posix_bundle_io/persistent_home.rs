//! Persistent POSIX Documents/Library, rooted strictly at the installed app container.
//! Temporary and cache namespaces retain their existing volatility.
use super::{temporary::Temp, *};
use std::{
    collections::HashMap,
    fs::{self, File, Metadata, OpenOptions},
    io::{self, Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
};
use wineglass_runtime::stubs::StubArgs;
const FD_BASE: u64 = 0x4200_0000;
const FD_LIMIT: u64 = 128;
const MAX_FILE: u64 = 128 * 1024 * 1024;
const EEXIST: u32 = 17;
const EXDEV: u32 = 18;
const ENOSPC: u32 = 28;
const ENOTEMPTY: u32 = 66;
const EFBIG: u32 = 27;
const O_SYNC: u32 = 0x80;
const O_DSYNC: u32 = 0x0040_0000;

fn errno(e: io::Error) -> u32 {
    use io::ErrorKind::*;
    match e.kind() {
        NotFound => ENOENT,
        PermissionDenied => EACCES,
        AlreadyExists => EEXIST,
        InvalidInput | InvalidData => EINVAL,
        NotADirectory => ENOTDIR,
        IsADirectory => EISDIR,
        DirectoryNotEmpty => ENOTEMPTY,
        StorageFull => ENOSPC,
        FileTooLarge => EFBIG,
        ReadOnlyFilesystem => EROFS,
        CrossesDevices => EXDEV,
        _ => EIO,
    }
}
fn library_or_documents(raw: &str) -> bool {
    let path = raw.strip_prefix("/home/").unwrap_or("");
    let root = path.split('/').next().unwrap_or("");
    matches!(root, "Documents" | "Library")
        && !(path == "Library/Caches" || path.starts_with("Library/Caches/"))
}
fn valid_component(name: &str) -> bool {
    if name.is_empty()
        || matches!(name, "." | "..")
        || name.ends_with(['.', ' '])
        || name
            .chars()
            .any(|c| c.is_control() || "\\:<>\"|?*".contains(c))
    {
        return false;
    }
    let base = name
        .split('.')
        .next()
        .unwrap_or("")
        .trim_end()
        .to_ascii_uppercase();
    if matches!(
        base.as_str(),
        "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
    ) {
        return false;
    }
    !["COM", "LPT"].into_iter().any(|prefix| {
        base.strip_prefix(prefix).is_some_and(|x| {
            matches!(
                x,
                "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³"
            )
        })
    })
}
fn unsafe_node(meta: &Metadata) -> bool {
    if meta.file_type().is_symlink() || !(meta.is_file() || meta.is_dir()) {
        return true;
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if meta.file_attributes() & 0x400 != 0 {
            return true;
        } // all reparse points, including junctions
    }
    false
}
// Check the exact on-disk spelling before accepting a path; on Windows an
// alternate case or 8.3 alias may resolve to an existing file despite not being
// an actual directory entry. Never accept those aliases as new paths.
fn exact_child(
    parent: &Path,
    name: &str,
    missing_ok: bool,
) -> Result<(PathBuf, Option<Metadata>), u32> {
    let target = parent.join(name);
    let exact = fs::read_dir(parent)
        .map_err(errno)?
        .try_fold(false, |found, item| {
            let entry = item.map_err(errno)?;
            Ok::<_, u32>(found || entry.file_name() == std::ffi::OsStr::new(name))
        })?;
    match fs::symlink_metadata(&target) {
        Ok(meta) if exact && !unsafe_node(&meta) => Ok((target, Some(meta))),
        Ok(_) => Err(EACCES),
        Err(e) if e.kind() == io::ErrorKind::NotFound && missing_ok && !exact => Ok((target, None)),
        Err(e) => Err(errno(e)),
    }
}
fn resolve(root: &Path, raw: &str, missing_leaf: bool) -> Result<(PathBuf, Option<Metadata>), u32> {
    if !library_or_documents(raw) {
        return Err(EACCES);
    }
    let path = raw
        .strip_prefix("/home/")
        .ok_or(EACCES)?
        .trim_end_matches('/');
    let parts: Vec<_> = path.split('/').collect();
    if parts.len() > 64 || parts.iter().any(|name| !valid_component(name)) {
        return Err(EACCES);
    }
    let root_meta = fs::symlink_metadata(root).map_err(errno)?;
    if unsafe_node(&root_meta) || !root_meta.is_dir() {
        return Err(EACCES);
    }
    let root = root.canonicalize().map_err(errno)?;
    let mut parent = root.clone();
    for (i, name) in parts.iter().enumerate() {
        let final_part = i + 1 == parts.len();
        let (target, meta) = exact_child(&parent, name, final_part && missing_leaf)?;
        if let Some(ref m) = meta {
            if !target.canonicalize().map_err(errno)?.starts_with(&root) {
                return Err(EACCES);
            }
            if !final_part && !m.is_dir() {
                return Err(ENOTDIR);
            }
        }
        if final_part {
            return Ok((target, meta));
        }
        parent = target;
    }
    Err(EACCES)
}
fn stat(mem: &mut GuestMemory, out: u64, meta: &Metadata) -> StubOutcome {
    let mut record = [0u8; 144];
    let mode = if meta.is_dir() {
        0o040700u16
    } else {
        0o100600u16
    };
    record[4..6].copy_from_slice(&mode.to_le_bytes());
    record[6..8].copy_from_slice(&1u16.to_le_bytes());
    let size = if meta.is_file() { meta.len() } else { 0 };
    record[96..104].copy_from_slice(&size.to_le_bytes());
    for (offset, t) in [
        (32, meta.accessed()),
        (48, meta.modified()),
        (80, meta.created()),
    ] {
        if let Ok(t) = t {
            if let Ok(d) = t.duration_since(std::time::UNIX_EPOCH) {
                record[offset..offset + 8].copy_from_slice(&d.as_secs().to_le_bytes());
                record[offset + 8..offset + 16]
                    .copy_from_slice(&(d.subsec_nanos() as u64).to_le_bytes());
            }
        }
    }
    if mem.write_bytes(out, &record).is_err() {
        fail(EFAULT)
    } else {
        StubOutcome::Return(0)
    }
}
#[derive(Clone)]
struct Handle {
    file: Arc<Mutex<File>>,
    flags: u32,
}
#[derive(Default)]
struct Table {
    handles: HashMap<u64, Handle>,
    dirs: Temp,
}
impl Table {
    fn free_fd(&self) -> Option<u64> {
        (FD_BASE..FD_BASE + FD_LIMIT).find(|n| !self.handles.contains_key(n))
    }
    fn open(&mut self, path: &Path, meta: Option<&Metadata>, flags: u32) -> StubOutcome {
        let mode = flags & O_ACCMODE;
        if mode == 3
            || flags & !(OPEN_ALLOWED | OPEN_MUTATES | O_ACCMODE | O_SYNC | O_DSYNC) != 0
            || (flags & O_TRUNC != 0 && mode == 0)
        {
            return fail(EINVAL);
        }
        if meta.is_some_and(Metadata::is_dir) {
            return fail(EISDIR);
        }
        if flags & O_DIRECTORY != 0 {
            return fail(ENOTDIR);
        }
        let Some(fd) = self.free_fd() else {
            return fail(EMFILE);
        };
        let mut opts = OpenOptions::new();
        opts.read(mode != 1)
            .write(mode != 0 || flags & O_CREAT != 0)
            .append(flags & O_APPEND != 0 && mode != 0)
            .truncate(flags & O_TRUNC != 0);
        if flags & O_CREAT != 0 {
            if flags & O_EXCL != 0 {
                opts.create_new(true);
            } else {
                opts.create(true);
            }
        }
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;
            opts.custom_flags(0x0020_0000);
        } // OPEN_REPARSE_POINT
        match opts.open(path) {
            Ok(file) => {
                if file.metadata().map_or(true, |m| unsafe_node(&m)) {
                    return fail(EACCES);
                }
                self.handles.insert(
                    fd,
                    Handle {
                        file: Arc::new(Mutex::new(file)),
                        flags,
                    },
                );
                StubOutcome::Return(fd)
            }
            Err(e) => fail(errno(e)),
        }
    }
    fn fd(&mut self, op: &str, a: &StubArgs, mem: &mut GuestMemory) -> StubOutcome {
        let [fd, arg, len, ..] = a.args;
        if op == "close" {
            return if self.handles.remove(&fd).is_some() {
                StubOutcome::Return(0)
            } else {
                fail(EBADF)
            };
        }
        let Some(h) = self.handles.get(&fd).cloned() else {
            return fail(EBADF);
        };
        if op == "dup" {
            let Some(next) = self.free_fd() else {
                return fail(EMFILE);
            };
            self.handles.insert(next, h);
            return StubOutcome::Return(next);
        }
        let mut f = h.file.lock().unwrap();
        let mode = h.flags & O_ACCMODE;
        let result = match op {
            "fstat" => {
                return match f.metadata() {
                    Ok(m) => stat(mem, arg, &m),
                    Err(e) => fail(errno(e)),
                }
            }
            "fsync" => f.sync_all().map(|_| 0),
            "ftruncate" if mode != 0 => {
                if arg > MAX_FILE {
                    return fail(EFBIG);
                }
                f.set_len(arg).map(|_| 0)
            }
            "lseek" => {
                let offset = arg as i64;
                let from = match len {
                    0 if offset >= 0 => SeekFrom::Start(arg),
                    1 => SeekFrom::Current(offset),
                    2 => SeekFrom::End(offset),
                    _ => return fail(EINVAL),
                };
                f.seek(from)
            }
            "read" if mode != 1 => {
                // A regular file can return fewer bytes than requested at EOF.
                // Like the bundle/volatile providers, check the guest destination
                // against the actual bytes that can be copied, not unused tail
                // capacity beyond EOF. Preserve the cursor if guest copy fails.
                if len > i64::MAX as u64 {
                    return fail(EINVAL);
                }
                let requested = len.min(MAX_READ);
                if requested == 0 {
                    return StubOutcome::Return(0);
                }
                let pos = match f.stream_position() {
                    Ok(pos) => pos,
                    Err(e) => return fail(errno(e)),
                };
                let available = match f.metadata() {
                    Ok(m) => m.len().saturating_sub(pos),
                    Err(e) => return fail(errno(e)),
                };
                let size = requested.min(available);
                if size == 0 {
                    return StubOutcome::Return(0);
                }
                let mapped = arg != 0 && mem.is_mapped(arg, size);
                if std::env::var_os("WINEGLASS_TRACE_FILES").is_some() {
                    eprintln!("[persistent-home] read requested={requested} available={available} size={size} mapped={mapped}");
                }
                if !mapped {
                    return fail(EFAULT);
                }
                let mut data = vec![0; size as usize];
                return match f.read(&mut data) {
                    Ok(n) if mem.write_bytes(arg, &data[..n]).is_ok() => {
                        StubOutcome::Return(n as u64)
                    }
                    Ok(_) => {
                        let _ = f.seek(SeekFrom::Start(pos));
                        fail(EFAULT)
                    }
                    Err(e) => {
                        if std::env::var_os("WINEGLASS_TRACE_FILES").is_some() {
                            eprintln!(
                                "[persistent-home] host-read-error host_code={:?}",
                                e.raw_os_error()
                            );
                        }
                        fail(errno(e))
                    }
                };
            }
            "write" if mode != 0 => {
                let size = len.min(MAX_READ);
                if size == 0 {
                    return StubOutcome::Return(0);
                }
                let Ok(data) = mem.read_bytes(arg, size as usize) else {
                    return fail(EFAULT);
                };
                let pos = if h.flags & O_APPEND != 0 {
                    f.metadata().map(|m| m.len())
                } else {
                    f.stream_position()
                };
                let pos = match pos {
                    Ok(p) => p,
                    Err(e) => return fail(errno(e)),
                };
                if pos.checked_add(size).is_none_or(|end| end > MAX_FILE) {
                    return fail(EFBIG);
                }
                match f.write(&data) {
                    Ok(n) => {
                        if h.flags & (O_SYNC | O_DSYNC) != 0 {
                            if let Err(e) = f.sync_data() {
                                return fail(errno(e));
                            }
                        }
                        Ok(n as u64)
                    }
                    Err(e) => Err(e),
                }
            }
            _ => return fail(EBADF),
        };
        match result {
            Ok(n) => StubOutcome::Return(n),
            Err(e) => fail(errno(e)),
        }
    }
}
fn open_dir(table: &mut Table, path: &Path, meta: &Metadata, mem: &mut GuestMemory) -> StubOutcome {
    let error = |errno| StubOutcome::ReturnWithErrno { value: 0, errno };
    if !meta.is_dir() {
        return error(ENOTDIR);
    }
    let list = match fs::read_dir(path) {
        Ok(x) => x,
        Err(e) => return error(errno(e)),
    };
    let mut children = Vec::new();
    let mut bytes = 0usize;
    for child in list {
        let child = match child {
            Ok(x) => x,
            Err(e) => return error(errno(e)),
        };
        let name = match child.file_name().into_string() {
            Ok(x) => x,
            Err(_) => return error(EACCES),
        };
        let m = match fs::symlink_metadata(child.path()) {
            Ok(m) => m,
            Err(e) => return error(errno(e)),
        };
        if unsafe_node(&m) || !valid_component(&name) || name.len() >= 1024 {
            return error(EACCES);
        }
        bytes += name.len();
        if children.len() >= 4096 || bytes > 1024 * 1024 {
            return error(ENOSPC);
        }
        children.push((name, m.is_dir()));
    }
    children.sort();
    table.dirs.open_entries(children, mem)
}
fn root(framework: &Arc<Mutex<FrameworkState>>) -> Option<PathBuf> {
    framework
        .lock()
        .unwrap()
        .container
        .as_ref()
        .map(|c| c.root.clone())
}
fn path_op(
    table: &mut Table,
    op: &str,
    root: &Path,
    raw: &str,
    a: &StubArgs,
    mem: &mut GuestMemory,
) -> StubOutcome {
    let err = |e| {
        if op == "opendir" {
            StubOutcome::ReturnWithErrno { value: 0, errno: e }
        } else {
            fail(e)
        }
    };
    let allow_missing =
        matches!(op, "mkdir" | "open") && (op == "mkdir" || a.args[1] as u32 & O_CREAT != 0);
    let (path, meta) = match resolve(root, raw, allow_missing) {
        Ok(x) => x,
        Err(e) => return err(e),
    };
    let protected_root = matches!(
        raw.trim_end_matches('/'),
        "/home/Documents" | "/home/Library"
    );
    let result = match op {
        "open" => return table.open(&path, meta.as_ref(), a.args[1] as u32),
        "mkdir" => fs::create_dir(&path),
        "stat" | "lstat" => return stat(mem, a.args[1], meta.as_ref().unwrap()),
        "opendir" => return open_dir(table, &path, meta.as_ref().unwrap(), mem),
        "access" => {
            let mode = a.args[1] as u32;
            let m = meta.as_ref().unwrap();
            return if mode & !(X_OK | W_OK | R_OK) != 0 {
                fail(EINVAL)
            } else if mode & W_OK != 0 && m.permissions().readonly()
                || mode & X_OK != 0 && m.is_file()
            {
                fail(EACCES)
            } else {
                StubOutcome::Return(0)
            };
        }
        "unlink" | "remove" | "rmdir" => {
            if protected_root {
                return fail(EACCES);
            }
            let m = meta.as_ref().unwrap();
            match (op, m.is_dir()) {
                ("unlink", true) => return fail(EISDIR),
                ("rmdir", false) => return fail(ENOTDIR),
                (_, true) => fs::remove_dir(&path),
                (_, false) => fs::remove_file(&path),
            }
        }
        _ => return fail(EINVAL),
    };
    match result {
        Ok(()) => StubOutcome::Return(0),
        Err(e) => fail(errno(e)),
    }
}
pub(crate) fn install(reg: &mut StubRegistry, framework: Arc<Mutex<FrameworkState>>) {
    let table = Arc::new(Mutex::new(Table::default()));
    for name in [
        "open",
        "open$NOCANCEL",
        "stat",
        "lstat",
        "access",
        "mkdir",
        "unlink",
        "remove",
        "rmdir",
        "rename",
        "opendir",
        "readdir",
        "closedir",
        "rewinddir",
        "read",
        "read$NOCANCEL",
        "write",
        "write$NOCANCEL",
        "close",
        "close$NOCANCEL",
        "fstat",
        "lseek",
        "fsync",
        "ftruncate",
        "dup",
    ] {
        let prior = reg.registered_handler(name);
        let op = name.trim_end_matches("$NOCANCEL");
        let table = table.clone();
        let framework = framework.clone();
        reg.register(
            name,
            stub_handler(move |a, mem, out| {
                let fallback = |a: &StubArgs, mem: &mut GuestMemory, out: &mut Vec<u8>| {
                    if let Some(h) = &prior {
                        h.lock().unwrap()(a, mem, out)
                    } else {
                        fail(EBADF)
                    }
                };
                if matches!(op, "readdir" | "closedir" | "rewinddir") {
                    let mut t = table.lock().unwrap();
                    if t.dirs.owns_stream(a.args[0]) {
                        return t.dirs.dir_op(op, a.args[0], mem);
                    }
                    drop(t);
                    return fallback(a, mem, out);
                }
                if (FD_BASE..FD_BASE + FD_LIMIT).contains(&a.args[0])
                    && matches!(
                        op,
                        "read"
                            | "write"
                            | "close"
                            | "fstat"
                            | "lseek"
                            | "fsync"
                            | "ftruncate"
                            | "dup"
                    )
                {
                    let result = table.lock().unwrap().fd(op, a, mem);
                    if std::env::var_os("WINEGLASS_TRACE_FILES").is_some() {
                        match &result {
                            StubOutcome::Return(n) => eprintln!(
                                "[persistent-home] fd-op={op} fd={:#x} count={} result={n}",
                                a.args[0], a.args[2]
                            ),
                            StubOutcome::ReturnWithErrno { errno, .. } => eprintln!(
                                "[persistent-home] fd-op={op} fd={:#x} count={} errno={errno}",
                                a.args[0], a.args[2]
                            ),
                            _ => eprintln!("[persistent-home] fd-op={op} unexpected-result"),
                        }
                    }
                    return result;
                }
                if matches!(
                    op,
                    "open"
                        | "stat"
                        | "lstat"
                        | "access"
                        | "mkdir"
                        | "unlink"
                        | "remove"
                        | "rmdir"
                        | "opendir"
                        | "rename"
                ) {
                    let raw = match guest_path(mem, a.args[0]) {
                        Ok(x) => x,
                        Err(e) => {
                            return if op == "opendir" {
                                StubOutcome::ReturnWithErrno { value: 0, errno: e }
                            } else {
                                fail(e)
                            }
                        }
                    };
                    if op == "rename" {
                        let to = match guest_path(mem, a.args[1]) {
                            Ok(x) => x,
                            Err(e) => return fail(e),
                        };
                        if library_or_documents(&raw) || library_or_documents(&to) {
                            if !library_or_documents(&raw) || !library_or_documents(&to) {
                                return fail(EXDEV);
                            }
                            if [&raw, &to].iter().any(|p| {
                                matches!(
                                    p.trim_end_matches('/'),
                                    "/home/Documents" | "/home/Library"
                                )
                            }) {
                                return fail(EACCES);
                            }
                            let Some(root) = root(&framework) else {
                                return fail(ENOENT);
                            };
                            let (from, _) = match resolve(&root, &raw, false) {
                                Ok(x) => x,
                                Err(e) => return fail(e),
                            };
                            let (to, _) = match resolve(&root, &to, true) {
                                Ok(x) => x,
                                Err(e) => return fail(e),
                            };
                            return match fs::rename(from, to) {
                                Ok(()) => StubOutcome::Return(0),
                                Err(e) => fail(errno(e)),
                            };
                        }
                    } else if library_or_documents(&raw) {
                        let Some(root) = root(&framework) else {
                            return if op == "opendir" {
                                StubOutcome::ReturnWithErrno {
                                    value: 0,
                                    errno: ENOENT,
                                }
                            } else {
                                fail(ENOENT)
                            };
                        };
                        let result = path_op(&mut table.lock().unwrap(), op, &root, &raw, a, mem);
                        // Status only: never print guest save bytes or preference values.
                        if std::env::var_os("WINEGLASS_TRACE_FILES").is_some() {
                            match &result {
                                StubOutcome::Return(n) => eprintln!(
                                    "[persistent-home] {op} flags={:#x} result={n:#x}",
                                    a.args[1]
                                ),
                                StubOutcome::ReturnWithErrno { errno, .. } => {
                                    eprintln!("[persistent-home] {op} errno={errno}")
                                }
                                _ => eprintln!("[persistent-home] {op} unexpected-result"),
                            }
                        }
                        return result;
                    }
                }
                let result = fallback(a, mem, out);
                if op == "read" && std::env::var_os("WINEGLASS_TRACE_FILES").is_some() {
                    if let StubOutcome::ReturnWithErrno { errno, .. } = &result {
                        eprintln!(
                            "[persistent-home] prior-read-failure fd={:#x} count={} errno={errno}",
                            a.args[0], a.args[2]
                        );
                    }
                }
                result
            }),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    struct Fixture(PathBuf);
    impl Fixture {
        fn new() -> Self {
            let mut random = [0u8; 8];
            getrandom::fill(&mut random).unwrap();
            let path = std::env::temp_dir().join(format!(
                "wineglass-posix-fixture-{}-{:016x}",
                std::process::id(),
                u64::from_le_bytes(random)
            ));
            fs::create_dir(&path).unwrap();
            for sub in ["Documents", "Library", "Library/Preferences", "tmp"] {
                fs::create_dir(path.join(sub)).unwrap();
            }
            Self(path)
        }
    }
    impl Drop for Fixture {
        fn drop(&mut self) {
            assert_eq!(self.0.parent(), Some(std::env::temp_dir().as_path()));
            assert!(self
                .0
                .file_name()
                .unwrap()
                .to_string_lossy()
                .starts_with("wineglass-posix-fixture-"));
            let _ = fs::remove_dir_all(&self.0);
        }
    }
    fn session(root: &Path) -> (StubRegistry, GuestMemory) {
        let mut state = FrameworkState::new();
        state.container = Some(AppContainer {
            id: "test.fixture.posix".into(),
            root: root.into(),
            files: Default::default(),
            landscape: false,
            hidden: false,
        });
        let state = Arc::new(Mutex::new(state));
        let mut reg = StubRegistry::with_builtins();
        let base = super::super::install(&mut reg, state.clone());
        reg.register("close", base.wrap_close(None));
        super::super::temporary::install(&mut reg);
        super::install(&mut reg, state);
        let mut mem = GuestMemory::new();
        mem.map_region(0x1000, 0x2000);
        for (addr, path) in [
            (0x1000, "/home/Documents/fixture"),
            (0x1100, "/home/Documents/fixture/data.bin"),
            (0x1200, "/home/Documents/fixture/final.bin"),
            (0x1300, "/home/tmp/volatile"),
            (0x1400, "/home/Documents/fixture/../escape"),
            (0x1500, "/home/Documents/fixture/CON.txt"),
            (0x1600, "/home/Library/Preferences/fixture.bin"),
            (0x1700, "/home/Documents/fixture/final.bin."),
            (0x1800, "/home/Documents/fixture/FINAL.BIN"),
        ] {
            mem.write_bytes(addr, format!("{path}\0").as_bytes())
                .unwrap();
        }
        (reg, mem)
    }
    fn call(
        r: &mut StubRegistry,
        m: &mut GuestMemory,
        n: &str,
        a: u64,
        b: u64,
        c: u64,
    ) -> StubOutcome {
        r.dispatch(n, [a, b, c, 0, 0, 0, 0, 0], 0, 0, 0, m).unwrap()
    }
    fn fd(result: StubOutcome) -> u64 {
        let StubOutcome::Return(fd) = result else {
            panic!("open failed: {result:?}")
        };
        assert_ne!(fd, 0);
        fd
    }
    #[test]
    fn persists_actual_posix_writes_across_fresh_guest_sessions_and_keeps_tmp_volatile() {
        let f = Fixture::new();
        let payload = b"opaque fixture bytes";
        {
            let (mut r, mut m) = session(&f.0);
            assert_eq!(
                call(&mut r, &mut m, "mkdir", 0x1000, 0o700, 0),
                StubOutcome::Return(0)
            );
            m.write_bytes(0x2000, payload).unwrap();
            for path in [0x1100, 0x1300, 0x1600] {
                let handle = fd(call(
                    &mut r,
                    &mut m,
                    "open",
                    path,
                    u64::from(O_CREAT | O_TRUNC | 2),
                    0,
                ));
                assert_eq!(
                    call(
                        &mut r,
                        &mut m,
                        "write",
                        handle,
                        0x2000,
                        payload.len() as u64
                    ),
                    StubOutcome::Return(payload.len() as u64)
                );
                assert_eq!(
                    call(&mut r, &mut m, "fsync", handle, 0, 0),
                    StubOutcome::Return(0)
                );
                assert_eq!(
                    call(&mut r, &mut m, "close", handle, 0, 0),
                    StubOutcome::Return(0)
                );
            }
            assert_eq!(
                call(&mut r, &mut m, "rename", 0x1100, 0x1200, 0),
                StubOutcome::Return(0)
            );
        }
        {
            let (mut r, mut m) = session(&f.0);
            for path in [0x1200, 0x1600] {
                let h = fd(call(&mut r, &mut m, "open", path, 0, 0));
                assert_eq!(
                    call(&mut r, &mut m, "read", h, 0x2000, payload.len() as u64),
                    StubOutcome::Return(payload.len() as u64)
                );
                assert_eq!(m.read_bytes(0x2000, payload.len()).unwrap(), payload);
                assert_eq!(
                    call(&mut r, &mut m, "fstat", h, 0x2100, 0),
                    StubOutcome::Return(0)
                );
                assert_eq!(m.read_u64(0x2100 + 96).unwrap(), payload.len() as u64);
                assert_eq!(
                    call(&mut r, &mut m, "close", h, 0, 0),
                    StubOutcome::Return(0)
                );
            }
            // The final short read only writes bytes actually available. The
            // unused requested tail extends beyond this mapped allocation.
            let short = fd(call(&mut r, &mut m, "open", 0x1200, 0, 0));
            assert_eq!(
                call(&mut r, &mut m, "read", short, 0, u64::MAX),
                fail(EINVAL)
            );
            assert_eq!(
                call(&mut r, &mut m, "read", short, 0, 0),
                StubOutcome::Return(0)
            );
            assert_eq!(
                call(&mut r, &mut m, "read", short, 0x2ff8, 4096),
                fail(EFAULT)
            );
            assert_eq!(
                call(&mut r, &mut m, "lseek", short, 0, 1),
                StubOutcome::Return(0)
            );
            assert_eq!(
                call(&mut r, &mut m, "read", short, 0x2fe0, 4096),
                StubOutcome::Return(payload.len() as u64)
            );
            assert_eq!(m.read_bytes(0x2fe0, payload.len()).unwrap(), payload);
            assert_eq!(
                call(&mut r, &mut m, "read", short, 0x2fe0, 4096),
                StubOutcome::Return(0)
            );
            assert_eq!(
                call(&mut r, &mut m, "read", short, 0, MAX_READ + 1),
                StubOutcome::Return(0)
            );
            assert_eq!(
                call(&mut r, &mut m, "close", short, 0, 0),
                StubOutcome::Return(0)
            );
            assert_eq!(call(&mut r, &mut m, "open", 0x1300, 0, 0), fail(ENOENT));
            assert_eq!(call(&mut r, &mut m, "open", 0x1100, 0, 0), fail(ENOENT));
            for path in [0x1400, 0x1500, 0x1700] {
                assert_eq!(
                    call(&mut r, &mut m, "open", path, u64::from(O_CREAT | 2), 0),
                    fail(EACCES)
                );
            }
            #[cfg(windows)]
            assert_eq!(
                call(&mut r, &mut m, "open", 0x1800, u64::from(O_CREAT | 2), 0),
                fail(EACCES)
            );
            let dir = fd(call(&mut r, &mut m, "opendir", 0x1000, 0, 0));
            for name in [".", "..", "final.bin"] {
                assert_eq!(
                    call(&mut r, &mut m, "readdir", dir, 0, 0),
                    StubOutcome::Return(dir)
                );
                assert_eq!(m.read_bytes(dir + 21, name.len()).unwrap(), name.as_bytes());
            }
            assert_eq!(
                call(&mut r, &mut m, "readdir", dir, 0, 0),
                StubOutcome::Return(0)
            );
            assert_eq!(
                call(&mut r, &mut m, "closedir", dir, 0, 0),
                StubOutcome::Return(0)
            );
            assert_eq!(
                call(&mut r, &mut m, "unlink", 0x1200, 0, 0),
                StubOutcome::Return(0)
            );
            assert!(!f.0.join("Documents/fixture/final.bin").exists());
        }
    }
    #[test]
    fn rejects_reparse_or_symlink_before_traversal() {
        let f = Fixture::new();
        let target = f.0.join("tmp");
        let link = f.0.join("Documents/link");
        #[cfg(unix)]
        let linked = std::os::unix::fs::symlink(&target, &link);
        #[cfg(windows)]
        let linked = std::os::windows::fs::symlink_dir(&target, &link);
        #[cfg(any(unix, windows))]
        if linked.is_ok() {
            assert!(matches!(
                resolve(&f.0, "/home/Documents/link/escape", true),
                Err(EACCES)
            ));
            assert!(!target.join("escape").exists());
        }
    }
}
