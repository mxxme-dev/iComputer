//! Opt-in, bounded diagnostics for actual guest exceptions and aborts. Only
//! caller/handler addresses and the main/worker role are printed. No register
//! dumps, exception strings, object contents, or native stack scans.
use std::ffi::OsStr;
use std::sync::{
    atomic::{AtomicU8, Ordering},
    OnceLock,
};

const MAX_FRAMES: usize = 14;
static ENABLED: OnceLock<bool> = OnceLock::new();
static THROWS: AtomicU8 = AtomicU8::new(0);
static CATCHES: AtomicU8 = AtomicU8::new(0);
static ABORTS: AtomicU8 = AtomicU8::new(0);
fn enabled() -> bool {
    *ENABLED.get_or_init(|| {
        std::env::var_os("WINEGLASS_CRASH_SUMMARY").as_deref() == Some(OsStr::new("1"))
    })
}
fn reserve(counter: &AtomicU8, limit: u8) -> bool {
    counter
        .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |v| {
            (v < limit).then(|| v + 1)
        })
        .is_ok()
}
#[derive(Clone, Copy)]
pub(crate) enum Event {
    Throw,
    Rethrow,
    Abort,
}
fn role(main: bool) -> &'static str {
    if main {
        "main"
    } else {
        "worker"
    }
}

fn frames(
    sp: u64,
    mut fp: u64,
    mut read: impl FnMut(u64) -> Option<u64>,
    mut mapped: impl FnMut(u64, u64) -> bool,
) -> Vec<u64> {
    let Some(end) = sp.checked_add(256 * 1024) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for _ in 0..MAX_FRAMES {
        let Some(last) = fp.checked_add(16) else {
            break;
        };
        if fp < sp || fp % 16 != 0 || last > end || !mapped(fp, 16) {
            break;
        }
        let (Some(next), Some(lr)) = (read(fp), read(fp + 8)) else {
            break;
        };
        if lr == 0 || lr % 4 != 0 || !mapped(lr, 4) {
            break;
        }
        out.push(lr);
        if next <= fp {
            break;
        }
        fp = next;
    }
    out
}

pub(crate) fn event(
    kind: Event,
    main: bool,
    site: u64,
    sp: u64,
    fp: u64,
    read: impl FnMut(u64) -> Option<u64>,
    mapped: impl FnMut(u64, u64) -> bool,
) {
    if !enabled() {
        return;
    }
    let (counter, limit, name) = match kind {
        Event::Abort => (&ABORTS, 4, "abort"),
        Event::Throw => (&THROWS, 12, "throw"),
        Event::Rethrow => (&THROWS, 12, "rethrow"),
    };
    if reserve(counter, limit) {
        let callers = frames(sp, fp, read, mapped);
        eprintln!(
            "[wineglass:crash-summary] event={name} thread={} site={site:#x} callers={callers:x?}",
            role(main)
        );
    }
}
pub(crate) fn caught(main: bool, landing: u64, selector: u32) {
    if enabled() && reserve(&CATCHES, 12) {
        eprintln!("[wineglass:crash-summary] event=typed-catch thread={} landing={landing:#x} selector={selector}",role(main));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn crash_summary_validates_stack_and_logs_only_bounded_returns() {
        let mapped =
            |p: u64, n: u64| (n == 16 && (0x1000..0x2000).contains(&p)) || (n == 4 && p == 0x4000);
        let read = |p: u64| Some(if p % 16 == 0 { p + 16 } else { 0x4000 });
        assert_eq!(
            frames(0x1000, 0x1000, read, mapped),
            vec![0x4000; MAX_FRAMES]
        );
        assert!(frames(0x1010, 0x1000, read, mapped).is_empty());
        assert!(frames(0x1000, 0x1008, read, mapped).is_empty());
        assert!(frames(u64::MAX - 7, u64::MAX - 7, read, mapped).is_empty());
        assert!(frames(
            0x1000,
            0x1000,
            |p| Some(if p % 16 == 0 { p + 16 } else { 0xdead }),
            mapped
        )
        .is_empty());
        assert_eq!(
            frames(
                0x1000,
                0x1000,
                |p| Some(if p % 16 == 0 { p } else { 0x4000 }),
                mapped
            ),
            [0x4000]
        );
    }
    #[test]
    fn crash_summary_caps_events_independently() {
        let throws = AtomicU8::new(0);
        let aborts = AtomicU8::new(0);
        for _ in 0..12 {
            assert!(reserve(&throws, 12));
        }
        assert!(!reserve(&throws, 12));
        assert!(reserve(&aborts, 4));
        assert_eq!(role(false), "worker");
        assert_eq!(role(true), "main");
    }
}
