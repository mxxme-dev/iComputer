//! A narrowly validated lookup of compiler-emitted, unconditional Swift
//! conformance tables. This does not instantiate generic tables, resolve
//! conformances provided by missing SDK libraries, or synthesize witnesses.
use super::{GuestMemory, StubOutcome};
use wineglass_runtime::stubs::StubArgs;

// Swift's stable 64-bit ABI: descriptor kind occupies the low five bits.
const GENERIC: u32 = 0x80;
const MAX_REQUIREMENTS: u64 = 4096;

fn relative(mem: &GuestMemory, field: u64, indirectable: bool) -> Option<u64> {
    let raw = mem.read_u32(field).ok()?;
    if raw == 0 {
        return None;
    }
    let offset = (if indirectable { raw & !1 } else { raw }) as i32 as i64;
    let address = field.checked_add_signed(offset)?;
    if indirectable && raw & 1 != 0 {
        mem.read_u64(address).ok().filter(|p| *p != 0)
    } else {
        Some(address)
    }
}

fn guest_descriptor(mem: &GuestMemory, a: &StubArgs, ptr: u64, bytes: u64) -> bool {
    ptr != 0 && ptr % 4 == 0 && !a.addr_names.contains_key(&ptr) && mem.is_mapped(ptr, bytes)
}

fn nominal_descriptor(mem: &GuestMemory, a: &StubArgs, metadata: u64) -> Option<u64> {
    if metadata % 8 != 0 || !guest_descriptor(mem, a, metadata, 16) {
        return None;
    }
    let kind = mem.read_u64(metadata).ok()?;
    let (descriptor, expected_kind) = match kind {
        0x200 => (mem.read_u64(metadata.checked_add(8)?).ok()?, 0x11), // struct
        0x201 => (mem.read_u64(metadata.checked_add(8)?).ok()?, 0x12), // enum
        // Darwin native class metadata includes an Objective-C header. Only
        // accept a mapped ISA, Swift-refcounting flag and coherent class bounds.
        kind if kind > 0x7ff => {
            if !guest_descriptor(mem, a, kind, 8) || !mem.is_mapped(metadata, 72) {
                return None;
            }
            let flags = mem.read_u32(metadata.checked_add(40)?).ok()?;
            let class_size = u64::from(mem.read_u32(metadata.checked_add(56)?).ok()?);
            let address_point = u64::from(mem.read_u32(metadata.checked_add(60)?).ok()?);
            if flags & 2 == 0
                || address_point % 8 != 0
                || class_size % 8 != 0
                || class_size > 1024 * 1024
                || class_size.checked_sub(address_point)? < 72
                || !mem.is_mapped(metadata.checked_sub(address_point)?, class_size)
            {
                return None;
            }
            (mem.read_u64(metadata.checked_add(64)?).ok()?, 0x10)
        }
        _ => return None,
    };
    if !guest_descriptor(mem, a, descriptor, 12) {
        return None;
    }
    let flags = mem.read_u32(descriptor).ok()?;
    (flags & 0x1f == expected_kind && flags & GENERIC == 0).then_some(descriptor)
}

fn static_witness(mem: &GuestMemory, a: &StubArgs) -> Option<u64> {
    let conformance = a.args[0];
    if !guest_descriptor(mem, a, conformance, 16) {
        return None;
    }
    // +12 flags zero selects an unconditional, non-generic direct nominal
    // type reference (no resilient, conditional or foreign uniquing flags).
    if mem.read_u32(conformance.checked_add(12)?).ok()? != 0 {
        return None;
    }
    let type_descriptor = relative(mem, conformance.checked_add(4)?, false)?;
    if nominal_descriptor(mem, a, a.args[1])? != type_descriptor {
        return None;
    }
    let protocol = relative(mem, conformance, true)?;
    if !guest_descriptor(mem, a, protocol, 24) || mem.read_u32(protocol).ok()? & 0x1f != 3 {
        return None;
    }
    // ProtocolDescriptor.NumRequirements at +16; witness slot zero points
    // back to the exact ProtocolConformanceDescriptor.
    let count = u64::from(mem.read_u32(protocol.checked_add(16)?).ok()?);
    if count > MAX_REQUIREMENTS {
        return None;
    }
    let witness = relative(mem, conformance.checked_add(8)?, false)?;
    if witness % 8 != 0
        || !guest_descriptor(mem, a, witness, count.checked_add(1)?.checked_mul(8)?)
        || mem.read_u64(witness).ok()? != conformance
    {
        return None;
    }
    Some(witness)
}

