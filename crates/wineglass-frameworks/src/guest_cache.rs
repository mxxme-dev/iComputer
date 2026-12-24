//! Volatile app cache, entirely inside the emulated filesystem. No guest path
//! is translated to a host path. Limited file count and total resident bytes.
use super::*;
const ROOT: &str = "/home/Library/Caches";
const BASE: u64 = 0x7200_0000;
const TOTAL: usize = 128 * 1024 * 1024;
const MAX_FILE: usize = 16 * 1024 * 1024;

pub(super) fn path(raw: &str) -> Option<String> {
    let raw = raw.strip_prefix('/').unwrap_or(raw);
    let rest = raw.strip_prefix("home/Library/Caches")?;
    if !(rest.is_empty() || rest.starts_with('/')) || raw.len() > 1024 {
        return None;
    }
    let normalized = raw.trim_end_matches('/');
    if normalized.split('/').any(|p| {
        p.is_empty()
            || matches!(p, "." | "..")
            || p.chars()
                .any(|c| c.is_control() || "\\:<>\"|?*".contains(c))
    }) {
        return None;
    }
    Some(format!("/{normalized}"))
}
#[derive(Clone, Debug)]
struct Handle {
    path: String,
    pos: usize,
    write: bool,
    read: bool,
    eof: bool,
}
#[derive(Clone, Debug, Default)]
pub(super) struct Cache {
    files: std::collections::HashMap<String, Vec<u8>>,
    dirs: std::collections::HashSet<String>,
    handles: std::collections::HashMap<u64, Handle>,
    bytes: usize,
    serial: u64,
}
impl Cache {
    pub(super) fn kind(&self, p: &str) -> Option<(bool, usize)> {
        if p == ROOT || self.dirs.contains(p) {
            Some((true, 0))
        } else {
            self.files.get(p).map(|v| (false, v.len()))
        }
    }
    pub(super) fn mkdir(&mut self, p: &str, intermediate: bool) -> bool {
        if p == ROOT {
            return true;
        }
        if self.files.contains_key(p) {
            return false;
        }
        let parent = p.rsplit_once('/').map(|x| x.0).unwrap_or("");
        if !self.kind(parent).is_some_and(|x| x.0) && (!intermediate || !self.mkdir(parent, true)) {
            return false;
        }
        if self.dirs.len() >= 1024 && !self.dirs.contains(p) {
            return false;
        }
        self.dirs.insert(p.to_owned());
        true
    }
    // Atomic within this volatile namespace. Never rename an actual host file.
    fn rename(&mut self, from: &str, to: &str) -> Result<(), u32> {
        if !self.files.contains_key(from) {
            return Err(2);
        }
        if from == to {
            return Ok(());
        }
        if self.kind(to).is_some_and(|x| x.0) {
            return Err(21);
        }
        let parent = to.rsplit_once('/').map(|x| x.0).unwrap_or("");
        if !self.kind(parent).is_some_and(|x| x.0) {
            return Err(2);
        }
        if self
            .handles
            .values()
            .any(|h| h.path == from || h.path == to)
        {
            return Err(16);
        }
        let data = self.files.remove(from).ok_or(2u32)?;
        if let Some(old) = self.files.insert(to.to_owned(), data) {
            self.bytes -= old.len();
        }
        Ok(())
    }
    fn open(&mut self, p: String, mode: &str) -> u64 {
        let (read, write) = match mode {
            "r" | "rb" => (true, false),
            "w" | "wb" => (false, true),
            "w+b" | "wb+" | "w+" => (true, true),
            _ => return 0,
        };
        if self.handles.len() >= 256
            || self.serial >= 0x00ff_fff0
            || self.kind(&p).is_some_and(|x| x.0)
        {
            return 0;
        }
        if write {
            let parent = p.rsplit_once('/').map(|x| x.0).unwrap_or("");
            if !self.kind(parent).is_some_and(|x| x.0)
                || (self.files.len() >= 1024 && !self.files.contains_key(&p))
            {
                return 0;
            }
            if let Some(old) = self.files.insert(p.clone(), Vec::new()) {
                self.bytes -= old.len();
            }
        } else if !self.files.contains_key(&p) {
            return 0;
        }
        self.serial += 16;
        let id = BASE + self.serial;
        self.handles.insert(
            id,
            Handle {
                path: p,
                pos: 0,
                write,
                read,
                eof: false,
            },
        );
        id
    }
    fn op(&mut self, name: &str, a: &[u64; 8], mem: &mut GuestMemory) -> u64 {
        let id = match name {
            "fread" | "fwrite" => a[3],
            "fgets" => a[2],
            _ => a[0],
        };
        if name == "fclose" {
            return if self.handles.remove(&id).is_some() {
                0
            } else {
                u64::MAX
            };
        }
        let Some(h) = self.handles.get_mut(&id) else {
            return u64::MAX;
        };
        let Some(data) = self.files.get_mut(&h.path) else {
            return u64::MAX;
        };
        match name {
            "ftell" | "ftello" => h.pos as u64,
            "feof" => h.eof as u64,
            "ferror" | "fflush" => 0,
            "clearerr" => {
                h.eof = false;
                0
            }
            "rewind" => {
                h.pos = 0;
                h.eof = false;
                0
            }
            "fseek" | "fseeko" => {
                let base = match a[2] {
                    0 => 0,
                    1 => h.pos,
                    2 => data.len(),
                    _ => return u64::MAX,
                };
                let Some(pos) = base
                    .checked_add_signed(a[1] as isize)
                    .filter(|n| *n <= MAX_FILE)
                else {
                    return u64::MAX;
                };
                h.pos = pos;
                h.eof = false;
                0
            }
            "fread" => {
                if !h.read || a[1] == 0 {
                    return 0;
                }
                let Some(n) = a[1].checked_mul(a[2]).and_then(|n| usize::try_from(n).ok()) else {
                    return 0;
                };
                let rem = data.get(h.pos..).unwrap_or_default();
                let count = n.min(rem.len());
                if mem.write_bytes(a[0], &rem[..count]).is_err() {
                    return 0;
                }
                h.pos += count;
                h.eof |= count < n;
                count as u64 / a[1]
            }
            "fwrite" => {
                if !h.write || a[1] == 0 {
                    return 0;
                }
                let Some(n) = a[1].checked_mul(a[2]).and_then(|n| usize::try_from(n).ok()) else {
                    return 0;
                };
                let Some(end) = h.pos.checked_add(n).filter(|n| *n <= MAX_FILE) else {
                    return 0;
                };
                let extra = end.saturating_sub(data.len());
                if extra > TOTAL - self.bytes {
                    return 0;
                }
                let Ok(input) = mem.read_bytes(a[0], n) else {
                    return 0;
                };
                if extra > 0 {
                    data.resize(end, 0);
                    self.bytes += extra;
                }
                data[h.pos..end].copy_from_slice(&input);
                h.pos = end;
                a[2]
            }
            "fgets" => {
                if !h.read || a[1] <= 1 {
                    return 0;
                }
                let rem = data.get(h.pos..).unwrap_or_default();
                if rem.is_empty() {
                    h.eof = true;
                    return 0;
                }
                let n = (a[1] as usize - 1).min(
                    rem.iter()
                        .position(|&b| b == 10)
                        .map_or(rem.len(), |i| i + 1),
                );
                if mem.write_bytes(a[0], &rem[..n]).is_err()
                    || mem
                        .write_bytes(a[0].saturating_add(n as u64), &[0])
                        .is_err()
                {
                    return 0;
                }
                h.pos += n;
                a[0]
            }
            _ => u64::MAX,
        }
    }
}
fn fail(errno: u32) -> StubOutcome {
    StubOutcome::ReturnWithErrno {
        value: u64::MAX,
        errno,
    }
}
pub(super) fn install(reg: &mut StubRegistry, state: Arc<Mutex<FrameworkState>>) {
    for name in [
        "fopen", "fclose", "fread", "fwrite", "fseek", "fseeko", "ftell", "ftello", "rewind",
        "feof", "ferror", "fgets", "clearerr", "fflush", "stat", "lstat", "access", "mkdir",
        "unlink", "remove", "rename",
    ] {
        let previous = reg.registered_handler(name);
        let fw = state.clone();
        reg.register(
            name,
            stub_handler(move |a, mem, out| {
                if name == "fopen" {
                    let raw = mem.read_cstring(a.args[0], 1024).unwrap_or_default();
                    if let Some(p) = path(&raw) {
                        let mode = mem.read_cstring(a.args[1], 16).unwrap_or_default();
                        let result = fw.lock().unwrap().guest_cache.open(p, &mode);
                        if std::env::var_os("WINEGLASS_STDIO_TRACE").as_deref()
                            == Some(std::ffi::OsStr::new("1"))
                        {
                            eprintln!("[guest-cache] fopen {raw:?} {mode:?} ok={}", result != 0);
                        }
                        return StubOutcome::Return(result);
                    }
                } else if name == "rename" {
                    let a_path = mem.read_cstring(a.args[0], 1024).unwrap_or_default();
                    let b_path = mem.read_cstring(a.args[1], 1024).unwrap_or_default();
                    match (path(&a_path), path(&b_path)) {
                        (Some(from), Some(to)) => {
                            let result = fw.lock().unwrap().guest_cache.rename(&from, &to);
                            if std::env::var_os("WINEGLASS_STDIO_TRACE").as_deref()
                                == Some(std::ffi::OsStr::new("1"))
                            {
                                eprintln!(
                                    "[guest-cache] rename {from:?} -> {to:?} ok={}",
                                    result.is_ok()
                                );
                            }
                            return match result {
                                Ok(()) => StubOutcome::Return(0),
                                Err(e) => fail(e),
                            };
                        }
                        (Some(_), None) | (None, Some(_)) => return fail(18),
                        _ => {}
                    }
                } else if matches!(
                    name,
                    "stat" | "lstat" | "access" | "mkdir" | "unlink" | "remove"
                ) {
                    let raw = mem.read_cstring(a.args[0], 1024).unwrap_or_default();
                    if let Some(p) = path(&raw) {
                        let mut g = fw.lock().unwrap();
                        let c = &mut g.guest_cache;
                        if name == "mkdir" {
                            return if c.mkdir(&p, false) {
                                StubOutcome::Return(0)
                            } else {
                                fail(2)
                            };
                        }
                        if matches!(name, "unlink" | "remove") {
                            if c.handles.values().any(|h| h.path == p) {
                                return fail(16);
                            }
                            return if let Some(data) = c.files.remove(&p) {
                                c.bytes -= data.len();
                                StubOutcome::Return(0)
                            } else {
                                fail(2)
                            };
                        }
                        let Some((dir, size)) = c.kind(&p) else {
                            return fail(2);
                        };
                        if name == "access" {
                            return StubOutcome::Return(0);
                        }
                        let mut record = [0; 144];
                        record[4..6].copy_from_slice(
                            &(if dir { 0o040700u16 } else { 0o100600u16 }).to_le_bytes(),
                        );
                        record[6..8].copy_from_slice(&1u16.to_le_bytes());
                        record[96..104].copy_from_slice(&(size as u64).to_le_bytes());
                        return if mem.write_bytes(a.args[1], &record).is_ok() {
                            StubOutcome::Return(0)
                        } else {
                            fail(14)
                        };
                    }
                } else {
                    let id = match name {
                        "fread" | "fwrite" => a.args[3],
                        "fgets" => a.args[2],
                        _ => a.args[0],
                    };
                    if (BASE..BASE + 0x0100_0000).contains(&id) {
                        return StubOutcome::Return(
                            fw.lock().unwrap().guest_cache.op(name, &a.args, mem),
                        );
                    }
                }
                if let Some(prior) = &previous {
                    return prior.lock().unwrap()(a, mem, out);
                }
                StubOutcome::Return(u64::MAX)
            }),
        );
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn cache_is_volatile_bounded_and_readable() {
        assert!(path("/home/Library/Caches/../Documents/x").is_none());
        assert!(path("/home/Library/CachesX/x").is_none());
        let mut c = Cache::default();
        let p = path("home/Library/Caches/game/x.textmp").unwrap();
        assert!(c.mkdir("/home/Library/Caches/game", true));
        let h = c.open(p.clone(), "w+b");
        let mut m = GuestMemory::new();
        m.map_region(0x1000, 4096);
        m.write_bytes(0x1000, b"test").unwrap();
        assert_ne!(h, 0);
        assert_eq!(c.op("fwrite", &[0x1000, 1, 4, h, 0, 0, 0, 0], &mut m), 4);
        assert_eq!(c.op("fclose", &[h, 0, 0, 0, 0, 0, 0, 0], &mut m), 0);
        assert_eq!(c.kind(&p), Some((false, 4)));
        let target = path("/home/Library/Caches/game/x.tex").unwrap();
        assert_eq!(c.rename(&p, &target), Ok(()));
        assert_eq!(c.kind(&p), None);
        assert_eq!(c.kind(&target), Some((false, 4)));
        assert_eq!(c.bytes, 4);
        let h = c.open(target, "rb");
        assert_eq!(c.op("fread", &[0x1100, 1, 4, h, 0, 0, 0, 0], &mut m), 4);
        assert_eq!(m.read_bytes(0x1100, 4).unwrap(), b"test");
    }
}
