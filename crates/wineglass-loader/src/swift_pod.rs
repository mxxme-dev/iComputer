//! ARM64 Swift primitive POD value layout and value witnesses.
//! Models the layout visible through the metadata address point; nominal
//! reflection/conformance descriptors are deliberately not invented.
//! Sources: Swift ABI TypeLayout/TypeMetadata, ValueWitness.def,
//! GenValueWitness.cpp, GenType.cpp and runtime/EnumImpl.h.
use super::{LoaderError, Result};
use wineglass_runtime::GuestMemory;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Layout {
    size: u32,
    bool_: bool,
}
fn layout(name: &str) -> Option<Layout> {
    let (size, bool_) = match name.strip_prefix('_').unwrap_or(name) {
        "$sSbN" => (1, true),
        "$ss4Int8VN" | "$ss5UInt8VN" => (1, false),
        "$ss5Int16VN" | "$ss6UInt16VN" => (2, false),
        "$sSfN" | "$ss5Int32VN" | "$ss6UInt32VN" => (4, false),
        "$sSiN" | "$sSuN" | "$sSdN" | "$ss5Int64VN" | "$ss6UInt64VN" => (8, false),
        _ => return None,
    };
    Some(Layout { size, bool_ })
}
pub(super) fn supports(name: &str, library: Option<&str>) -> bool {
    layout(name).is_some()
        && library.is_some_and(|s| s.rsplit('/').next() == Some("libswiftCore.dylib"))
}
const RET: u32 = 0xd65f03c0;
const BRK: u32 = 0xd4200000;
const NOP: u32 = 0xd503201f;
const ZERO_W0: u32 = 0x52800000;
fn branch_cond(from: u32, to: u32, condition: u32) -> u32 {
    0x54000000 | ((to.wrapping_sub(from) & 0x7ffff) << 5) | condition
}
fn cbz(from: u32, to: u32, reg: u32) -> u32 {
    0x34000000 | ((to.wrapping_sub(from) & 0x7ffff) << 5) | reg
}
fn cmp_imm(reg: u32, imm: u32) -> u32 {
    0x7100001f | (imm << 10) | (reg << 5)
}
fn cmp_reg(lhs: u32, rhs: u32) -> u32 {
    0x6b00001f | (rhs << 16) | (lhs << 5)
}
fn load(size: u32, rn: u32, rt: u32) -> u32 {
    let opcode = match size {
        1 => 0x39400000,
        2 => 0x79400000,
        4 => 0xb9400000,
        8 => 0xf9400000,
        _ => unreachable!(),
    };
    opcode | (rn << 5) | rt
}
fn store(size: u32, rn: u32, rt: u32) -> u32 {
    let opcode = match size {
        1 => 0x39000000,
        2 => 0x79000000,
        4 => 0xb9000000,
        8 => 0xf9000000,
        _ => unreachable!(),
    };
    opcode | (rn << 5) | rt
}
// Support single-payload enums with one extra tag byte and at most one
// nonzero extra tag. For 32/64-bit primitives this covers all u32 counts.
// For narrower payloads explicitly trap for more than 256/65536 empty
// cases rather than pretend to implement larger multi-byte discriminators.
fn limit_cmp(size: u32, reg: u32) -> u32 {
    match size {
        1 => cmp_imm(reg, 256),
        2 => cmp_imm(reg, 16) | (1 << 22), // cmp wN,#65536
        _ => NOP,
    }
}
fn scalar_get(size: u32) -> Vec<u32> {
    vec![
        cbz(0, 13, 1),
        limit_cmp(size, 1),
        if size <= 2 {
            branch_cond(2, 15, 8)
        } else {
            NOP
        }, // hi
        0x39400008 | (size << 10), // ldrb w8,[x0,#size]
        cbz(4, 13, 8),
        cmp_imm(8, 1),
        branch_cond(6, 15, 1), // ne
        load(size.min(4), 0, 8),
        0x31000500,            // adds w0,w8,#1
        branch_cond(9, 15, 2), // cs: wrapped index
        cmp_reg(0, 1),
        branch_cond(11, 15, 8),
        RET,
        ZERO_W0,
        RET,
        BRK,
    ]
}
fn scalar_store(size: u32) -> Vec<u32> {
    vec![
        cmp_reg(1, 2),
        branch_cond(1, 11, 8),
        cbz(2, 10, 2),
        limit_cmp(size, 2),
        if size <= 2 {
            branch_cond(4, 11, 8)
        } else {
            NOP
        },
        cbz(5, 9, 1),
        0x51000428,                // sub w8,w1,#1
        store(size, 0, 8),         // w8 writes zero extended to x8
        0x52800021,                // mov w1,#1 (nonzero external tag)
        0x39000001 | (size << 10), // strb w1,[x0,#size]
        RET,
        BRK,
    ]
}
// Bool has one occupied bit in its byte and 254 extra inhabitants, raw
// 2 through 255, used as empty cases 1 through 254. Larger enums require
// additional discriminator storage; reject them explicitly.
fn bool_get() -> Vec<u32> {
    vec![
        cmp_imm(1, 254),
        branch_cond(1, 11, 8),
        load(1, 0, 8),
        cmp_imm(8, 1),
        branch_cond(4, 9, 9), // ls: false/true payload
        0x51000500,           // sub w0,w8,#1
        cmp_reg(0, 1),
        branch_cond(7, 11, 8),
        RET,
        ZERO_W0,
        RET,
        BRK,
    ]
}
fn bool_store() -> Vec<u32> {
    vec![
        cmp_imm(2, 254),
        branch_cond(1, 8, 8),
        cmp_reg(1, 2),
        branch_cond(3, 8, 8),
        cbz(4, 7, 1),
        0x11000428, // add w8,w1,#1
        store(1, 0, 8),
        RET,
        BRK,
    ]
}
fn emit(mem: &mut GuestMemory, addr: u64, words: &[u32]) -> Result<()> {
    for (i, &word) in words.iter().enumerate() {
        mem.write_u32(addr + 4 * i as u64, word)?;
    }
    Ok(())
}
/// Returns a distinct, permanent metadata address point for each requested
/// scalar. The loader calls once per unique symbol and binds data directly.
pub(super) fn bind(mem: &mut GuestMemory, name: &str) -> Result<Option<u64>> {
    let Some(l) = layout(name) else {
        return Ok(None);
    };
    let base = mem.allocate_scratch(4096).ok_or(LoaderError::Data(
        "no space for Swift primitive POD metadata",
    ))?;
    let metadata = base + 0x100;
    let vwt = base + 0x200;
    let copy = base + 0x300;
    let destroy = base + 0x320;
    let get = base + 0x340;
    let set = base + 0x400;
    emit(mem, copy, &[load(l.size, 1, 8), store(l.size, 0, 8), RET])?;
    emit(mem, destroy, &[RET])?;
    emit(
        mem,
        get,
        &if l.bool_ {
            bool_get()
        } else {
            scalar_get(l.size)
        },
    )?;
    emit(
        mem,
        set,
        &if l.bool_ {
            bool_store()
        } else {
            scalar_store(l.size)
        },
    )?;
    mem.write_u64(metadata - 8, vwt)?;
    mem.write_u64(metadata, 0x200)?; // Swift struct metadata
    mem.write_u64(metadata + 8, 0)?; // unsupported reflection descriptor
                                     // Swift 5 ABI, required function order then size, stride, flags and XI.
                                     // Scalars are copyable, POD, inline and bitwise-takable.
    for off in [0u64, 0x10, 0x18, 0x20, 0x28] {
        mem.write_u64(vwt + off, copy)?;
    }
    mem.write_u64(vwt + 8, destroy)?;
    mem.write_u64(vwt + 0x30, get)?;
    mem.write_u64(vwt + 0x38, set)?;
    mem.write_u64(vwt + 0x40, u64::from(l.size))?;
    mem.write_u64(vwt + 0x48, u64::from(l.size))?;
    mem.write_u32(vwt + 0x50, l.size - 1)?;
    mem.write_u32(vwt + 0x54, if l.bool_ { 254 } else { 0 })?;
    Ok(Some(metadata))
}

