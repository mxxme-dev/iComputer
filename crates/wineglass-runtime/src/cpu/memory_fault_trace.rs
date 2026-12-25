//! Opt-in fault-only observation. Does not adjust any guest register, memory
//! byte, exception, or result. No stack scans or string/object payload dumps.
use super::{GuestMemory, Machine, MemoryError};
use std::sync::atomic::{AtomicU8, Ordering};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Mode {
    Frames,
    Target,
}
fn mode(value: &str, pc: u64) -> Option<Mode> {
    if value == "1" {
        return Some(Mode::Frames);
    }
    let n = value.strip_prefix("0x")?;
    if n.is_empty() || n.len() > 16 {
        return None;
    }
    Some(if u64::from_str_radix(n, 16).ok()? == pc {
        Mode::Target
    } else {
        Mode::Frames
    })
}

fn frames(m: &GuestMemory, sp: u64, mut fp: u64) -> Vec<(u64, u64)> {
    let Some(end) = sp.checked_add(256 * 1024) else {
        return Vec::new();
    };
    let mut result = Vec::new();
    for _ in 0..20 {
        if fp < sp || fp > end || fp % 16 != 0 || !m.is_mapped(fp, 16) {
            break;
        }
        let (Ok(parent), Ok(lr)) = (m.read_u64(fp), m.read_u64(fp + 8)) else {
            break;
        };
        if lr == 0 || lr % 4 != 0 || !m.is_mapped(lr, 4) {
            break;
        }
        result.push((fp, lr));
        if parent <= fp {
            break;
        }
        fp = parent;
    }
    result
}

fn label(m: &GuestMemory, class: u64) -> &'static str {
    let Some(addr) = class.checked_add(16).and_then(|p| m.read_u64(p).ok()) else {
        return "unavailable";
    };
    let Ok(s) = m.read_cstring(addr, 64) else {
        return "unavailable";
    };
    // Never print arbitrary guest text. Even a damaged type pointer can only
    // cause a fixed category from this list to be emitted.
    match s.as_str() {
        "String" => "String",
        "String[]" => "String[]",
        "Byte[]" => "Byte[]",
        "Char[]" => "Char[]",
        "Object[]" => "Object[]",
        "Int32[]" => "Int32[]",
        "Int64[]" => "Int64[]",
        "Type[]" => "Type[]",
        "DictionaryEntry[]" => "DictionaryEntry[]",
        other if other.ends_with("[]") => "other-array",
        _ => "other",
    }
}

fn object(m: &GuestMemory, p: u64) -> Option<(u64, &'static str, u8, &'static str)> {
    if p == 0 || !m.is_mapped(p, 24) {
        return None;
    }
    let class = m.read_u64(p).ok()?;
    if class == 0 || class % 8 != 0 {
        return None;
    }
    let rank = m.read_u8(class.checked_add(0x132)?).ok()?;
    let state = if (1..=32).contains(&rank) {
        match m.read_u64(p + 16).ok()? {
            0 => "null",
            b if m.is_mapped(b, 16) => "mapped",
            _ => "unmapped",
        }
    } else {
        "not-inspected"
    };
    Some((class, label(m, class), rank, state))
}

// The target address is selected explicitly by the operator. Extra labels are
// only valid for this recognized GetLowerBound frame; don't interpret some
// other faulting function's registers as managed arguments.
fn is_lower_bound(m: &GuestMemory, pc: u64, lr: u64) -> bool {
    pc.checked_sub(0x20).and_then(|p| m.read_u32(p).ok()) == Some(0x37f80181)
        && m.read_u32(pc).ok() == Some(0xb9400900)
        && lr.checked_sub(12).and_then(|p| m.read_u32(p).ok()) == Some(0xaa1303e0)
        && lr.checked_sub(8).and_then(|p| m.read_u32(p).ok()) == Some(0x52800001)
}

