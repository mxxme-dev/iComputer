//! Scoped, executable Swift.String: Equatable and Hashable conformances.
//! Layout: Swift 5.10 Metadata.h, MetadataValues.h, GenMeta.cpp,
//! SILWitnessVisitor.h, GenCall.cpp; Hashable.swift and Equatable.swift.
//! These are local ABI records, not a loaded Apple SDK. Field reflection and
//! resilient default-witness synthesis are intentionally not implemented.
use super::{LoaderError, Result};
use wineglass_runtime::GuestMemory;

pub(super) const EQUATABLE_PROTOCOL: &str = "_$sSQMp";
pub(super) const HASHABLE_PROTOCOL: &str = "_$sSHMp";
pub(super) const NOMINAL: &str = "_$sSSMn";
pub(super) const EQUATABLE_CONFORMANCE: &str = "_$sSSSQsMc";
pub(super) const HASHABLE_CONFORMANCE: &str = "_$sSSSHsMc";
pub(super) const EQUATABLE_TABLE: &str = "_$sSSSQsWP";
pub(super) const HASHABLE_TABLE: &str = "_$sSSSHsWP";
pub(super) const DATA_SYMBOLS: [&str; 7] = [
    EQUATABLE_PROTOCOL,
    HASHABLE_PROTOCOL,
    NOMINAL,
    EQUATABLE_CONFORMANCE,
    HASHABLE_CONFORMANCE,
    EQUATABLE_TABLE,
    HASHABLE_TABLE,
];

pub(super) const CALLBACKS: [&str; 4] = [
    "wineglass_swift_string_equal_indirect",
    "_$sSS9hashValueSivg",
    "_$sSS4hash4intoys6HasherVz_tF",
    "wineglass_swift_string_raw_hash",
];

#[derive(Clone, Copy)]
pub(super) struct Callables {
    pub equal_indirect: u64, // x0,x1 point to both Swift.String values
    pub hash_value: u64,     // concrete x0,x1 String words
    pub hash_into: u64,      // x0 Hasher*, x1,x2 String words
    pub raw_hash: u64,       // x0 seed, x1,x2 String words
}
fn rel(mem: &mut GuestMemory, field: u64, target: u64) -> Result<()> {
    let delta = i32::try_from(i128::from(target) - i128::from(field))
        .map_err(|_| LoaderError::Data("Swift conformance relative pointer overflow"))?;
    if delta == 0 {
        return Err(LoaderError::Data("null Swift conformance relative pointer"));
    }
    mem.write_u32(field, delta as u32)?;
    Ok(())
}
fn thunk(mem: &mut GuestMemory, at: u64, words: &[u32], target: u64) -> Result<u64> {
    if target == 0 || !mem.is_mapped(target, 4) || words.len() % 2 != 0 {
        return Err(LoaderError::Data("invalid Swift String witness callback"));
    }
    for (i, w) in words.iter().enumerate() {
        mem.write_u32(at + i as u64 * 4, *w)?;
    }
    mem.write_u64(at + words.len() as u64 * 4, target)?;
    Ok(at)
}
fn header(
    mem: &mut GuestMemory,
    addr: u64,
    module: u64,
    name: u64,
    sig: u32,
    req: u32,
) -> Result<()> {
    // Unique v0 protocol descriptor; Any class constraint, resilient protocol.
    mem.write_u32(addr, 0x00030043)?;
    rel(mem, addr + 4, module)?;
    rel(mem, addr + 8, name)?;
    mem.write_u32(addr + 12, sig)?;
    mem.write_u32(addr + 16, req)?;
    mem.write_u32(addr + 20, 0)?; // no associated types
    Ok(())
}
fn conformance(
    mem: &mut GuestMemory,
    addr: u64,
    protocol: u64,
    nominal: u64,
    witness: u64,
) -> Result<()> {
    rel(mem, addr, protocol)?;
    rel(mem, addr + 4, nominal)?;
    rel(mem, addr + 8, witness)?;
    mem.write_u32(addr + 12, 0)?; // direct nominal type, unconditional, no retroactive or generic state
    mem.write_u64(witness, addr)?;
    Ok(())
}

