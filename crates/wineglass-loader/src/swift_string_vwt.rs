//! Guest value witnesses for the frozen arm64 Swift String representation.
//! StringObject.swift: two words (countAndFlagsBits, Builtin.BridgeObject).
//! ValueWitness.def and Metadata.h define the address point/layout below.
//! HeapTypeInfo.h permits pointer extra inhabitants outside valid heap space;
//! only null is supported here, since Wineglass maps low guest heap addresses.
//! Nominal reflection metadata and protocol conformances are not invented.
use super::{LoaderError, Result};
use wineglass_runtime::GuestMemory;

pub(super) const SYMBOL: &str = "_$sSSN";
fn function(mem: &mut GuestMemory, at: u64, words: &[u32], literals: &[u64]) -> Result<u64> {
    for (i, word) in words.iter().enumerate() {
        mem.write_u32(at + i as u64 * 4, *word)?;
    }
    debug_assert!((at + words.len() as u64 * 4) % 8 == 0 || literals.is_empty());
    for (i, value) in literals.iter().enumerate() {
        mem.write_u64(at + words.len() as u64 * 4 + i as u64 * 8, *value)?;
    }
    Ok(at)
}

/// The two-word value stays intact, even if its bridge bits encode a small or
/// immortal string. ARC always receives the original bridge word, never the
/// count/flags word or a forcibly masked object pointer.
pub(super) fn bind(mem: &mut GuestMemory, retain: u64, release: u64) -> Result<u64> {
    let (metadata, vwt) = two_word_vwt(mem, retain, release, false)?;
    mem.write_u64(metadata - 8, vwt)?;
    mem.write_u64(metadata, 0x200)?;
    mem.write_u64(metadata + 8, 0)?; // nominal reflection descriptor unsupported
    Ok(metadata)
}

/// Thick Swift function value `() -> ()`: code pointer followed by optional
/// native heap context. Its owner is the context, never the function pointer.
/// Swift GenFunc.cpp uses the function pointer for extra inhabitants.
pub(super) const THICK_FUNCTION_SYMBOL: &str = "_$syycWV";
pub(super) fn install_thick_function(
    mem: &mut GuestMemory,
    retain: u64,
    release: u64,
) -> Result<u64> {
    two_word_vwt(mem, retain, release, true).map(|(_, vwt)| vwt)
}
fn two_word_vwt(
    mem: &mut GuestMemory,
    retain: u64,
    release: u64,
    null_on_first: bool,
) -> Result<(u64, u64)> {
    let base = mem.allocate_scratch(4096).ok_or(LoaderError::Data(
        "no space for Swift two-word value witnesses",
    ))?;
    let metadata = base + 0x100;
    let vwt = base + 0x200;
    let copy = function(
        mem,
        base + 0x300,
        &[
            0xa9be53f3, // stp x19,x20,[sp,#-32]!
            0xa9017bf5, // stp x21,x30,[sp,#16]
            0xaa0003f3, // mov x19,x0
            0xa9405434, // ldp x20,x21,[x1]
            0xaa1503e0, // mov x0,x21
            0x580000f0, // ldr x16,retain literal
            0xd63f0200, // blr x16
            0xa9005674, // stp x20,x21,[x19]
            0xaa1303e0, // mov x0,x19
            0xa9417bf5, // ldp x21,x30,[sp,#16]
            0xa8c253f3, // ldp x19,x20,[sp],#32
            0xd65f03c0,
        ],
        &[retain],
    )?;
    let destroy = function(
        mem,
        base + 0x380,
        &[
            0xf9400400, // ldr x0,[x0,#8]
            0x58000070, // ldr x16,release literal
            0xd61f0200, // br x16
            0xd503201f,
        ],
        &[release],
    )?;
    let assign_copy = function(
        mem,
        base + 0x400,
        &[
            0xa9bd53f3, // stp x19,x20,[sp,#-48]!
            0xa9015bf5, // stp x21,x22,[sp,#16]
            0xf90013fe, // str x30,[sp,#32]
            0xaa0003f3, // mov x19,x0
            0xa9405434, // ldp x20,x21,[x1]
            0xf9400676, // ldr x22,[x19,#8]
            0xaa1503e0, // mov x0,x21
            0x58000170, // ldr x16,retain literal
            0xd63f0200, // blr x16 -- retain before releasing old
            0xa9005674, // stp x20,x21,[x19]
            0xaa1603e0, // mov x0,x22
            0x58000130, // ldr x16,release literal
            0xd63f0200, // blr x16
            0xaa1303e0, // mov x0,x19
            0xf94013fe, // ldr x30,[sp,#32]
            0xa9415bf5, // ldp x21,x22,[sp,#16]
            0xa8c353f3, // ldp x19,x20,[sp],#48
            0xd65f03c0,
        ],
        &[retain, release],
    )?;
    let take = function(
        mem,
        base + 0x480,
        &[
            0xa9402428, // ldp x8,x9,[x1]
            0xa9002408, // stp x8,x9,[x0]
            0xd65f03c0,
        ],
        &[],
    )?;
    let assign_take = function(
        mem,
        base + 0x500,
        &[
            0xeb01001f, // cmp x0,x1
            0x54000160, // b.eq direct ret (self-assignment)
            0xa9bf7bf3, // stp x19,x30,[sp,#-16]!
            0xaa0003f3, // mov x19,x0
            0xa9402428, // ldp x8,x9,[x1]
            0xf9400660, // ldr x0,[x19,#8]
            0xa9002668, // stp x8,x9,[x19]
            0x580000f0, // ldr x16,release literal
            0xd63f0200, // blr x16
            0xaa1303e0, // mov x0,x19
            0xa8c17bf3, // ldp x19,x30,[sp],#16
            0xd65f03c0, 0xd65f03c0, 0xd503201f,
        ],
        &[release],
    )?;
    // Supported single-payload enum subset: zero or one empty case. Null
    // bridge bits denote the empty case, NOT a valid empty Swift String.
    // A non-null empty String is a tagged small/immortal value. Larger
    // extra-inhabitant or enum layouts intentionally trap rather than alias.
    let get_tag = function(
        mem,
        base + 0x580,
        &[
            0x7100043f, // cmp w1,#1
            0x540000c8, // b.hi trap
            if null_on_first {
                0xf9400008
            } else {
                0xf9400408
            }, // function vs String bridge pointer
            0xf100011f, // cmp x8,#0
            0x1a9f17e0, // cset w0,eq
            0x0a010000, // and w0,w0,w1
            0xd65f03c0,
            0xd4200000,
        ],
        &[],
    )?;
    let store_tag = function(
        mem,
        base + 0x600,
        &[
            0x7100045f, // cmp w2,#1
            0x540000e8, // b.hi trap
            0x340000a1, // cbz w1,ret
            0x7100043f, // cmp w1,#1
            0x54000081, // b.ne trap
            0x34000062, // cbz w2,trap
            0xa9007c1f, // stp xzr,xzr,[x0]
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
        mem.write_u64(vwt + i as u64 * 8, ptr)?;
    }
    mem.write_u64(vwt + 0x40, 16)?;
    mem.write_u64(vwt + 0x48, 16)?;
    mem.write_u32(vwt + 0x50, 0x10007)?; // inline, non-POD, bitwise-takable; align8
    mem.write_u32(vwt + 0x54, 1)?; // conservative null-only extra inhabitant
    Ok((metadata, vwt))
}
