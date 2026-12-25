//! Per-launch, same-user Windows event for a graceful log-window-triggered close.
//! No process identifiers, console groups or termination APIs participate.
#[cfg(windows)]
use anyhow::ensure;
use anyhow::Result;
use std::process::Command;

#[cfg(windows)]
use std::ffi::c_void;

#[cfg(windows)]
pub const CLOSE_ENV: &str = "WINEGLASS_LOG_CLOSE_EVENT";
#[cfg(windows)]
const PREFIX: &str = "Local\\WineglassLogClose-";
#[cfg(windows)]
const EVENT_MODIFY_STATE: u32 = 2;

pub struct CloseLink {
    #[cfg(windows)]
    name: String,
    #[cfg(windows)]
    _handle: Handle,
}

#[cfg(windows)]
#[repr(C)]
struct SecurityAttributes {
    len: u32,
    descriptor: *mut c_void,
    inheritable: i32,
}
#[cfg(windows)]
#[repr(C)]
struct TokenUser {
    sid: *mut c_void,
    attributes: u32,
}
#[cfg(windows)]
struct Handle(isize);
#[cfg(windows)]
impl Drop for Handle {
    fn drop(&mut self) {
        unsafe {
            CloseHandle(self.0);
        }
    }
}
#[cfg(windows)]
struct LocalMemory(*mut c_void);
#[cfg(windows)]
impl Drop for LocalMemory {
    fn drop(&mut self) {
        unsafe {
            LocalFree(self.0);
        }
    }
}

#[cfg(windows)]
#[link(name = "kernel32")]
extern "system" {
    fn CloseHandle(handle: isize) -> i32;
    fn CreateEventW(
        attr: *const SecurityAttributes,
        manual: i32,
        initial: i32,
        name: *const u16,
    ) -> isize;
    fn OpenEventW(access: u32, inherit: i32, name: *const u16) -> isize;
    fn SetEvent(event: isize) -> i32;
    fn GetLastError() -> u32;
    fn SetLastError(code: u32);
    fn GetCurrentProcess() -> isize;
    fn LocalFree(memory: *mut c_void) -> *mut c_void;
    #[cfg(test)]
    fn WaitForSingleObject(handle: isize, timeout_ms: u32) -> u32;
}
#[cfg(windows)]
#[link(name = "advapi32")]
extern "system" {
    fn OpenProcessToken(process: isize, access: u32, token: *mut isize) -> i32;
    fn GetTokenInformation(
        token: isize,
        class: u32,
        buffer: *mut c_void,
        length: u32,
        needed: *mut u32,
    ) -> i32;
    fn ConvertSidToStringSidW(sid: *mut c_void, text: *mut *mut u16) -> i32;
    fn ConvertStringSecurityDescriptorToSecurityDescriptorW(
        text: *const u16,
        revision: u32,
        descriptor: *mut *mut c_void,
        len: *mut u32,
    ) -> i32;
}
#[cfg(windows)]
#[link(name = "bcrypt")]
extern "system" {
    fn BCryptGenRandom(algorithm: isize, bytes: *mut u8, len: u32, flags: u32) -> i32;
}

#[cfg(windows)]
fn user_descriptor() -> Result<LocalMemory> {
    let mut raw = 0;
    ensure!(
        unsafe { OpenProcessToken(GetCurrentProcess(), 0x0008, &mut raw) } != 0,
        "Could not read the launcher account"
    );
    let token = Handle(raw);
    let mut needed = 0;
    unsafe {
        GetTokenInformation(token.0, 1, std::ptr::null_mut(), 0, &mut needed);
    }
    ensure!(
        (std::mem::size_of::<TokenUser>() as u32..=8192).contains(&needed),
        "Invalid launcher account information"
    );
    let mut bytes = vec![0usize; (needed as usize).div_ceil(std::mem::size_of::<usize>())];
    ensure!(
        unsafe { GetTokenInformation(token.0, 1, bytes.as_mut_ptr().cast(), needed, &mut needed) }
            != 0,
        "Could not read launcher account information"
    );
    let sid = unsafe { (*bytes.as_ptr().cast::<TokenUser>()).sid };
    let mut string_sid = std::ptr::null_mut();
    ensure!(
        !sid.is_null()
            && unsafe { ConvertSidToStringSidW(sid, &mut string_sid) } != 0
            && !string_sid.is_null(),
        "Could not convert launcher account"
    );
    let _string = LocalMemory(string_sid.cast());
    let mut len = 0;
    while len < 256 && unsafe { *string_sid.add(len) } != 0 {
        len += 1;
    }
    ensure!(len < 256, "Unexpected launcher account descriptor");
    let sid = String::from_utf16(unsafe { std::slice::from_raw_parts(string_sid, len) })?;
    ensure!(
        sid.starts_with("S-") && sid[2..].bytes().all(|b| b.is_ascii_digit() || b == b'-'),
        "Invalid launcher account descriptor"
    );
    // No inherited ACEs, only this user's SID. Nothing from the guest enters it.
    let sddl: Vec<u16> = format!("D:P(A;;GA;;;{sid})")
        .encode_utf16()
        .chain([0])
        .collect();
    let mut desc = std::ptr::null_mut();
    ensure!(
        unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                sddl.as_ptr(),
                1,
                &mut desc,
                std::ptr::null_mut(),
            )
        } != 0
            && !desc.is_null(),
        "Could not secure the game close link"
    );
    Ok(LocalMemory(desc))
}

