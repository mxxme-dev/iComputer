//! Darwin libc++ alternate-layout numeric string conversions.
use super::*;

const STOF: &str = "_ZNSt3__14stofERKNS_12basic_stringIcNS_11char_traitsIcEENS_9allocatorIcEEEEPm";

fn cstr(mem: &GuestMemory, object: u64) -> Option<(u64, u64)> {
    let repr = mem.read_array::<24>(object).ok()?;
    let (ptr, len) = if repr[23] & 128 == 0 {
        if repr[23] > 22 {
            return None;
        }
        (object, u64::from(repr[23]))
    } else {
        (
            u64::from_le_bytes(repr[..8].try_into().ok()?),
            u64::from_le_bytes(repr[8..16].try_into().ok()?),
        )
    };
    if len > 4096
        || ptr == 0
        || !mem.is_mapped(ptr, len.checked_add(1)?)
        || mem.read_array::<1>(ptr.checked_add(len)?).ok()? != [0]
    {
        return None;
    }
    Some((ptr, len))
}

fn index(mem: &mut GuestMemory, ptr: u64, n: u64) -> Option<()> {
    if ptr != 0 {
        mem.write_u64(ptr, n).ok()?;
    }
    Some(())
}

// C-locale decimal floating prefix. This intentionally rejects non-decimal
// syntax rather than returning a fabricated successful conversion.
fn stof(mem: &mut GuestMemory, object: u64, out: u64) -> Option<u64> {
    let (ptr, len) = cstr(mem, object)?;
    let bytes = mem.read_bytes(ptr, len as usize).ok()?;
    let text = std::str::from_utf8(bytes.split(|&v| v == 0).next()?).ok()?;
    let trimmed = text.trim_start_matches(|c: char| c.is_ascii_whitespace());
    let (value, consumed) = (1..=trimmed.len().min(256)).rev().find_map(|n| {
        let prefix = trimmed.get(..n)?;
        let value = prefix.parse::<f32>().ok()?;
        Some((value, text.len() - trimmed.len() + n))
    })?;
    if !value.is_finite() {
        return None;
    }
    index(mem, out, consumed as u64)?;
    Some(u64::from(value.to_bits()))
}

pub(super) fn install(reg: &mut StubRegistry) {
    reg.register(
        STOF,
        stub_handler(|a, mem, _| {
            if let Some(bits) = stof(mem, a.args[0], a.args[1]) {
                return StubOutcome::ReturnFloat(bits);
            }
            eprintln!(
                "[compatibility] std::stof: invalid_argument/out_of_range at call_site=0x{:x}",
                a.call_site
            );
            StubOutcome::Exit(134)
        }),
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn numeric_string_prefixes_and_guest_positions() {
        let mut mem = GuestMemory::new();
        mem.map_region(HEAP_BASE, HEAP_SIZE);
        let mut heap = HeapState::new();
        let obj = HEAP_BASE;
        let pos = HEAP_BASE + 64;
        assign(&mut mem, &mut heap, obj, b"  -42 trailing").unwrap();
        assert_eq!(
            stof(&mut mem, obj, pos),
            Some(u64::from((-42f32).to_bits()))
        );
        assert_eq!(mem.read_u64(pos).unwrap(), 5);
        assign(
            &mut mem,
            &mut heap,
            obj,
            b"     -1.25e2; trailing longer than SSO",
        )
        .unwrap();
        assert_eq!(
            stof(&mut mem, obj, pos),
            Some(u64::from((-125f32).to_bits()))
        );
        assert_eq!(mem.read_u64(pos).unwrap(), 12);
        assign(&mut mem, &mut heap, obj, b"no number").unwrap();
        assert_eq!(stof(&mut mem, obj, 0), None);
        assign(&mut mem, &mut heap, obj, b"1e100").unwrap();
        assert_eq!(stof(&mut mem, obj, 0), None);
    }
}