// Loader-certified modeled String descriptors carry actual SDK data-symbol
// identities. Require the exact complete descriptor/table shape and executable
// thunk literals to identify our own conformance, not arbitrary named bytes.
fn is_symbol(a: &StubArgs, ptr: u64, name: &str) -> bool {
    a.addr_names
        .get(&ptr)
        .map(|s| s.strip_prefix('_').unwrap_or(s))
        == Some(name.strip_prefix('_').unwrap_or(name))
}
fn expected_thunk(mem: &GuestMemory, a: &StubArgs, ptr: u64, words: &[u32], target: &str) -> bool {
    ptr % 4 == 0
        && mem.is_mapped(ptr, (words.len() * 4 + 8) as u64)
        && words
            .iter()
            .enumerate()
            .all(|(i, w)| mem.read_u32(ptr + i as u64 * 4).ok() == Some(*w))
        && mem
            .read_u64(ptr + words.len() as u64 * 4)
            .ok()
            .is_some_and(|p| is_symbol(a, p, target))
}
fn modeled_string_table(
    mem: &GuestMemory,
    a: &StubArgs,
    conformance: u64,
    metadata: u64,
    hashable: bool,
) -> Option<u64> {
    let (conf_name, proto_name, table_name, count) = if hashable {
        ("$sSSSHsMc", "$sSHMp", "$sSSSHsWP", 4u64)
    } else {
        ("$sSSSQsMc", "$sSQMp", "$sSSSQsWP", 1u64)
    };
    if !is_symbol(a, conformance, conf_name)
        || !is_symbol(a, metadata, "$sSSN")
        || !mem.is_mapped(conformance, 16)
        || !mem.is_mapped(metadata, 24)
        || mem.read_u32(conformance + 12).ok()? != 0
        || mem.read_u64(metadata).ok()? != 0x200
    {
        return None;
    }
    let nominal = relative(mem, conformance + 4, false)?;
    if !is_symbol(a, nominal, "$sSSMn")
        || mem.read_u64(metadata + 8).ok()? != nominal
        || !mem.is_mapped(nominal, 28)
        || mem.read_u32(nominal).ok()? != 0x51
    {
        return None;
    }
    let protocol = relative(mem, conformance, true)?;
    if !is_symbol(a, protocol, proto_name)
        || !mem.is_mapped(protocol, 24)
        || mem.read_u32(protocol).ok()? != 0x00030043
        || u64::from(mem.read_u32(protocol + 16).ok()?) != count
    {
        return None;
    }
    let table = relative(mem, conformance + 8, false)?;
    if !is_symbol(a, table, table_name)
        || table % 8 != 0
        || !mem.is_mapped(table, (count + 1) * 8)
        || mem.read_u64(table).ok()? != conformance
    {
        return None;
    }
    if hashable {
        let eq = mem.read_u64(table + 8).ok()?;
        let eq_conf = mem.read_u64(eq).ok()?;
        if modeled_string_table(mem, a, eq_conf, metadata, false)? != eq {
            return None;
        }
        for (off, load, callback) in [
            (16, 0xa9400680, "$sSS9hashValueSivg"),
            (24, 0xa9400a81, "$sSS4hash4intoys6HasherVz_tF"),
            (32, 0xa9400a81, "wineglass_swift_string_raw_hash"),
        ] {
            if !expected_thunk(
                mem,
                a,
                mem.read_u64(table + off).ok()?,
                &[load, 0x58000070, 0xd61f0200, 0xd503201f],
                callback,
            ) {
                return None;
            }
        }
    } else if !expected_thunk(
        mem,
        a,
        mem.read_u64(table + 8).ok()?,
        &[0x58000050, 0xd61f0200],
        "wineglass_swift_string_equal_indirect",
    ) {
        return None;
    }
    Some(table)
}

fn imported_string_protocol(a: &StubArgs) -> bool {
    let name = |ptr| {
        a.addr_names
            .get(&ptr)
            .map(|s| s.strip_prefix('_').unwrap_or(s))
    };
    name(a.args[0]) == Some("$sSSSysMc") && name(a.args[1]) == Some("$sSSN")
}

