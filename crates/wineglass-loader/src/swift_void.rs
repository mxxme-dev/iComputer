//! ABI empty tuple (Swift.Void) metadata and trivial zero-sized witnesses.
//! SDK `_ $sytN` (without space) points to the full metadata record: guest
//! code adds one pointer word to get the Tuple metadata address point.
//! No bytes are touched by value copies/destruction. Optional<Void> single
//! empty case is a real one-byte tag; larger enum layouts explicitly trap.
use super::{LoaderError, Result};
use wineglass_runtime::GuestMemory;
pub(super) const METADATA: &str = "_$sytN";
pub(super) const VWT: &str = "_$sytWV";
pub(super) const BUILTIN_I64: &str = "_$sBi64_WV";
pub(super) const EMPTY_SET: &str = "__swiftEmptySetSingleton";
fn code(m: &mut GuestMemory, p: u64, w: &[u32]) -> Result<()> {
    for (i, &op) in w.iter().enumerate() {
        m.write_u32(p + i as u64 * 4, op)?;
    }
    Ok(())
}
pub(super) fn bind(m: &mut GuestMemory) -> Result<(u64, u64)> {
    let base = m
        .allocate_scratch(4096)
        .ok_or(LoaderError::Data("no space for Swift Void metadata"))?;
    let meta = base + 0x100;
    let vwt = base + 0x200;
    let ret = base + 0x300;
    let get = base + 0x320;
    let set = base + 0x360;
    code(m, ret, &[0xd65f03c0])?;
    // getEnumTagSinglePayload(value, emptyCases, metadata): zero payload bytes,
    // one optional tag byte only when one empty case is requested.
    code(
        m,
        get,
        &[
            0x7100043f, 0x54000108, 0x340000a1, 0x39400000, 0x7100041f, 0x54000088, 0xd65f03c0,
            0x52800000, 0xd65f03c0, 0xd4200000,
        ],
    )?;
    // storeEnumTagSinglePayload(value, tag, emptyCases, metadata).
    code(
        m,
        set,
        &[
            0x7100045f, 0x54000108, 0x7100043f, 0x540000c8, 0x34000062, 0x39000001, 0xd65f03c0,
            0x35000041, 0xd65f03c0, 0xd4200000,
        ],
    )?;
    for (i, p) in [ret, ret, ret, ret, ret, ret, get, set]
        .into_iter()
        .enumerate()
    {
        m.write_u64(vwt + i as u64 * 8, p)?;
    }
    m.write_u64(vwt + 64, 0)?;
    m.write_u64(vwt + 72, 1)?;
    m.write_u32(vwt + 80, 0)?;
    m.write_u32(vwt + 84, 0)?;
    m.write_u64(meta - 8, vwt)?;
    m.write_u64(meta, 0x301)?;
    m.write_u64(meta + 8, 0)?;
    m.write_u64(meta + 16, 0)?;
    m.mark_empty_tuple_metadata(meta);
    Ok((meta - 8, vwt))
}
/// Swift 5.10 GlobalObjects.cpp: the set singleton has a 56-byte fixed body
/// including heap header, followed by one bitmap word. ISA intentionally absent
/// in this local native-storage-only model (no Objective-C class dispatch).
pub(super) fn empty_set(m: &mut GuestMemory) -> Result<u64> {
    let p = m
        .allocate_scratch(64)
        .ok_or(LoaderError::Data("no space for Swift empty Set"))?;
    for (off, v) in [
        (0, 0),
        (8, 0x80000004ffffffff),
        (16, 0),
        (24, 0),
        (32, 0),
        (40, 0),
        (48, 1),
        (56, !1u64),
    ] {
        m.write_u64(p + off, v)?;
    }
    Ok(p)
}
