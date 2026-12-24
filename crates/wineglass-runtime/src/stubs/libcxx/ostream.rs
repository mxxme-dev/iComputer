//! Bounded formatted integer insertion for narrow Darwin libc++ streams.
//! Use the actual streambuf virtual xsputn function, not a stringbuf layout
//! assumption or a fabricated successful write. C locale numeric formatting.
use super::*;

const MAX_WIDTH: usize = 4 * 1024 * 1024;

pub(super) fn ios_address(mem: &GuestMemory, stream: u64) -> Option<u64> {
    if stream == 0 {
        return None;
    }
    let table = mem.read_u64(stream).ok()?;
    let offset = mem.read_u64(table.checked_sub(24)?).ok()? as i64;
    let ios = stream.checked_add_signed(offset)?;
    mem.is_mapped(ios, 148).then_some(ios)
}

fn integer_text(
    value: u64,
    bits: u32,
    signed: bool,
    flags: u32,
    width: i64,
    fill: u8,
) -> Option<Vec<u8>> {
    let width = usize::try_from(width.max(0)).ok()?;
    if width > MAX_WIDTH {
        return None;
    }
    let value = if bits == 1 {
        u64::from(value as u8 != 0)
    } else if bits == 32 {
        value as u32 as u64
    } else {
        value
    };
    let mut prefix = String::new();
    let digits = if bits == 1 && flags & 1 != 0 {
        if value == 0 { "false" } else { "true" }.to_owned()
    } else {
        match flags & 0x4a {
            0x8 => {
                if value != 0 && flags & 0x200 != 0 {
                    prefix.push_str(if flags & 0x4000 != 0 { "0X" } else { "0x" });
                }
                if flags & 0x4000 != 0 {
                    format!("{value:X}")
                } else {
                    format!("{value:x}")
                }
            }
            0x40 => {
                if value != 0 && flags & 0x200 != 0 {
                    prefix.push('0');
                }
                format!("{value:o}")
            }
            _ => {
                if signed {
                    let n = if bits == 32 {
                        value as i32 as i64
                    } else {
                        value as i64
                    };
                    if n < 0 {
                        prefix.push('-');
                    } else if flags & 0x800 != 0 {
                        prefix.push('+');
                    }
                    n.unsigned_abs().to_string()
                } else {
                    value.to_string()
                }
            }
        }
    };
    let pad = width.saturating_sub(prefix.len() + digits.len());
    let mut out = Vec::with_capacity(width.max(prefix.len() + digits.len()));
    let adjustment = flags & 0xb0;
    if adjustment != 0x20 && adjustment != 0x10 {
        out.resize(pad, fill);
    }
    out.extend(prefix.bytes());
    if adjustment == 0x10 {
        out.resize(out.len() + pad, fill);
    }
    out.extend(digits.bytes());
    if adjustment == 0x20 {
        out.resize(out.len() + pad, fill);
    }
    Some(out)
}

fn set_failure(mem: &mut GuestMemory, ios: u64) -> bool {
    let Some(state) = mem.read_u32(ios + 32).ok() else {
        return false;
    };
    mem.write_u32(ios + 32, state | 1 | 4).is_ok()
}

fn insert(mem: &mut GuestMemory, stream: u64, value: u64, bits: u32, signed: bool) -> StubOutcome {
    let Some(ios) = ios_address(mem, stream) else {
        return StubOutcome::Exit(134);
    };
    let Ok(state) = mem.read_u32(ios + 32) else {
        return StubOutcome::Exit(134);
    };
    if state != 0 {
        return StubOutcome::Return(stream);
    }
    let fail = |mem: &mut GuestMemory| {
        if set_failure(mem, ios) {
            StubOutcome::Return(stream)
        } else {
            StubOutcome::Exit(134)
        }
    };
    let Ok(flags) = mem.read_u32(ios + 8) else {
        return fail(mem);
    };
    let Ok(width) = mem.read_u64(ios + 24) else {
        return fail(mem);
    };
    let Ok(fill) = mem.read_u32(ios + 144) else {
        return fail(mem);
    };
    let fill = if fill == u32::MAX { b' ' } else { fill as u8 };
    let Some(data) = integer_text(value, bits, signed, flags, width as i64, fill) else {
        return fail(mem);
    };
    let Some(buffer) = mem.read_u64(ios + 40).ok().filter(|&p| p != 0) else {
        return fail(mem);
    };
    // libc++'s virtual xsputn slot at offset 0x60; also used by guest inline ostream writes.
    let Some(target) = mem
        .read_u64(buffer)
        .ok()
        .and_then(|v| v.checked_add(0x60))
        .and_then(|v| mem.read_u64(v).ok())
        .filter(|&v| v != 0)
    else {
        return fail(mem);
    };
    let len = data.len() as u64;
    let Some(temp) = mem.allocate_scratch(len) else {
        return fail(mem);
    };
    if mem.write_bytes(temp, &data).is_err() || mem.write_u64(ios + 24, 0).is_err() {
        mem.release_scratch(temp);
        return fail(mem);
    }
    StubOutcome::GuestCallback(
        GuestCallback::new(
            target,
            [buffer, temp, len, 0, 0, 0, 0, 0],
            move |ret, mem| {
                if ret.x[0] != len && !set_failure(mem, ios) {
                    return GuestCallbackResult::Fail("invalid ostream state");
                }
                GuestCallbackResult::Return(stream)
            },
        )
        .with_scratch(temp),
    )
}