/// UUID is sixteen UInt8 fields in a fixed byte tuple (Swift 5 Foundation).
/// Its inline POD layout is 16 bytes, alignment 1, with no extra inhabitants.
pub(super) fn uuid_vwt(mem: &mut GuestMemory) -> Result<u64> {
    let base = mem
        .allocate_scratch(4096)
        .ok_or(LoaderError::Data("no UUID value witness space"))?;
    let vwt = base + 0x100;
    let copy = base + 0x200;
    let destroy = base + 0x220;
    let get = base + 0x240;
    let set = base + 0x300;
    emit(mem, copy, &[0xa9402428, 0xa9002408, RET])?; // ldp x8,x9,[x1]; stp x8,x9,[x0]
    emit(mem, destroy, &[RET])?;
    emit(mem, get, &scalar_get(16))?;
    // External enum tag, same as the scalar algorithm; empty case index
    // occupies the first four payload bytes, remaining bytes are unspecified.
    let mut store_words = scalar_store(8);
    store_words[7] = store(4, 0, 8);
    store_words[9] = 0x39000001 | (16 << 10);
    emit(mem, set, &store_words)?;
    for off in [0u64, 0x10, 0x18, 0x20, 0x28] {
        mem.write_u64(vwt + off, copy)?;
    }
    mem.write_u64(vwt + 8, destroy)?;
    mem.write_u64(vwt + 0x30, get)?;
    mem.write_u64(vwt + 0x38, set)?;
    mem.write_u64(vwt + 0x40, 16)?;
    mem.write_u64(vwt + 0x48, 16)?;
    mem.write_u32(vwt + 0x50, 0)?;
    mem.write_u32(vwt + 0x54, 0)?;
    Ok(vwt)
}

