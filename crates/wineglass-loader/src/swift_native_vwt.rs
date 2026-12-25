//! Native Swift reference value witnesses backed by actual guest ARC imports.
//! Required function table layout follows Swift ABI ValueWitness.def.
//! A Darwin arm64 heap has a 4GiB unmapped low range, but Wineglass intentionally
//! maps guest heap below that boundary. Only null can be advertised as an extra
//! inhabitant without classifying a mapped object as an enum tag.
use super::{LoaderError, Result};
use wineglass_runtime::GuestMemory;

pub(super) const SYMBOL: &str = "_$sBoWV";
pub(super) const UNKNOWN_SYMBOL: &str = "_$sBOWV";
pub(super) const BRIDGE_SYMBOL: &str = "_$sBbWV";
pub(super) const RAW_SYMBOL: &str = "_$sBpWV";
pub(super) const LIBRARY: &str = "/usr/lib/swift/libswiftCore.dylib";
pub(super) fn supports_library(library: Option<&str>) -> bool {
    matches!(library, Some(LIBRARY | "@rpath/libswiftCore.dylib"))
}

fn function(mem: &mut GuestMemory, at: u64, words: &[u32], literals: &[u64]) -> Result<u64> {
    for (i, &word) in words.iter().enumerate() {
        mem.write_u32(at + i as u64 * 4, word)?;
    }
    debug_assert!((at + words.len() as u64 * 4) % 8 == 0 || literals.is_empty());
    for (i, &value) in literals.iter().enumerate() {
        mem.write_u64(at + words.len() as u64 * 4 + i as u64 * 8, value)?;
    }
    Ok(at)
}

// All code runs in the guest interpreter. Indirect literal calls preserve
// Swift's ARC entry points rather than inventing a second reference count.
pub(super) fn install(mem: &mut GuestMemory, retain: u64, release: u64) -> Result<u64> {
    let base = mem
        .allocate_scratch(4096)
        .ok_or(LoaderError::Data("no space for native Swift VWT"))?;
    let copy = function(
        mem,
        base + 0x100,
        &[
            0xa9bf7bf3, // stp x19,x30,[sp,#-16]!
            0xaa0003f3, // mov x19,x0
            0xf9400020, // ldr x0,[x1]
            0x580000f0, // ldr x16, literal @+40
            0xd63f0200, // blr x16 (swift_retain)
            0xf9000260, // str x0,[x19]
            0xaa1303e0, // mov x0,x19
            0xa8c17bf3, // ldp x19,x30,[sp],#16
            0xd65f03c0, // ret
            0xd503201f, // nop
        ],
        &[retain],
    )?;
    let destroy = function(
        mem,
        base + 0x180,
        &[
            0xf9400000, // ldr x0,[x0]
            0x58000070, // ldr x16,literal @+16
            0xd61f0200, // br x16 (swift_release)
            0xd503201f,
        ],
        &[release],
    )?;
    let assign_copy = function(
        mem,
        base + 0x200,
        &[
            0xa9be53f3, // stp x19,x20,[sp,#-32]!
            0xf9000bfe, // str x30,[sp,#16]
            0xaa0003f3, // mov x19,x0
            0xf9400014, // ldr x20,[x0] old value
            0xf9400020, // ldr x0,[x1] new value
            0x58000170, // ldr x16,literal retain @+64
            0xd63f0200, // blr x16
            0xf9000260, // str x0,[x19]
            0xaa1403e0, // mov x0,x20
            0x58000130, // ldr x16,literal release @+72
            0xd63f0200, // blr x16
            0xaa1303e0, // mov x0,x19
            0xf9400bfe, // ldr x30,[sp,#16]
            0xa8c253f3, // ldp x19,x20,[sp],#32
            0xd65f03c0, 0xd503201f,
        ],
        &[retain, release],
    )?;
    let take = function(
        mem,
        base + 0x280,
        &[
            0xf9400028, // ldr x8,[x1]
            0xf9000008, // str x8,[x0] (no retain: transfer ownership)
            0xd65f03c0,
        ],
        &[],
    )?;
    let assign_take = function(
        mem,
        base + 0x300,
        &[
            0xa9bf7bf3, // stp x19,x30,[sp,#-16]!
            0xaa0003f3, // mov x19,x0
            0xf9400028, // ldr x8,[x1]
            0xf9400260, // ldr x0,[x19] old value
            0xf9000268, // str x8,[x19] transfer new value
            0x580000b0, // ldr x16,literal release @+40
            0xd63f0200, 0xaa1303e0, 0xa8c17bf3, 0xd65f03c0,
        ],
        &[release],
    )?;
    let get_tag = function(
        mem,
        base + 0x380,
        &[
            0x7100043f, // cmp w1,#1
            0x540000c8, // b.hi trap, unsupported >1 empty case
            0xf9400008, // ldr x8,[x0]
            0xf100011f, // cmp x8,#0
            0x1a9f17e0, // cset w0,eq
            0x0a010000, // and w0,w0,w1 (zero empty cases -> payload)
            0xd65f03c0, 0xd4200000, // brk
        ],
        &[],
    )?;
    let store_tag = function(
        mem,
        base + 0x400,
        &[
            0x7100045f, // cmp w2,#1
            0x540000e8, // b.hi trap
            0x340000a1, // cbz w1,ret (payload case unchanged)
            0x7100043f, // cmp w1,#1
            0x54000081, // b.ne trap
            0x34000062, // cbz w2,trap
            0xf900001f, // str xzr,[x0] (empty extra inhabitant)
            0xd65f03c0, 0xd4200000,
        ],
        &[],
    )?;
    for (i, ptr) in [
        copy,
        destroy,
        copy,
        assign_copy,
        take,
        assign_take,
        get_tag,
        store_tag,
    ]
    .into_iter()
    .enumerate()
    {
        mem.write_u64(base + i as u64 * 8, ptr)?;
    }
    // Reference value: one word; inline, non-POD, bitwise-takable.
    mem.write_u64(base + 0x40, 8)?;
    mem.write_u64(base + 0x48, 8)?;
    mem.write_u32(base + 0x50, 0x10007)?;
    mem.write_u32(base + 0x54, 1)?;
    Ok(base)
}