pub(super) fn note(m: &Machine, pc: u64, lr: u64, error: &MemoryError) {
    let Ok(v) = std::env::var("WINEGLASS_TRACE_MEMORY_FAULT") else {
        return;
    };
    let Some(mode) = mode(&v, pc) else {
        return;
    };
    static REPORTS: AtomicU8 = AtomicU8::new(0);
    if REPORTS
        .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |v| {
            (v < 3).then_some(v.saturating_add(1))
        })
        .is_err()
    {
        return;
    }
    let c = &m.cpu;
    eprintln!(
        "[memory-fault] pc={pc:#x} lr={lr:#x} sp={:#x} fp={:#x}: {error}",
        c.sp, c.x[29]
    );
    for (fp, ret) in frames(&m.memory, c.sp, c.x[29]) {
        eprintln!("[memory-fault] fp={fp:#x} return={ret:#x}");
    }
    // Opt-in structural diagnostics for null managed virtual calls: only
    // addresses, type metadata names, and a bounded interface index.
    if pc == 0 && std::env::var_os("WINEGLASS_TRACE_NULL_VTABLE").is_some() {
        let type_name = |ptr: u64| -> Option<String> {
            let name = m.memory.read_u64(ptr.checked_add(16)?).ok()?;
            let s = m.memory.read_cstring(name, 96).ok()?;
            (!s.is_empty()
                && s.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"_`.+[]<>, ".contains(&b)))
            .then_some(s)
        };
        let class = m.memory.read_u64(c.x[0]).ok().unwrap_or(0);
        let interface = m.memory.read_u64(c.x[24]).ok().unwrap_or(0);
        eprintln!("[memory-fault] virtual receiver={:#x} class={class:#x} type={:?} interface={interface:#x} interface_type={:?} method={:#x} slot={} target={:#x}",c.x[0],type_name(class),type_name(interface),c.x[2],c.x[9] as i64,c.x[8]);
    }
    if mode != Mode::Target || !is_lower_bound(&m.memory, pc, lr) {
        return;
    }
    // Bounded scalar observations at the explicitly requested Array.Copy call
    // site; the destination may be malformed. Do not dereference its bounds or
    // print arbitrary heap records or string characters.
    eprintln!("[memory-fault] lower-bound receiver={:#x} dimension={} x19={:#x} x20={:#x} x21_low32={} x26_low32={} x27_low32={}",
        c.x[0],c.x[1] as i32,c.x[19],c.x[20],c.x[21] as i32,c.x[26] as i32,c.x[27] as i32);
    for (reg, p) in [("x19", c.x[19]), ("x20", c.x[20])] {
        if let Some((class, kind, rank, bounds)) = object(&m.memory, p) {
            eprintln!(
                "[memory-fault] {reg} class={class:#x} category={kind} rank={rank} bounds={bounds}"
            );
        } else {
            eprintln!("[memory-fault] {reg} header unavailable");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn memory_fault_trace_is_address_limited_bounded_and_nonrevealing() {
        assert_eq!(mode("1", 0x1234), Some(Mode::Frames));
        assert_eq!(mode("0x1234", 0x1234), Some(Mode::Target));
        assert_eq!(mode("0x1235", 0x1234), Some(Mode::Frames));
        assert_eq!(mode("", 0x1234), None);
        let mut m = GuestMemory::new();
        m.map_region(0x1000, 0x1000);
        m.map_region(0x5000, 0x1000);
        m.write_u64(0x1100, 0x1120).unwrap();
        m.write_u64(0x1108, 0x5100).unwrap();
        m.write_u64(0x1120, 0x1100).unwrap();
        m.write_u64(0x1128, 0x5200).unwrap();
        assert_eq!(
            frames(&m, 0x1000, 0x1100),
            vec![(0x1100, 0x5100), (0x1120, 0x5200)]
        );
        assert!(frames(&m, 0x1000, 0x1101).is_empty());
        m.write_u64(0x1500, 0x1600).unwrap();
        m.write_u64(0x1610, 0x1800).unwrap();
        m.write_bytes(0x1800, b"not_a_known_type\0").unwrap();
        m.write_bytes(0x1732, &[1]).unwrap();
        m.write_u64(0x1510, 0xff00ff).unwrap();
        assert_eq!(object(&m, 0x1500), Some((0x1600, "other", 1, "unmapped")));
    }
}