#[cfg(test)]
mod tests {
    use super::*;
    use wineglass_runtime::{CpuState, Machine, StubRegistry};
    #[test]
    fn primitive_layout_and_metadata_identity() {
        let mut mem = GuestMemory::new();
        let mut addresses = std::collections::HashSet::new();
        for (name, size, xi) in [
            ("_$sSbN", 1, 254),
            ("_$sSiN", 8, 0),
            ("_$sSuN", 8, 0),
            ("_$sSdN", 8, 0),
            ("_$sSfN", 4, 0),
            ("_$ss4Int8VN", 1, 0),
            ("_$ss5Int16VN", 2, 0),
            ("_$ss5Int32VN", 4, 0),
            ("_$ss5Int64VN", 8, 0),
            ("_$ss5UInt8VN", 1, 0),
            ("_$ss6UInt16VN", 2, 0),
            ("_$ss6UInt32VN", 4, 0),
            ("_$ss6UInt64VN", 8, 0),
        ] {
            assert!(supports(name, Some("/usr/lib/swift/libswiftCore.dylib")));
            let meta = bind(&mut mem, name).unwrap().unwrap();
            assert!(addresses.insert(meta));
            let w = mem.read_u64(meta - 8).unwrap();
            assert!(addresses.insert(w));
            assert_eq!(mem.read_u64(meta).unwrap(), 0x200);
            assert_eq!(mem.read_u64(meta + 8).unwrap(), 0);
            assert_eq!(mem.read_u64(w + 0x40).unwrap(), size as u64);
            assert_eq!(mem.read_u64(w + 0x48).unwrap(), size as u64);
            assert_eq!(mem.read_u32(w + 0x50).unwrap(), size - 1);
            assert_eq!(mem.read_u32(w + 0x54).unwrap(), xi);
        }
        assert!(!supports("_$sSiN", Some("/other/libFake.dylib")));
        assert!(bind(&mut mem, "_$sSSN").unwrap().is_none());
    }
    #[test]
    fn guest_witnesses_copy_exact_width_and_encode_single_payload_enum() {
        let mut mem = GuestMemory::new();
        mem.map_region(0x10000, 0x1000);
        mem.map_region(0x20000, 0x1000);
        let mut tables = Vec::new();
        for (name, size) in [
            ("_$sSbN", 1usize),
            ("_$ss5UInt8VN", 1),
            ("_$ss5Int16VN", 2),
            ("_$sSfN", 4),
            ("_$sSiN", 8),
        ] {
            let meta = bind(&mut mem, name).unwrap().unwrap();
            tables.push((name, size, meta, mem.read_u64(meta - 8).unwrap()));
        }
        let mut m = Machine::new(CpuState::new(0, 0x20ff0), mem, StubRegistry::new(), vec![]);
        let src = 0x10020u64;
        let dst = 0x10100u64;
        for (name, size, meta, w) in tables {
            let source = [1, 0x23, 0x45, 0x67, 0x89, 0xab, 0xcd, 0xef];
            m.memory.write_bytes(src, &source).unwrap();
            for off in [0u64, 0x10, 0x18, 0x20, 0x28] {
                m.memory.write_bytes(dst, &[0x5a; 16]).unwrap();
                let f = m.memory.read_u64(w + off).unwrap();
                assert_eq!(
                    m.call_guest(f, &[dst, src, meta], &[], 64)
                        .unwrap()
                        .exit_code as u64,
                    dst
                );
                assert_eq!(m.memory.read_bytes(dst, size).unwrap(), source[..size]);
                assert_eq!(
                    m.memory.read_bytes(dst + size as u64, 16 - size).unwrap(),
                    vec![0x5a; 16 - size]
                );
            }
            let destroy = m.memory.read_u64(w + 8).unwrap();
            m.call_guest(destroy, &[dst, meta], &[], 64).unwrap();
            assert_eq!(m.memory.read_bytes(dst, size).unwrap(), source[..size]);
            let get = m.memory.read_u64(w + 0x30).unwrap();
            let set = m.memory.read_u64(w + 0x38).unwrap();
            let is_bool = name == "_$sSbN";
            m.call_guest(set, &[dst, 0, 1, meta], &[], 64).unwrap();
            assert_eq!(
                m.call_guest(get, &[dst, 1, meta], &[], 64)
                    .unwrap()
                    .exit_code,
                0
            );
            assert_eq!(m.memory.read_bytes(dst, size).unwrap(), source[..size]);
            m.call_guest(set, &[dst, 1, 1, meta], &[], 64).unwrap();
            assert_eq!(
                m.call_guest(get, &[dst, 1, meta], &[], 64)
                    .unwrap()
                    .exit_code,
                1
            );
            if is_bool {
                assert_eq!(m.memory.read_bytes(dst, 1).unwrap(), vec![2]);
                assert_eq!(m.memory.read_bytes(dst + 1, 1).unwrap(), vec![0x5a]);
                m.call_guest(set, &[dst, 254, 254, meta], &[], 64).unwrap();
                assert_eq!(m.memory.read_bytes(dst, 1).unwrap(), vec![255]);
                assert_eq!(
                    m.call_guest(get, &[dst, 254, meta], &[], 64)
                        .unwrap()
                        .exit_code,
                    254
                );
            } else {
                assert_eq!(m.memory.read_bytes(dst, size).unwrap(), vec![0; size]);
                assert_eq!(m.memory.read_bytes(dst + size as u64, 1).unwrap(), vec![1]);
                m.call_guest(set, &[dst, 255, 255, meta], &[], 64).unwrap();
                assert_eq!(
                    m.call_guest(get, &[dst, 255, meta], &[], 64)
                        .unwrap()
                        .exit_code,
                    255
                );
                assert_eq!(m.memory.read_bytes(dst, 1).unwrap(), vec![254]);
            }
        }
    }
}
