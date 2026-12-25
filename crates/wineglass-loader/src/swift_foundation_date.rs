//! Foundation.Date layout metadata for the observed resilient accessor. Apple
//! Swift Foundation Date.swift (Swift 5.0) stores one TimeInterval (Double)
//! since the reference date. Its sole scalar field has complete layout and
//! no runtime dependencies. Field reflection and conformances are not modeled.
use super::{swift_pod, LoaderError, Result};
use wineglass_runtime::GuestMemory;
pub(super) const ACCESSOR: &str = "_$s10Foundation4DateVMa";
pub(super) const NOMINAL: &str = "_$s10Foundation4DateVMn";
pub(super) const METADATA: &str = "_$s10Foundation4DateVN";
pub(super) const VWT: &str = "_$s10Foundation4DateVWV";
pub(super) const SYMBOLS: [&str; 4] = [ACCESSOR, NOMINAL, METADATA, VWT];
pub(super) fn supports(name: &str, lib: Option<&str>) -> bool {
    SYMBOLS.contains(&name)
        && matches!(
            lib,
            Some("/usr/lib/swift/libswiftFoundation.dylib" | "@rpath/libswiftFoundation.dylib")
        )
}
fn rel(m: &mut GuestMemory, p: u64, t: u64) -> Result<()> {
    let d = i32::try_from(i128::from(t) - i128::from(p))
        .map_err(|_| LoaderError::Data("Date metadata relative address overflow"))?;
    m.write_u32(p, d as u32)?;
    Ok(())
}
pub(super) fn bind(m: &mut GuestMemory) -> Result<[u64; 4]> {
    // Date is a scalar Double-shaped POD. Reuse the proven real guest scalar
    // VWT, but Date has its own canonical metadata address and descriptor.
    let scalar = swift_pod::bind(m, "_$sSdN")?
        .ok_or(LoaderError::Data("Date scalar witnesses unavailable"))?;
    let vwt = m.read_u64(scalar - 8)?;
    bind_nominal(m, vwt, b"Date\0", true)
}

pub(super) fn bind_nominal(
    m: &mut GuestMemory,
    vwt: u64,
    name: &[u8],
    complete: bool,
) -> Result<[u64; 4]> {
    let base = m
        .allocate_scratch(4096)
        .ok_or(LoaderError::Data("no space for Date metadata"))?;
    let meta = base + 0x100;
    let desc = base + 0x200;
    let module = base + 0x240;
    let module_name = base + 0x280;
    let type_name = base + 0x2a0;
    let accessor = base + 0x300;
    m.write_bytes(module_name, b"Foundation\0")?;
    m.write_bytes(type_name, name)?;
    m.write_u32(module, 0)?;
    rel(m, module + 8, module_name)?;
    m.write_u32(desc, 0x51)?;
    rel(m, desc + 4, module)?;
    rel(m, desc + 8, type_name)?;
    rel(m, desc + 12, accessor)?;
    m.write_u32(desc + 16, 0)?; // no field reflection descriptor
    m.write_u32(desc + 20, 1)?;
    m.write_u32(desc + 24, 2)?; // sole Double field, offset vector at word 2
    m.write_u64(meta - 8, vwt)?;
    m.write_u64(meta, 0x200)?;
    m.write_u64(meta + 8, desc)?;
    m.write_u64(meta + 16, 0)?;
    // MetadataRequest low byte is requested state; 0x3f=layout complete.
    // Complete/NonTransitiveComplete are not promised by this scoped model.
    for (i, w) in [
        0x12001c08u32,
        0x7100fd1f,
        0x54000083,
        0x580000a0,
        0xd28007e1,
        0xd65f03c0,
        0xd4200000,
        0xd503201f,
    ]
    .into_iter()
    .enumerate()
    {
        m.write_u32(accessor + i as u64 * 4, w)?;
    }
    if complete {
        // Date and UUID are fully initialized, non-generic scalar values; no runtime
        // field layout dependency. MetadataResponse state is Complete (0).
        for (i, w) in [0x58000080u32, 0xd2800001, 0xd65f03c0, 0xd503201f]
            .into_iter()
            .enumerate()
        {
            m.write_u32(accessor + (i as u64) * 4, w)?;
        }
        m.write_u64(accessor + 16, meta)?;
    }
    m.write_u64(accessor + 32, meta)?;
    Ok([accessor, desc, meta, vwt])
}
