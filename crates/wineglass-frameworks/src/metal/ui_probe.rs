//! Opt-in bounded visibility for the local software UI renderer. Aggregate counts
//! only: no screenshots, buffer payloads or game shader sources are captured.
use std::sync::{
    atomic::{AtomicBool, AtomicU32, Ordering::Relaxed},
    OnceLock,
};
pub(in crate::metal) mod execute;
pub(super) fn enabled() -> bool {
    ARMED.load(Relaxed)
}
static ENABLE: OnceLock<bool> = OnceLock::new();
static ARMED: AtomicBool = AtomicBool::new(false);
static COUNTS: [AtomicU32; 10] = [const { AtomicU32::new(0) }; 10];
static FOUND: AtomicBool = AtomicBool::new(false);
pub(super) fn arm() {
    if *ENABLE.get_or_init(|| {
        std::env::var_os("WINEGLASS_UI_TRACE").as_deref() == Some(std::ffi::OsStr::new("1"))
    }) {
        ARMED.store(true, Relaxed);
    }
}
pub(super) fn take(lane: usize, max: u32) -> bool {
    ARMED.load(Relaxed)
        && COUNTS[lane]
            .fetch_update(Relaxed, Relaxed, |v| (v < max).then(|| v + 1))
            .is_ok()
}
/// Success probes cannot exhaust this budget. Only bounded metadata is logged.
pub(super) fn failure(origin: &'static str, why: &'static str, shape: u64) -> bool {
    if !ARMED.load(Relaxed) {
        return false;
    }
    type Key = (&'static str, &'static str, u64);
    static SEEN: OnceLock<std::sync::Mutex<Vec<(Key, u8)>>> = OnceLock::new();
    static EXEC_SEEN: OnceLock<std::sync::Mutex<Vec<(Key, u8)>>> = OnceLock::new();
    let list = if origin == "execute" {
        &EXEC_SEEN
    } else {
        &SEEN
    };
    let Ok(mut seen) = list.get_or_init(Default::default).lock() else {
        return false;
    };
    let key = (origin, why, shape);
    if let Some((_, n)) = seen.iter_mut().find(|t| t.0 == key) {
        if *n >= 2 {
            return false;
        }
        *n += 1;
    } else {
        if seen.len() >= 48 {
            return false;
        }
        seen.push((key, 1));
    }
    true
}
pub(super) fn uniform_summary(bytes: &[u8]) -> Option<([u8; 3], usize, usize)> {
    if bytes.is_empty() || bytes.len() % 4 != 0 || bytes.len() > 32 * 1024 * 1024 {
        return None;
    }
    let c: [u8; 3] = bytes.get(..3)?.try_into().ok()?;
    let mut different = 0;
    let mut nonblack = 0;
    for p in bytes.chunks_exact(4) {
        different += usize::from(p[..3] != c);
        nonblack += usize::from(p[0] != 0 || p[1] != 0 || p[2] != 0);
    }
    Some((c, different, nonblack))
}
pub(super) fn presented(drawable: u64, texture: u64, size: [usize; 2], rgba: &[u8]) {
    if !ARMED.load(Relaxed) || FOUND.load(Relaxed) {
        return;
    }
    let n = COUNTS[9].fetch_add(1, Relaxed).wrapping_add(1);
    // Exact RGB scan on a bounded number of presentations near the first actual
    // supported stage. Entire RGBA planes need not be cloned or written anywhere.
    if n > 3840 || !(n <= 4 || n.is_power_of_two() || n % 60 == 0) {
        return;
    }
    if let Some((first, different, nonblack)) = uniform_summary(rgba) {
        if different != 0 {
            FOUND.store(true, Relaxed);
        }
        if different != 0 || n <= 4 || n.is_power_of_two() {
            eprintln!("[ui-trace] host drawable #{n} id={drawable:#x} tex={texture:#x} {size:?} first_rgb={first:?} rgb_different_from_first={different} nonblack={nonblack}; rgba alpha ignored");
        }
    }
}
#[cfg(test)]
mod tests {
    #[test]
    fn aggregate_metrics_do_not_confuse_alpha_or_solid_cyan_with_content() {
        use super::uniform_summary as s;
        assert_eq!(s(&[0, 0, 0, 255, 0, 0, 0, 1]), Some(([0, 0, 0], 0, 0)));
        assert_eq!(
            s(&[0, 130, 220, 1, 0, 130, 220, 255]),
            Some(([0, 130, 220], 0, 2))
        );
        assert_eq!(
            s(&[0, 0, 0, 255, 0, 130, 220, 255]),
            Some(([0, 0, 0], 1, 1))
        );
        assert_eq!(s(&[0; 3]), None);
    }
}
