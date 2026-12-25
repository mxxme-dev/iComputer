//! Scoped Swift AnyHashable(String).  Forty bytes: inline two-word String
//! payload, reserved word, private String box metadata and witness identity.
//! All copy/take/destroy operations forward to the actual String VWT, while
//! hashing and equality reuse the process-seeded String implementation.
use super::{
    stub_handler, GuestCallback, GuestCallbackResult, GuestMemory, StubOutcome, StubRegistry,
};
use wineglass_runtime::stubs::{StubArgs, StubHandler};
const KEY: &str = "_$ss11AnyHashableVN";
const HASH: &str = "_$ss11AnyHashableVSHsWP";
const STRING: &str = "_$sSSN";
const BOX: &str = "wineglass_swift_any_hashable_string_box_metadata";
const BOX_WITNESS: &str = "wineglass_swift_any_hashable_string_box_witness";
fn named(a: &StubArgs, p: u64, n: &str) -> bool {
    a.addr_names.get(&p).is_some_and(|s| s == n)
}
fn unique(a: &StubArgs, n: &str, valid: impl Fn(u64) -> bool) -> Option<u64> {
    let mut it = a
        .addr_names
        .iter()
        .filter_map(|(&p, s)| (s == n && valid(p)).then_some(p));
    let p = it.next()?;
    it.next().is_none().then_some(p)
}
fn rel(m: &GuestMemory, p: u64) -> Option<u64> {
    p.checked_add_signed(m.read_u32(p).ok()? as i32 as i64)
}
fn shape(m: &GuestMemory, p: u64, size: u64, flags: u32) -> Option<u64> {
    if !m.is_mapped(p.checked_sub(8)?, 32) || m.read_u64(p).ok()? != 0x200 {
        return None;
    }
    let w = m.read_u64(p - 8).ok()?;
    if !m.is_mapped(w, 88)
        || m.read_u64(w + 64).ok()? != size
        || m.read_u64(w + 72).ok()? != size
        || m.read_u32(w + 80).ok()? != flags
    {
        return None;
    }
    Some(w)
}
fn descriptor(m: &GuestMemory, p: u64, name: &[u8]) -> Option<u64> {
    let d = m.read_u64(p.checked_add(8)?).ok()?;
    if !m.is_mapped(d, 28) || m.read_u32(d).ok()? != 0x51 {
        return None;
    }
    let n = rel(m, d + 8)?;
    (m.read_bytes(n, name.len()).ok()?.as_slice() == name).then_some(d)
}
pub(super) fn valid_key_layout(m: &GuestMemory, key: u64) -> bool {
    shape(m, key, 40, 0x30007).is_some() && descriptor(m, key, b"AnyHashable\0").is_some()
}
pub(super) fn valid_metadata(m: &GuestMemory, key: u64, hash: u64) -> bool {
    if !valid_key_layout(m, key) || !m.is_mapped(hash, 40) {
        return false;
    }
    let Some(c) = m.read_u64(hash).ok().filter(|&c| m.is_mapped(c, 16)) else {
        return false;
    };
    let Some(d) = descriptor(m, key, b"AnyHashable\0") else {
        return false;
    };
    rel(m, c + 4) == Some(d)
        && rel(m, c + 8) == Some(hash)
        && rel(m, c).is_some_and(|p| m.is_mapped(p, 24))
        && (1..5).all(|i| {
            m.read_u64(hash + i * 8)
                .ok()
                .is_some_and(|f| f != 0 && m.is_mapped(f, 4))
        })
}
pub(super) fn valid_key(a: &StubArgs, m: &GuestMemory, key: u64) -> bool {
    named(a, key, KEY) && valid_key_layout(m, key)
}
pub(super) fn valid_hash(a: &StubArgs, m: &GuestMemory, key: u64, hash: u64) -> bool {
    valid_key(a, m, key) && named(a, hash, HASH) && valid_metadata(m, key, hash)
}
fn string_meta(a: &StubArgs, m: &GuestMemory) -> Option<u64> {
    unique(a, STRING, |p| shape(m, p, 16, 0x10007).is_some())
}
fn box_identity(a: &StubArgs, m: &GuestMemory) -> Option<(u64, u64, u64)> {
    let string = string_meta(a, m)?;
    let w = shape(m, string, 16, 0x10007)?;
    let b = unique(a, BOX, |p| {
        shape(m, p, 16, 0x10007) == Some(w)
            && descriptor(m, p, b"_ConcreteHashableBox<String>\0").is_some()
    })?;
    let t = unique(a, BOX_WITNESS, |p| m.read_u64(p).ok() == Some(b))?;
    Some((string, b, t))
}
pub(super) fn decode_string(a: &StubArgs, m: &GuestMemory, p: u64) -> Option<(u64, u64)> {
    let (_, b, t) = box_identity(a, m)?;
    if p % 8 != 0
        || !m.is_mapped(p, 40)
        || m.read_u64(p + 16).ok()? != 0
        || m.read_u64(p + 24).ok()? != b
        || m.read_u64(p + 32).ok()? != t
    {
        return None;
    }
    let lo = m.read_u64(p).ok()?;
    let hi = m.read_u64(p + 8).ok()?;
    super::swift_hasher::string(m, lo, hi)?;
    Some((lo, hi))
}
fn fail() -> StubOutcome {
    eprintln!("[Swift] unsupported or invalid AnyHashable(String) box");
    StubOutcome::Exit(134)
}
fn forward(
    a: &StubArgs,
    m: &mut GuestMemory,
    dst: u64,
    src: u64,
    slot: u64,
    source_is_box: bool,
) -> Option<StubOutcome> {
    let (meta, b, t) = box_identity(a, m)?;
    let vwt = shape(m, meta, 16, 0x10007)?;
    if source_is_box {
        decode_string(a, m, src)?;
    } else {
        super::swift_hasher::string(m, m.read_u64(src).ok()?, m.read_u64(src + 8).ok()?)?;
    }
    if dst % 8 != 0
        || !m.is_mapped(dst, 40)
        || src % 8 != 0
        || !m.is_mapped(src, if source_is_box { 40 } else { 16 })
    {
        return None;
    }
    if dst == src && source_is_box && matches!(slot, 24 | 40) {
        return Some(StubOutcome::Return(dst));
    }
    if dst < src.saturating_add(if source_is_box { 40 } else { 16 }) && src < dst.saturating_add(40)
    {
        return None;
    }
    if matches!(slot, 24 | 40) {
        decode_string(a, m, dst)?;
    }
    let code = m.read_u64(vwt + slot).ok()?;
    if code == 0 || !m.is_mapped(code, 4) {
        return None;
    }
    Some(StubOutcome::GuestCallback(GuestCallback::new(
        code,
        [dst, src, meta, 0, 0, 0, 0, 0],
        move |r, m| {
            if r.x[0] != dst
                || m.write_u64(dst + 16, 0).is_err()
                || m.write_u64(dst + 24, b).is_err()
                || m.write_u64(dst + 32, t).is_err()
            {
                return GuestCallbackResult::Fail("invalid String box copy");
            }
            GuestCallbackResult::Return(if source_is_box { dst } else { 1 })
        },
    )))
}
fn invoke(
    h: &Option<StubHandler>,
    a: &StubArgs,
    m: &mut GuestMemory,
    o: &mut Vec<u8>,
    name: &'static str,
    params: [u64; 8],
) -> StubOutcome {
    let Some(h) = h else {
        return fail();
    };
    let mut args = a.clone();
    args.name = name;
    args.args = params;
    args.all_regs[..8].copy_from_slice(&params);
    (h.lock().unwrap())(&args, m, o)
}
pub(super) fn install(reg: &mut StubRegistry) {
    let prior = reg.registered_handler("swift_dynamicCast");
    reg.register(
        "swift_dynamicCast",
        stub_handler(move |a, m, o| {
            let [dst, src, source, target, flags, ..] = a.args;
            if !named(a, target, KEY) {
                return prior
                    .as_ref()
                    .map_or_else(fail, |h| (h.lock().unwrap())(a, m, o));
            }
            if !valid_key(a, m, target) || string_meta(a, m) != Some(source) || flags & !7 != 0 {
                return fail();
            }
            // Flags TakeOnSuccess=2; initialize-with-take consumes the compiler's
            // retained String temporary. Non-taking cast invokes real copy VWT.
            forward(a, m, dst, src, if flags & 2 != 0 { 32 } else { 16 }, false)
                .unwrap_or_else(fail)
        }),
    );
    for (name, slot) in [
        ("wineglass_swift_any_hashable_copy", 16),
        ("wineglass_swift_any_hashable_assign_copy", 24),
        ("wineglass_swift_any_hashable_take", 32),
        ("wineglass_swift_any_hashable_assign_take", 40),
    ] {
        reg.register(
            name,
            stub_handler(move |a, m, _| {
                if !valid_key(a, m, a.args[2]) {
                    return fail();
                }
                forward(a, m, a.args[0], a.args[1], slot, true).unwrap_or_else(fail)
            }),
        );
    }
    reg.register(
        "wineglass_swift_any_hashable_destroy",
        stub_handler(|a, m, _| {
            if !valid_key(a, m, a.args[1]) || decode_string(a, m, a.args[0]).is_none() {
                return fail();
            }
            let Some(meta) = string_meta(a, m) else {
                return fail();
            };
            let Some(w) = shape(m, meta, 16, 0x10007) else {
                return fail();
            };
            let Ok(code) = m.read_u64(w + 8) else {
                return fail();
            };
            StubOutcome::GuestCallback(GuestCallback::new(
                code,
                [a.args[0], meta, 0, 0, 0, 0, 0, 0],
                |_, _| GuestCallbackResult::Return(0),
            ))
        }),
    );
    let raw = reg.registered_handler("wineglass_swift_string_raw_hash");
    let hv = reg.registered_handler("$sSS9hashValueSivg");
    let hi = reg.registered_handler("$sSS4hash4intoys6HasherVz_tF");
    let eq = reg.registered_handler("wineglass_swift_string_equal_indirect");
    reg.register(
        "$ss11AnyHashableV13_rawHashValue4seedS2i_tF",
        stub_handler(move |a, m, o| {
            let Some((lo, hi)) = decode_string(a, m, a.all_regs[20]) else {
                return fail();
            };
            invoke(
                &raw,
                a,
                m,
                o,
                "wineglass_swift_string_raw_hash",
                [a.args[0], lo, hi, 0, 0, 0, 0, 0],
            )
        }),
    );
    reg.register(
        "wineglass_swift_any_hashable_hash_value",
        stub_handler(move |a, m, o| {
            let Some((lo, h)) = decode_string(a, m, a.all_regs[20]) else {
                return fail();
            };
            invoke(
                &hv,
                a,
                m,
                o,
                "$sSS9hashValueSivg",
                [lo, h, 0, 0, 0, 0, 0, 0],
            )
        }),
    );
    reg.register(
        "wineglass_swift_any_hashable_hash_into",
        stub_handler(move |a, m, o| {
            let Some((lo, h)) = decode_string(a, m, a.all_regs[20]) else {
                return fail();
            };
            invoke(
                &hi,
                a,
                m,
                o,
                "$sSS4hash4intoys6HasherVz_tF",
                [a.args[0], lo, h, 0, 0, 0, 0, 0],
            )
        }),
    );
    reg.register(
        "wineglass_swift_any_hashable_equal",
        stub_handler(move |a, m, o| {
            if decode_string(a, m, a.args[0]).is_none() || decode_string(a, m, a.args[1]).is_none()
            {
                return fail();
            }
            invoke(
                &eq,
                a,
                m,
                o,
                "wineglass_swift_string_equal_indirect",
                a.args,
            )
        }),
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};
    use wineglass_runtime::{CpuState, Machine, ResolvedImport};
    #[test]
    fn any_hashable_string_cast_and_witnesses_preserve_ownership_and_same_hash() {
        let mut m = GuestMemory::new();
        for p in [0x10000, 0x20000, 0x7000] {
            m.map_region(p, 0x1000);
        }
        let (string, key, box_meta, box_witness) = (0x10100, 0x10200, 0x10300, 0x10400);
        let (sv, kv) = (0x10500, 0x10600);
        for (meta, vwt, size, flags) in [
            (string, sv, 16, 0x10007),
            (box_meta, sv, 16, 0x10007),
            (key, kv, 40, 0x30007),
        ] {
            m.write_u64(meta - 8, vwt).unwrap();
            m.write_u64(meta, 0x200).unwrap();
            m.write_u64(vwt + 64, size).unwrap();
            m.write_u64(vwt + 72, size).unwrap();
            m.write_u32(vwt + 80, flags).unwrap();
        }
        for (meta, desc, name, bytes) in [
            (key, 0x10700, 0x10800, b"AnyHashable\0".as_slice()),
            (
                box_meta,
                0x10740,
                0x10840,
                b"_ConcreteHashableBox<String>\0".as_slice(),
            ),
        ] {
            m.write_u64(meta + 8, desc).unwrap();
            m.write_u32(desc, 0x51).unwrap();
            m.write_u32(desc + 8, (name - desc - 8) as u32).unwrap();
            m.write_bytes(name, bytes).unwrap();
        }
        m.write_u64(box_witness, box_meta).unwrap();
        let mut reg = StubRegistry::new();
        super::super::swift_hasher::install(&mut reg);
        install(&mut reg);
        let events = Arc::new(Mutex::new(Vec::new()));
        let mut imports = vec![];
        for (i, (name, slot)) in [
            ("fixture_copy", 16),
            ("fixture_take", 32),
            ("fixture_destroy", 8),
        ]
        .into_iter()
        .enumerate()
        {
            let p = 0x7000 + i as u64 * 16;
            m.write_u64(sv + slot, p).unwrap();
            let e = events.clone();
            reg.register(
                name,
                stub_handler(move |a, m, _| {
                    e.lock().unwrap().push(slot);
                    if slot != 8 {
                        let bytes = m.read_bytes(a.args[1], 16).unwrap();
                        m.write_bytes(a.args[0], &bytes).unwrap();
                    }
                    StubOutcome::Return(a.args[0])
                }),
            );
            imports.push(ResolvedImport {
                name: name.into(),
                library: None,
                stub_addr: p,
                known: true,
            });
        }
        for (p, name) in [
            (string, STRING),
            (key, KEY),
            (box_meta, BOX),
            (box_witness, BOX_WITNESS),
            (0x7100, "_swift_dynamicCast"),
            (0x7110, "wineglass_swift_any_hashable_copy"),
            (0x7120, "wineglass_swift_any_hashable_destroy"),
            (0x7130, "_$ss11AnyHashableV13_rawHashValue4seedS2i_tF"),
            (0x7140, "wineglass_swift_string_raw_hash"),
        ] {
            imports.push(ResolvedImport {
                name: name.into(),
                library: None,
                stub_addr: p,
                known: true,
            });
        }
        let (src, dst, copy) = (0x10900, 0x10980, 0x10a00);
        let lo = 0x00636261;
        let hi = 0xe300000000000000;
        m.write_u64(src, lo).unwrap();
        m.write_u64(src + 8, hi).unwrap();
        reg.set_resolved_imports(&imports);
        let mut machine = Machine::new(CpuState::new(0, 0x20ff0), m, reg, imports);
        assert_eq!(
            machine
                .call_guest(0x7100, &[dst, src, string, key, 7], &[], 128)
                .unwrap()
                .exit_code,
            1
        );
        assert_eq!(machine.memory.read_u64(dst + 24).unwrap(), box_meta);
        assert_eq!(machine.memory.read_u64(dst + 32).unwrap(), box_witness);
        machine.cpu.x[20] = dst;
        let hash = machine
            .call_guest(0x7130, &[0x1234], &[], 128)
            .unwrap()
            .exit_code;
        assert_eq!(
            hash,
            machine
                .call_guest(0x7140, &[0x1234, lo, hi], &[], 128)
                .unwrap()
                .exit_code
        );
        machine
            .call_guest(0x7110, &[copy, dst, key], &[], 128)
            .unwrap();
        assert_eq!(
            machine.memory.read_bytes(copy, 40).unwrap(),
            machine.memory.read_bytes(dst, 40).unwrap()
        );
        machine.call_guest(0x7120, &[copy, key], &[], 128).unwrap();
        assert_eq!(*events.lock().unwrap(), [32, 16, 8]);
        // A corrupt witness identity fails before reaching the real String VWT.
        machine.memory.write_u64(copy + 32, 0).unwrap();
        assert!(machine.call_guest(0x7120, &[copy, key], &[], 128).is_err());
    }
}