/// Returns actual data addresses, in DATA_SYMBOLS order. A table is never
/// published until all four verified functions and genuine String VWT exist.
pub(super) fn bind(mem: &mut GuestMemory, metadata: u64, c: Callables) -> Result<[u64; 7]> {
    if !mem.is_mapped(
        metadata
            .checked_sub(8)
            .ok_or(LoaderError::Data("invalid String metadata"))?,
        32,
    ) || mem.read_u64(metadata)? != 0x200
        || mem.read_u64(metadata + 8)? != 0
    {
        return Err(LoaderError::Data(
            "unrecognized String metadata address point",
        ));
    }
    let vwt = mem.read_u64(metadata - 8)?;
    if !mem.is_mapped(vwt, 88)
        || mem.read_u64(vwt + 0x40)? != 16
        || mem.read_u64(vwt + 0x48)? != 16
        || mem.read_u32(vwt + 0x50)? != 0x10007
    {
        return Err(LoaderError::Data("unrecognized String value witnesses"));
    }
    let base = mem
        .allocate_scratch(4096)
        .ok_or(LoaderError::Data("no space for Swift String conformances"))?;
    let module = base + 0x100;
    let nominal = base + 0x140;
    let eq_proto = base + 0x180;
    let hash_proto = base + 0x200;
    let eq_conf = base + 0x280;
    let hash_conf = base + 0x2a0;
    let eq_table = base + 0x2c0;
    let hash_table = base + 0x2e0;
    let swift_name = base + 0x380;
    let string_name = base + 0x390;
    let eq_name = base + 0x3a0;
    let hash_name = base + 0x3b0;
    let self_mangled = base + 0x3c0;
    for (p, s) in [
        (swift_name, b"Swift\0".as_slice()),
        (string_name, b"String\0".as_slice()),
        (eq_name, b"Equatable\0".as_slice()),
        (hash_name, b"Hashable\0".as_slice()),
        (self_mangled, b"x\0".as_slice()),
    ] {
        mem.write_bytes(p, s)?;
    }
    // Context descriptor: module, no parent, actual module name.
    mem.write_u32(module, 0)?;
    mem.write_u32(module + 4, 0)?;
    rel(mem, module + 8, swift_name)?;
    // Struct descriptor, Swift.String, one stored _guts at offset zero.
    // The metadata accessor is an executable MetadataResponse thunk; the
    // field reflection descriptor is intentionally absent.
    let accessor = base + 0x400;
    mem.write_u32(accessor, 0x58000080)?; // ldr x0,metadata literal @+16
    mem.write_u32(accessor + 4, 0xd2800001)?; // mov x1,#0 (complete)
    mem.write_u32(accessor + 8, 0xd65f03c0)?; // ret
    mem.write_u32(accessor + 12, 0xd503201f)?;
    mem.write_u64(accessor + 16, metadata)?;
    mem.write_u32(nominal, 0x51)?;
    rel(mem, nominal + 4, module)?;
    rel(mem, nominal + 8, string_name)?;
    rel(mem, nominal + 12, accessor)?;
    mem.write_u32(nominal + 16, 0)?;
    mem.write_u32(nominal + 20, 1)?;
    mem.write_u32(nominal + 24, 2)?; // field offset vector lives at metadata + 2 words
                                     // Protocol requirements: Equatable static ==; Hashable inherits it then
                                     // hashValue getter, hash(into:) and _rawHashValue(seed:) in source order.
    header(mem, eq_proto, module, eq_name, 0, 1)?;
    mem.write_u32(eq_proto + 24, 1)?; // static method, no default
    mem.write_u32(eq_proto + 28, 0)?;
    header(mem, hash_proto, module, hash_name, 1, 4)?;
    // GenericRequirementDescriptor for Self: Equatable, one key witness arg.
    mem.write_u32(hash_proto + 24, 0x80)?;
    rel(mem, hash_proto + 28, self_mangled)?;
    rel(mem, hash_proto + 32, eq_proto)?;
    for (i, flags) in [0u32, 0x13, 0x11, 0x11].into_iter().enumerate() {
        mem.write_u32(hash_proto + 36 + i as u64 * 8, flags)?;
        // No generic resilient defaults are exposed by this scoped model.
        mem.write_u32(hash_proto + 40 + i as u64 * 8, 0)?;
    }
    conformance(mem, eq_conf, eq_proto, nominal, eq_table)?;
    conformance(mem, hash_conf, hash_proto, nominal, hash_table)?;
    // Equatable == has explicit indirect operands. Instance witnesses use
    // SwiftSelf x20 pointing at the abstract Self value; concrete methods
    // expect its two words in ordinary argument registers.
    let eq = thunk(
        mem,
        base + 0x440,
        &[0x58000050, 0xd61f0200],
        c.equal_indirect,
    )?;
    let hv = thunk(
        mem,
        base + 0x480,
        &[0xa9400680, 0x58000070, 0xd61f0200, 0xd503201f],
        c.hash_value,
    )?;
    let hi = thunk(
        mem,
        base + 0x4c0,
        &[0xa9400a81, 0x58000070, 0xd61f0200, 0xd503201f],
        c.hash_into,
    )?;
    let raw = thunk(
        mem,
        base + 0x500,
        &[0xa9400a81, 0x58000070, 0xd61f0200, 0xd503201f],
        c.raw_hash,
    )?;
    mem.write_u64(eq_table + 8, eq)?;
    for (i, ptr) in [eq_table, hv, hi, raw].into_iter().enumerate() {
        mem.write_u64(hash_table + 8 + i as u64 * 8, ptr)?;
    }
    mem.write_u64(metadata + 8, nominal)?;
    mem.write_u64(metadata + 16, 0)?; // _guts starts at byte zero
    Ok([
        eq_proto, hash_proto, nominal, eq_conf, hash_conf, eq_table, hash_table,
    ])
}
