//! Session-local /home/tmp files. Guest paths never reach the host filesystem.
use super::*;
use std::collections::HashMap;
use wineglass_runtime::stubs::StubArgs;

const START: u64 = 0x4100_0000;
const LIMIT: usize = 64;
const MAX_SIZE: usize = 1024 * 1024;
type File = Arc<Mutex<Vec<u8>>>;

struct Handle {
    file: File,
    flags: u32,
    pos: usize,
}

#[derive(Default)]
struct Temp {
    files: HashMap<String, File>,
    handles: HashMap<u64, Handle>,
}

fn stat(mem: &mut GuestMemory, addr: u64, size: usize) -> StubOutcome {
    let mut record = [0; 144];
    record[4..6].copy_from_slice(&0o100600u16.to_le_bytes());
    record[6..8].copy_from_slice(&1u16.to_le_bytes());
    record[96..104].copy_from_slice(&(size as u64).to_le_bytes());
    if mem.write_bytes(addr, &record).is_err() {
        return fail(EFAULT);
    }
    StubOutcome::Return(0)
}

impl Temp {
    fn path_op(&mut self, op: &str, path: String, arg: u64, mem: &mut GuestMemory) -> StubOutcome {
        let exists = self.files.contains_key(&path);
        if op == "open" {
            let flags = arg as u32;
            if flags & O_ACCMODE == 3 {
                return fail(EINVAL);
            }
            if flags & O_DIRECTORY != 0 {
                return fail(ENOTDIR);
            }
            if exists && flags & (O_CREAT | O_EXCL) == (O_CREAT | O_EXCL) {
                return fail(17);
            }
            if !exists && flags & O_CREAT == 0 {
                return fail(ENOENT);
            }
            if !exists && self.files.len() >= LIMIT {
                return fail(28);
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
            "stat" | "lstat" => stat(mem, arg, file.lock().unwrap().len()),
            "access" if arg & u64::from(X_OK) != 0 => fail(EACCES),
            "access" => StubOutcome::Return(0),
            "unlink" | "remove" => {
                self.files.remove(&path);
                StubOutcome::Return(0)
            }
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
            "fstat" => stat(mem, arg, bytes.len()),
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
                if matches!(
                    op,
                    "open" | "stat" | "lstat" | "access" | "unlink" | "remove"
                ) {
                    if let Ok(raw) = guest_path(mem, a.args[0]) {
                        if let Some(leaf) = raw
                            .strip_prefix("/home/tmp/")
                            .filter(|leaf| !leaf.is_empty())
                        {
                            if leaf.contains(['/', '\\', ':']) || matches!(leaf, "." | "..") {
                                return fail(EACCES);
                            }
                            return temp.lock().unwrap().path_op(op, raw, a.args[1], mem);
                        }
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
