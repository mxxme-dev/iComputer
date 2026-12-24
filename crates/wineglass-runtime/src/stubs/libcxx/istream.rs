//! Bounded formatted integer extraction from a mapped narrow libc++ get area.
use super::*;
fn extract(mem: &mut GuestMemory, stream: u64, out: u64, bits: u32, signed: bool) -> StubOutcome {
    let Some(ios) = ostream::ios_address(mem, stream) else {
        return StubOutcome::Exit(134);
    };
    let Ok(state) = mem.read_u32(ios + 32) else {
        return StubOutcome::Exit(134);
    };
    if state != 0 {
        return StubOutcome::Return(stream);
    }
    let fail = |mem: &mut GuestMemory, eof: bool| {
        if mem
            .write_u32(ios + 32, state | 4 | if eof { 2 } else { 0 })
            .is_ok()
        {
            StubOutcome::Return(stream)
        } else {
            StubOutcome::Exit(134)
        }
    };
    let Some(buf) = mem.read_u64(ios + 40).ok().filter(|&p| p != 0) else {
        return fail(mem, true);
    };
    let Some((begin, cur, end)) = (|| {
        Some((
            mem.read_u64(buf + 16).ok()?,
            mem.read_u64(buf + 24).ok()?,
            mem.read_u64(buf + 32).ok()?,
        ))
    })() else {
        return fail(mem, true);
    };
    if begin > cur || cur > end || end - cur > 4 * 1024 * 1024 {
        return fail(mem, false);
    }
    let Ok(bytes) = mem.read_bytes(cur, (end - cur) as usize) else {
        return fail(mem, false);
    };
    let flags = mem.read_u32(ios + 8).unwrap_or(0);
    let mut i = 0;
    if flags & 0x1000 != 0 {
        while bytes.get(i).is_some_and(|b| b.is_ascii_whitespace()) {
            i += 1;
        }
    }
    let neg = bytes.get(i) == Some(&b'-');
    if neg || bytes.get(i) == Some(&b'+') {
        i += 1;
    }
    let mut base = match flags & 0x4a {
        0x8 => 16,
        0x40 => 8,
        0x2 => 10,
        _ => 0,
    };
    if base == 0 {
        base = if bytes.get(i) == Some(&b'0') { 8 } else { 10 };
    }
    if matches!(flags & 0x4a, 0 | 0x8)
        && bytes.get(i) == Some(&b'0')
        && matches!(bytes.get(i + 1), Some(b'x' | b'X'))
    {
        base = 16;
        i += 2;
    }
    let start = i;
    let mut value = 0u128;
    while let Some(d) = bytes.get(i).and_then(|b| (*b as char).to_digit(base)) {
        value = value.saturating_mul(base as u128).saturating_add(d as u128);
        i += 1;
    }
    let eof = i == bytes.len();
    let any = i != start;
    let max = if signed {
        if neg {
            1u128 << (bits - 1)
        } else {
            (1u128 << (bits - 1)) - 1
        }
    } else {
        (1u128 << bits) - 1
    };
    let overflow = value > max;
    let value = if !any {
        0
    } else {
        let v = value.min(max) as u64;
        if neg {
            v.wrapping_neg()
        } else {
            v
        }
    };
    let wrote = if bits == 32 {
        mem.write_u32(out, value as u32)
    } else {
        mem.write_u64(out, value)
    };
    if wrote.is_err() || mem.write_u64(buf + 24, cur + i as u64).is_err() {
        return StubOutcome::Exit(134);
    }
    if !any || overflow {
        return fail(mem, eof);
    }
    if eof && mem.write_u32(ios + 32, state | 2).is_err() {
        return StubOutcome::Exit(134);
    }
    StubOutcome::Return(stream)
}
pub(super) fn install(reg: &mut StubRegistry) {
    for (suffix, bits, signed) in [
        ("i", 32, true),
        ("j", 32, false),
        ("l", 64, true),
        ("m", 64, false),
        ("x", 64, true),
        ("y", 64, false),
    ] {
        reg.register(
            &format!("_ZNSt3__113basic_istreamIcNS_11char_traitsIcEEErsER{suffix}"),
            stub_handler(move |a, m, _| extract(m, a.args[0], a.args[1], bits, signed)),
        );
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn formatted_int_extraction_preserves_receiver_cursor_and_state() {
        let mut m = GuestMemory::new();
        m.map_region(0x1000, 0x5000);
        let stream = 0x1000;
        let ios = 0x1100;
        let vtable = 0x2000;
        let buf = 0x3000;
        let data = 0x4000;
        m.write_u64(stream, vtable).unwrap();
        m.write_u64(vtable - 24, 0x100).unwrap();
        m.write_u32(ios + 8, 0x1002).unwrap();
        m.write_u64(ios + 40, buf).unwrap();
        m.write_bytes(data, b" -42 17").unwrap();
        m.write_u64(buf + 16, data).unwrap();
        m.write_u64(buf + 24, data).unwrap();
        m.write_u64(buf + 32, data + 7).unwrap();
        assert_eq!(
            extract(&mut m, stream, 0x5000, 64, true),
            StubOutcome::Return(stream)
        );
        assert_eq!(m.read_u64(0x5000).unwrap() as i64, -42);
        assert_eq!(m.read_u64(buf + 24).unwrap(), data + 4);
        assert_eq!(
            extract(&mut m, stream, 0x5000, 64, true),
            StubOutcome::Return(stream)
        );
        assert_eq!(m.read_u64(0x5000).unwrap(), 17);
        assert_eq!(m.read_u32(ios + 32).unwrap(), 2);
    }
}