pub(super) fn lookup(a: &StubArgs, mem: &GuestMemory) -> StubOutcome {
    if let Some(table) =
        super::swift_network_offline::status_equatable(a, mem, a.args[0], a.args[1])
    {
        return StubOutcome::Return(table);
    }
    if let Some(table) = static_witness(mem, a) {
        return StubOutcome::Return(table);
    }
    for hashable in [true, false] {
        if let Some(table) = modeled_string_table(mem, a, a.args[0], a.args[1], hashable) {
            return StubOutcome::Return(table);
        }
    }
    // Compatibility identity for a specific imported conformance consumed
    // only by the native StringProtocol bridge. It is not a real witness
    // table: never dereference it as protocol method dispatch or reuse it for
    // another conformance. The real SDK descriptor/table is unavailable.
    if imported_string_protocol(a) {
        let token = wineglass_runtime::HEAP_BASE + 0xFE00;
        if mem.is_mapped(token, 8) {
            eprintln!("[wineglass:swift] opaque String:StringProtocol bridge identity; witness dispatch unsupported");
            return StubOutcome::Return(token);
        }
    }
    eprintln!(
        "[wineglass:swift] unsupported swift_getWitnessTable descriptor=0x{:x} type=0x{:x} caller=0x{:x}",
        a.args[0], a.args[1], a.call_site
    );
    StubOutcome::Exit(134)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{collections::HashMap, sync::Arc};

    fn args() -> StubArgs<'static> {
        StubArgs {
            name: "swift_getWitnessTable",
            args: [0x1100, 0x1200, 0, 0, 0, 0, 0, 0],
            fp: [0; 8],
            call_site: 0,
            guest_pc: 0,
            on_main_thread: true,
            sp: 0,
            all_regs: [0; 31],
            addr_names: Arc::new(HashMap::new()),
        }
    }
    fn set_rel(mem: &mut GuestMemory, slot: u64, target: u64) {
        mem.write_u32(slot, (target as i64 - slot as i64) as i32 as u32)
            .unwrap();
    }
    fn fixture() -> GuestMemory {
        let mut mem = GuestMemory::new();
        mem.map_region(0x1000, 0x1000);
        set_rel(&mut mem, 0x1100, 0x1300);
        set_rel(&mut mem, 0x1104, 0x1400);
        set_rel(&mut mem, 0x1108, 0x1500);
        mem.write_u64(0x1200, 0x200).unwrap();
        mem.write_u64(0x1208, 0x1400).unwrap();
        mem.write_u32(0x1300, 3).unwrap();
        mem.write_u32(0x1310, 2).unwrap();
        mem.write_u32(0x1400, 0x11).unwrap();
        mem.write_u64(0x1500, 0x1100).unwrap();
        mem.write_u64(0x1508, 0x1800).unwrap();
        mem.write_u64(0x1510, 0x1820).unwrap();
        mem
    }
    #[test]
    fn static_conformance_table_is_returned_only_for_matching_metadata() {
        let mut mem = fixture();
        let a = args();
        assert_eq!(lookup(&a, &mem), StubOutcome::Return(0x1500));
        // Negative rel32 and an indirect protocol reference are valid too.
        mem.write_u64(0x1050, 0x1300).unwrap();
        mem.write_u32(0x1100, ((0x1050i64 - 0x1100) as i32 as u32) | 1)
            .unwrap();
        assert_eq!(lookup(&a, &mem), StubOutcome::Return(0x1500));
        mem.write_u64(0x1208, 0x1410).unwrap();
        assert_eq!(lookup(&a, &mem), StubOutcome::Exit(134));
    }
    #[test]
    fn native_class_metadata_requires_coherent_bounds_and_swift_root_shape() {
        let mut mem = fixture();
        let a = args();
        mem.write_u64(0x1200, 0x1600).unwrap(); // mapped ISA
        mem.write_u32(0x1228, 2).unwrap(); // Swift reference counting
        mem.write_u32(0x1238, 120).unwrap(); // class size
        mem.write_u32(0x123c, 24).unwrap(); // metadata address point
        mem.write_u64(0x1240, 0x1400).unwrap(); // type descriptor
        mem.write_u32(0x1400, 0x10).unwrap();
        assert_eq!(lookup(&a, &mem), StubOutcome::Return(0x1500));
        mem.write_u32(0x1238, 32).unwrap();
        assert_eq!(lookup(&a, &mem), StubOutcome::Exit(134));
    }
    #[test]
    fn unsupported_flags_import_slots_and_wrong_witness_header_are_not_fabricated() {
        let a = args();
        let mut mem = fixture();
        for flags in [1 << 17, 1 << 16, 1 << 8, 1 << 7, 8] {
            mem.write_u32(0x110c, flags).unwrap();
            assert_eq!(static_witness(&mem, &a), None);
        }
        mem.write_u32(0x110c, 0).unwrap();
        mem.write_u32(0x1400, 0x91).unwrap();
        assert_eq!(static_witness(&mem, &a), None);
        mem.write_u32(0x1400, 0x11).unwrap();
        mem.write_u64(0x1500, 0x1110).unwrap();
        assert_eq!(static_witness(&mem, &a), None);
        mem.write_u64(0x1500, 0x1100).unwrap();
        mem.write_u32(0x1310, 4097).unwrap();
        assert_eq!(static_witness(&mem, &a), None);
        mem.write_u32(0x1310, 2).unwrap();
        let mut a = a;
        a.addr_names = Arc::new(HashMap::from([(0x1100, "_$sExampleMc".into())]));
        assert_eq!(static_witness(&mem, &a), None);
    }
    #[test]
    fn modeled_string_conformance_requires_certified_complete_hash_and_equatable_tables() {
        let mut a = args();
        let mut mem = GuestMemory::new();
        mem.map_region(0x1000, 0x1000);
        let (meta, eqp, hp, nom, eqc, hc, eq, hash) = (
            0x1200, 0x1300, 0x1340, 0x1400, 0x1500, 0x1520, 0x1600, 0x1620,
        );
        mem.write_u64(meta, 0x200).unwrap();
        mem.write_u64(meta + 8, nom).unwrap();
        mem.write_u32(nom, 0x51).unwrap();
        for (p, n) in [(eqp, 1), (hp, 4)] {
            mem.write_u32(p, 0x30043).unwrap();
            mem.write_u32(p + 16, n).unwrap();
        }
        for (c, p, w) in [(eqc, eqp, eq), (hc, hp, hash)] {
            set_rel(&mut mem, c, p);
            set_rel(&mut mem, c + 4, nom);
            set_rel(&mut mem, c + 8, w);
            mem.write_u64(w, c).unwrap();
        }
        mem.write_u64(eq + 8, 0x1700).unwrap();
        for (i, p) in [eq, 0x1720, 0x1740, 0x1760].into_iter().enumerate() {
            mem.write_u64(hash + 8 + i as u64 * 8, p).unwrap();
        }
        let eq_code = [0x58000050, 0xd61f0200];
        for (i, v) in eq_code.into_iter().enumerate() {
            mem.write_u32(0x1700 + i as u64 * 4, v).unwrap();
        }
        mem.write_u64(0x1708, 0x1800).unwrap();
        for (p, load, target) in [
            (0x1720, 0xa9400680, 0x1810),
            (0x1740, 0xa9400a81, 0x1820),
            (0x1760, 0xa9400a81, 0x1830),
        ] {
            for (i, v) in [load, 0x58000070, 0xd61f0200, 0xd503201f]
                .into_iter()
                .enumerate()
            {
                mem.write_u32(p + i as u64 * 4, v).unwrap();
            }
            mem.write_u64(p + 16, target).unwrap();
        }
        a.args[0] = hc;
        a.args[1] = meta;
        a.addr_names = Arc::new(HashMap::from([
            (meta, "_$sSSN".into()),
            (nom, "_$sSSMn".into()),
            (eqp, "_$sSQMp".into()),
            (hp, "_$sSHMp".into()),
            (eqc, "_$sSSSQsMc".into()),
            (hc, "_$sSSSHsMc".into()),
            (eq, "_$sSSSQsWP".into()),
            (hash, "_$sSSSHsWP".into()),
            (0x1800, "wineglass_swift_string_equal_indirect".into()),
            (0x1810, "_$sSS9hashValueSivg".into()),
            (0x1820, "_$sSS4hash4intoys6HasherVz_tF".into()),
            (0x1830, "wineglass_swift_string_raw_hash".into()),
        ]));
        assert_eq!(lookup(&a, &mem), StubOutcome::Return(hash));
        a.args[0] = eqc;
        assert_eq!(lookup(&a, &mem), StubOutcome::Return(eq));
        a.args[0] = hc;
        for (field, wrong) in [
            (hash + 32, 0),
            (hash + 8, hash),
            (0x1770, 0x1820),
            (eq + 8, 0),
            (meta + 8, nom + 8),
        ] {
            let old = mem.read_u64(field).unwrap();
            mem.write_u64(field, wrong).unwrap();
            assert_eq!(lookup(&a, &mem), StubOutcome::Exit(134));
            mem.write_u64(field, old).unwrap();
        }
        mem.write_u32(0x1740, 0xd65f03c0).unwrap();
        assert_eq!(lookup(&a, &mem), StubOutcome::Exit(134));
        mem.write_u32(0x1740, 0xa9400a81).unwrap();
        assert_eq!(lookup(&a, &mem), StubOutcome::Return(hash));
    }

    #[test]
    fn imported_string_protocol_token_requires_both_exact_symbols() {
        let mut a = args();
        let mut mem = fixture();
        let token = wineglass_runtime::HEAP_BASE + 0xfe00;
        mem.map_region(token & !0xfff, 0x1000);
        a.args[0] = 0x7000;
        a.args[1] = 0x7010;
        a.addr_names = Arc::new(HashMap::from([
            (0x7000, "_$sSSSysMc".into()),
            (0x7010, "_$sSSN".into()),
        ]));
        assert_eq!(lookup(&a, &mem), StubOutcome::Return(token));
        a.args[1] = 0x7020;
        assert_eq!(lookup(&a, &mem), StubOutcome::Exit(134));
    }
}