pub(super) fn install(reg: &mut StubRegistry) {
    for (symbol, bits, signed) in [
        ("b", 1, false),
        ("i", 32, true),
        ("j", 32, false),
        ("l", 64, true),
        ("m", 64, false),
        ("x", 64, true),
        ("y", 64, false),
    ] {
        reg.register(
            &format!("_ZNSt3__113basic_ostreamIcNS_11char_traitsIcEEElsE{symbol}"),
            stub_handler(move |a, mem, _| insert(mem, a.args[0], a.args[1], bits, signed)),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{CpuState, Machine};
    const ENTRY: u64 = 0x1000;
    const INSERT: u64 = 0x3000;
    const WRITE: u64 = 0x3004;
    const STREAM: u64 = 0x4000;
    const IOS: u64 = STREAM + 0x100;
    const BUF: u64 = 0x4500;
    const VTABLE: u64 = 0x4800;
    const BVT: u64 = 0x4900;
    const SYMBOL: &str = "__ZNSt3__113basic_ostreamIcNS_11char_traitsIcEEElsEi";
    fn setup() -> GuestMemory {
        let mut m = GuestMemory::new();
        m.map_region(0x1000, 0x5000);
        m.write_u32(ENTRY, 0xd61f0040).unwrap(); // br x2
        m.write_u64(STREAM, VTABLE).unwrap();
        m.write_u64(VTABLE - 24, 0x100).unwrap();
        m.write_u32(IOS + 8, 0x1002).unwrap();
        m.write_u32(IOS + 144, u32::MAX).unwrap();
        m.write_u64(IOS + 40, BUF).unwrap();
        m.write_u64(BUF, BVT).unwrap();
        m.write_u64(BVT + 0x60, WRITE).unwrap();
        m
    }
    #[test]
    fn integer_format_sign_base_prefix_alignment() {
        for (n, b, s, f, w, fill, out) in [
            (1, 1, false, 2, 0, b' ', "1"),
            (0, 1, false, 1, 7, b'_', "__false"),
            (1, 1, false, 0x21, 7, b'_', "true___"),
            (u64::from(u32::MAX), 32, true, 2, 0, b' ', "-1"),
            (u64::from(u32::MAX), 32, true, 0x4208, 0, b' ', "0XFFFFFFFF"),
            (12, 32, true, 0x812, 6, b'0', "+00012"),
            (7, 32, false, 0x260, 5, b'_', "07___"),
            (
                i64::MIN as u64,
                64,
                true,
                2,
                0,
                b' ',
                "-9223372036854775808",
            ),
        ] {
            assert_eq!(integer_text(n, b, s, f, w, fill).unwrap(), out.as_bytes());
        }
        assert!(integer_text(1, 32, true, 2, MAX_WIDTH as i64 + 1, b' ').is_none());
    }
    #[test]
    fn real_guest_virtual_write_and_chained_receiver() {
        let m = setup();
        let imports = vec![
            ResolvedImport {
                name: SYMBOL.into(),
                library: None,
                stub_addr: INSERT,
                known: true,
            },
            ResolvedImport {
                name: "__ZNSt3__115basic_streambufIcNS_11char_traitsIcEEE6xsputnEPKcl".into(),
                library: None,
                stub_addr: WRITE,
                known: true,
            },
        ];
        let mut machine = Machine::new(
            CpuState::new(ENTRY, 0x5f00),
            m,
            StubRegistry::with_builtins(),
            imports,
        );
        assert!(machine
            .call_guest_callback(ENTRY, &[STREAM, (-42i32) as u32 as u64, INSERT], &[], 100)
            .is_ok());
        assert_eq!(
            super::super::read(&machine.memory, BUF + 64).unwrap(),
            b"-42"
        );
        assert_eq!(machine.memory.scratch_reserved_bytes(), 0);
        assert!(machine
            .call_guest_callback(ENTRY, &[STREAM, 7, INSERT], &[], 100)
            .is_ok());
        assert_eq!(
            super::super::read(&machine.memory, BUF + 64).unwrap(),
            b"-427"
        );
    }
    #[test]
    fn invalid_buffer_sets_stream_state_without_fake_write() {
        let mut m = setup();
        m.write_u64(IOS + 40, 0).unwrap();
        assert_eq!(
            insert(&mut m, STREAM, 7, 32, true),
            StubOutcome::Return(STREAM)
        );
        assert_eq!(m.read_u32(IOS + 32).unwrap(), 5);
        assert_eq!(m.scratch_reserved_bytes(), 0);
        assert_eq!(insert(&mut m, 0, 7, 32, true), StubOutcome::Exit(134));
    }
}