#[cfg(windows)]
fn valid_name(name: &str) -> bool {
    name.strip_prefix(PREFIX).is_some_and(|s| {
        s.len() == 32
            && s.bytes()
                .all(|b| b.is_ascii_digit() || matches!(b, b'a'..=b'f'))
    })
}
#[cfg(windows)]
fn wide(name: &str) -> Vec<u16> {
    name.encode_utf16().chain([0]).collect()
}

impl CloseLink {
    #[cfg(windows)]
    pub fn new() -> Result<Self> {
        let mut bytes = [0u8; 16];
        const SYSTEM_PREFERRED_RNG: u32 = 0x2;
        ensure!(
            unsafe {
                BCryptGenRandom(
                    0,
                    bytes.as_mut_ptr(),
                    bytes.len() as u32,
                    SYSTEM_PREFERRED_RNG,
                )
            } >= 0,
            "Could not create a game close link"
        );
        let name = format!(
            "{PREFIX}{}",
            bytes.iter().map(|b| format!("{b:02x}")).collect::<String>()
        );
        let desc = user_descriptor()?;
        let sa = SecurityAttributes {
            len: std::mem::size_of::<SecurityAttributes>() as u32,
            descriptor: desc.0,
            inheritable: 0,
        };
        let native = wide(&name);
        let (raw, status) = unsafe {
            SetLastError(0);
            let raw = CreateEventW(&sa, 1, 0, native.as_ptr());
            (raw, GetLastError())
        };
        ensure!(raw != 0, "Could not allocate a game close link");
        let handle = Handle(raw);
        ensure!(status != 183, "The game close link already exists");
        Ok(Self {
            name,
            _handle: handle,
        })
    }
    #[cfg(not(windows))]
    pub fn new() -> Result<Self> {
        anyhow::bail!("Game close links are Windows-only")
    }
    pub fn configure(&self, command: &mut Command) {
        #[cfg(windows)]
        command.env(CLOSE_ENV, &self.name);
        #[cfg(not(windows))]
        let _ = command;
    }
    pub fn name(&self) -> Option<&str> {
        #[cfg(windows)]
        {
            Some(&self.name)
        }
        #[cfg(not(windows))]
        {
            None
        }
    }
}

/// Scoped access to the exact same-user launch event. Only an explicit viewer
/// close requests a normal game exit; crashing the viewer does not.
#[cfg(windows)]
pub struct ViewerCloseLink(Handle);

#[cfg(windows)]
impl ViewerCloseLink {
    pub fn open(name: &str) -> Result<Self> {
        ensure!(valid_name(name), "Invalid game close link");
        let handle = unsafe { OpenEventW(EVENT_MODIFY_STATE, 0, wide(name).as_ptr()) };
        ensure!(handle != 0, "The game close link is not available");
        Ok(Self(Handle(handle)))
    }

    pub fn signal(&self) {
        unsafe {
            SetEvent(self.0 .0);
        }
    }
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;
    #[test]
    fn closing_a_log_window_signals_only_its_exact_local_runtime_fixture() {
        let one = CloseLink::new().unwrap();
        let other = CloseLink::new().unwrap();
        let one_name = one.name().unwrap();
        assert_ne!(one_name, other.name().unwrap());
        assert!(valid_name(one_name));
        assert!(!valid_name(
            r"Global\WineglassLogClose-0123456789abcdef0123456789abcdef"
        ));
        let sender = ViewerCloseLink::open(one_name).unwrap();
        assert_eq!(unsafe { WaitForSingleObject(one._handle.0, 0) }, 258);
        sender.signal();
        assert_eq!(unsafe { WaitForSingleObject(one._handle.0, 0) }, 0);
        assert_eq!(unsafe { WaitForSingleObject(other._handle.0, 0) }, 258);
    }
}
