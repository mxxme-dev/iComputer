//! Scoped Swift.AnyHashable with one implemented concrete box: native String.
//! AnyHashable stores a 40-byte opaque protocol existential (3 payload words,
//! concrete metadata and witness). Its actual value witnesses forward through
//! the String box; unsupported concrete boxes fail instead of fabricating data.
use super::{LoaderError, Result};
use wineglass_runtime::GuestMemory;
pub(super) const SYMBOLS: [&str; 3] = [
    "_$ss11AnyHashableVN",
    "_$ss11AnyHashableVMn",
    "_$ss11AnyHashableVSHsWP",
];
pub(super) const BOX: &str = "wineglass_swift_any_hashable_string_box_metadata";
pub(super) const BOX_WITNESS: &str = "wineglass_swift_any_hashable_string_box_witness";
pub(super) const CALLBACKS: [&str; 9] = [
    "wineglass_swift_any_hashable_copy",
    "wineglass_swift_any_hashable_destroy",
    "wineglass_swift_any_hashable_assign_copy",
    "wineglass_swift_any_hashable_take",
    "wineglass_swift_any_hashable_assign_take",
    "wineglass_swift_any_hashable_equal",
    "wineglass_swift_any_hashable_hash_value",
    "wineglass_swift_any_hashable_hash_into",
    "_$ss11AnyHashableV13_rawHashValue4seedS2i_tF",
];
fn rel(m: &mut GuestMemory, p: u64, t: u64) -> Result<()> {
    let x = i32::try_from(t as i128 - p as i128)
        .map_err(|_| LoaderError::Data("AnyHashable relative pointer overflow"))?;
    if x == 0 {
        return Err(LoaderError::Data("null AnyHashable relative pointer"));
    }
    m.write_u32(p, x as u32)?;
    Ok(())
}
fn relative(m: &GuestMemory, p: u64) -> Result<u64> {
    p.checked_add_signed(m.read_u32(p)? as i32 as i64)
        .ok_or(LoaderError::Data("invalid AnyHashable relative source"))
}
pub(super) fn bind(
    m: &mut GuestMemory,
    string: u64,
    string_hash: u64,
    c: [u64; 9],
) -> Result<[u64; 5]> {
    let string_vwt = m.read_u64(string - 8)?;
    let string_desc = m.read_u64(string + 8)?;
    let module = relative(m, string_desc + 4)?;
    let hash_proto = relative(m, m.read_u64(string_hash)?)?;
    let eq_proto = relative(m, m.read_u64(m.read_u64(string_hash + 8)?)?)?;
    if m.read_u64(string_vwt + 64)? != 16
        || m.read_u64(string_vwt + 72)? != 16
        || c.iter().any(|&p| p == 0 || !m.is_mapped(p, 4))
    {
        return Err(LoaderError::Data("invalid AnyHashable prerequisites"));
    }
    let base = m
        .allocate_scratch(4096)
        .ok_or(LoaderError::Data("no space for AnyHashable"))?;
    let meta = base + 0x100;
    let desc = base + 0x140;
    let vwt = base + 0x200;
    let hash = base + 0x280;
    let hconf = base + 0x2c0;
    let eq = base + 0x300;
    let econf = base + 0x320;
    let box_meta = base + 0x380;
    let box_witness = base + 0x3c0;
    let name = base + 0x400;
    let box_desc = base + 0x420;
    let box_name = base + 0x460;
    let accessor = base + 0x500;
    let trap = base + 0x540;
    m.write_bytes(name, b"AnyHashable\0")?;
    m.write_bytes(box_name, b"_ConcreteHashableBox<String>\0")?;
    m.write_u32(accessor, 0x58000080)?;
    m.write_u32(accessor + 4, 0xd2800001)?;
    m.write_u32(accessor + 8, 0xd65f03c0)?;
    m.write_u32(accessor + 12, 0xd503201f)?;
    m.write_u64(accessor + 16, meta)?;
    m.write_u32(trap, 0xd4200000)?;
    m.write_u64(meta - 8, vwt)?;
    m.write_u64(meta, 0x200)?;
    m.write_u64(meta + 8, desc)?;
    m.write_u64(meta + 16, 0)?;
    m.write_u32(desc, 0x51)?;
    rel(m, desc + 4, module)?;
    rel(m, desc + 8, name)?;
    rel(m, desc + 12, accessor)?;
    m.write_u32(desc + 20, 1)?;
    m.write_u32(desc + 24, 2)?;
    for (i, p) in [c[0], c[1], c[0], c[2], c[3], c[4], trap, trap]
        .into_iter()
        .enumerate()
    {
        m.write_u64(vwt + i as u64 * 8, p)?;
    }
    m.write_u64(vwt + 64, 40)?;
    m.write_u64(vwt + 72, 40)?;
    m.write_u32(vwt + 80, 0x30007)?;
    m.write_u32(vwt + 84, 0)?;
    for (conf, proto, table) in [(hconf, hash_proto, hash), (econf, eq_proto, eq)] {
        rel(m, conf, proto)?;
        rel(m, conf + 4, desc)?;
        rel(m, conf + 8, table)?;
        m.write_u64(table, conf)?;
    }
    m.write_u64(eq + 8, c[5])?;
    for (i, p) in [eq, c[6], c[7], c[8]].into_iter().enumerate() {
        m.write_u64(hash + 8 + i as u64 * 8, p)?;
    }
    // Runtime-private concrete String box. It shares the genuine String VWT;
    // the witness identity is private and direct unknown box dispatch traps.
    m.write_u64(box_meta - 8, string_vwt)?;
    m.write_u64(box_meta, 0x200)?;
    m.write_u64(box_meta + 8, box_desc)?;
    m.write_u32(box_desc, 0x51)?;
    rel(m, box_desc + 4, module)?;
    rel(m, box_desc + 8, box_name)?;
    m.write_u32(box_desc + 20, 1)?;
    m.write_u64(box_witness, box_meta)?;
    for i in 1..8 {
        m.write_u64(box_witness + i * 8, trap)?;
    }
    Ok([meta, desc, hash, box_meta, box_witness])
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn any_hashable_loader_has_real_40_byte_metadata_and_string_box_witness() {
        let mut m = GuestMemory::new();
        m.map_region(0x7000, 0x1000);
        let string = super::super::swift_string_vwt::bind(&mut m, 0x7000, 0x7010).unwrap();
        let data = super::super::swift_string_hashable::bind(
            &mut m,
            string,
            super::super::swift_string_hashable::Callables {
                equal_indirect: 0x7020,
                hash_value: 0x7030,
                hash_into: 0x7040,
                raw_hash: 0x7050,
            },
        )
        .unwrap();
        let callbacks = std::array::from_fn(|i| 0x7100 + i as u64 * 16);
        let [meta, desc, hash, b, w] = bind(&mut m, string, data[6], callbacks).unwrap();
        assert_eq!(m.read_u64(meta + 8).unwrap(), desc);
        let v = m.read_u64(meta - 8).unwrap();
        assert_eq!(m.read_u64(v + 64).unwrap(), 40);
        assert_eq!(m.read_u64(v + 72).unwrap(), 40);
        assert_eq!(m.read_u64(v + 16).unwrap(), callbacks[0]);
        assert_eq!(m.read_u64(v + 8).unwrap(), callbacks[1]);
        assert_eq!(m.read_u64(b - 8).unwrap(), m.read_u64(string - 8).unwrap());
        assert_eq!(m.read_u64(w).unwrap(), b);
        let conf = m.read_u64(hash).unwrap();
        assert_eq!(relative(&m, conf + 4).unwrap(), desc);
        assert_eq!(relative(&m, conf + 8).unwrap(), hash);
        assert_eq!(m.read_u64(hash + 32).unwrap(), callbacks[8]);
    }
}