// Builtin.RawPointer is pointer-sized POD, with one null extra inhabitant.
// This type admits other arbitrary bit patterns (Swift IRGen/GenType.cpp).
// Like native-reference witnesses, tag counts beyond the scoped supported
// single null case are explicitly trapped.
pub(super) fn install_raw_pointer(mem: &mut GuestMemory) -> Result<u64> {
    let base = mem
        .allocate_scratch(4096)
        .ok_or(LoaderError::Data("no space for Swift raw pointer VWT"))?;
    let copy = function(
        mem,
        base + 0x100,
        &[0xf9400028, 0xf9000008, 0xd65f03c0],
        &[],
    )?;
    let destroy = function(mem, base + 0x180, &[0xd65f03c0], &[])?;
    let get_tag = function(
        mem,
        base + 0x380,
        &[
            0x7100043f, 0x540000c8, 0xf9400008, 0xf100011f, 0x1a9f17e0, 0x0a010000, 0xd65f03c0,
            0xd4200000,
        ],
        &[],
    )?;
    let store_tag = function(
        mem,
        base + 0x400,
        &[
            0x7100045f, 0x540000e8, 0x340000a1, 0x7100043f, 0x54000081, 0x34000062, 0xf900001f,
            0xd65f03c0, 0xd4200000,
        ],
        &[],
    )?;
    for (i, p) in [copy, destroy, copy, copy, copy, copy, get_tag, store_tag]
        .into_iter()
        .enumerate()
    {
        mem.write_u64(base + 8 * i as u64, p)?;
    }
    mem.write_u64(base + 0x40, 8)?;
    mem.write_u64(base + 0x48, 8)?;
    mem.write_u32(base + 0x50, 7)?;
    mem.write_u32(base + 0x54, 1)?;
    Ok(base)
}
