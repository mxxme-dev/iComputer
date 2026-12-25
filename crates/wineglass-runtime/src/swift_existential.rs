//! Shared scoped ARM64 opaque existential layout and value witnesses.
//! Swift ABI Metadata.h/MetadataValues.h, runtime Metadata.cpp and
//! compiler-emitted opaque existential helpers: 3-word value buffer, dynamic
//! metadata pointer, optional single protocol witness. For Any we support
//! actual inline ObjCClassWrapper payloads; the one-protocol path supports
//! inline dynamic values. Boxed/unsupported values and unavailable enum or
//! buffer witnesses trap explicitly rather than pretending to manage lifetime.
use crate::GuestMemory;

fn branch_cond(from: u64, to: u64, condition: u32) -> u32 {
    0x54000000 | ((((to as i64 - from as i64) / 4) as u32 & 0x7ffff) << 5) | condition
}
fn cbz64(from: u64, to: u64, reg: u32) -> u32 {
    0xb4000000 | ((((to as i64 - from as i64) / 4) as u32 & 0x7ffff) << 5) | reg
}
fn tbnz17(from: u64, to: u64, reg: u32) -> u32 {
    0x37880000 | ((((to as i64 - from as i64) / 4) as u32 & 0x3fff) << 5) | reg
}
fn call(from: u64, to: u64) -> u32 {
    0x94000000 | (((to as i64 - from as i64) / 4) as u32 & 0x3ffffff)
}
fn jump(from: u64, to: u64) -> u32 {
    0x14000000 | (((to as i64 - from as i64) / 4) as u32 & 0x3ffffff)
}
fn code(mem: &mut GuestMemory, p: u64, words: &[u32]) -> Option<()> {
    for (i, &word) in words.iter().enumerate() {
        mem.write_u32(p + i as u64 * 4, word).ok()?;
    }
    Some(())
}
fn ldr(rt: u32, rn: u32, off: u32) -> u32 {
    0xf9400000 | ((off / 8) << 10) | (rn << 5) | rt
}
fn cmp64(reg: u32, imm: u32) -> u32 {
    0xf100001f | (imm << 10) | (reg << 5)
}
fn cond(words: &mut Vec<u32>, p: u64, trap: u64, c: u32) {
    words.push(branch_cond(p + words.len() as u64 * 4, trap, c));
}
fn nonnull(words: &mut Vec<u32>, p: u64, trap: u64, r: u32) {
    words.push(cbz64(p + words.len() as u64 * 4, trap, r));
}
/// A real Any/one-protocol existential metadata address point (VWT at -8).
/// `None` represents zero-protocol Any; `Some` must be a mapped actual Swift
/// protocol descriptor. This does not claim general boxed/existential runtime.
pub fn bind_inline_opaque(mem: &mut GuestMemory, protocol: Option<u64>) -> Option<u64> {
    if let Some(p) = protocol {
        if p == 0 || !mem.is_mapped(p, 24) || mem.read_u32(p).ok()? & 0x1f != 3 {
            return None;
        }
    }
    let has_protocol = protocol.is_some();
    let size = if has_protocol { 40 } else { 32 };
    let base = mem.allocate_scratch(4096)?;
    let result = (|| {
        let metadata = base + 0x100;
        let witness = base + 0x200;
        let trap = base + 0x300;
        let destroy = trap + 0x20;
        let copy = trap + 0x80;
        let take = trap + 0xe0;
        let assign_copy = trap + 0x140;
        let assign_take = trap + 0x180;
        code(mem, trap, &[0xd4200000])?;
        // Dynamic type is x1 for destroy, x2 for copy/take. The value holds
        // the original dynamic metadata (and protocol witness if present).
        for (p, reg, source, op) in [
            (destroy, 1u32, 0u32, 8u32),
            (copy, 2, 1, 16),
            (take, 2, 1, 32),
        ] {
            let mut w = vec![if has_protocol {
                0xa9400000 | (3 << 15) | (8 << 10) | (source << 5) | reg
            } else {
                ldr(reg, source, 24)
            }];
            // ldp imm in 8-byte units: offset 24 is 3. x8 = witness table.
            nonnull(&mut w, p, trap, reg);
            if has_protocol {
                nonnull(&mut w, p, trap, 8);
            } else {
                // Any conversion here is restricted to real inline ObjC
                // class wrappers (metadata kind 0x305), not an arbitrary
                // fabricated dynamic type or native/boxed payload.
                w.push(ldr(8, reg, 0));
                w.push(cmp64(8, 0x305));
                cond(&mut w, p, trap, 1);
            }
            w.push(0xf85f8009 | (reg << 5)); // ldur x9,[dynamicMetadata,#-8]
            nonnull(&mut w, p, trap, 9);
            w.push(0xb940512a); // ldr w10,[x9,#80], dynamic VWT flags
            let pc = p + w.len() as u64 * 4;
            w.push(tbnz17(pc, trap, 10));
            w.push(0xf940212b); // ldr x11,[x9,#64], dynamic size
            w.push(cmp64(11, if has_protocol { 24 } else { 8 }));
            cond(&mut w, p, trap, if has_protocol { 8 } else { 1 }); // hi vs ne
            w.push(0x12001d4a); // and w10,w10,#255
            w.push(0x71001d5f); // cmp w10,#7 (alignment mask)
            cond(&mut w, p, trap, if has_protocol { 8 } else { 1 });
            if source == 1 {
                // Write only the type/witness suffix; dynamic value witness
                // initializes the actual inline buffer and owns its ARC.
                w.push(if has_protocol { 0xa901a002 } else { 0xf9000c02 });
            }
            w.push(ldr(9, 9, op));
            nonnull(&mut w, p, trap, 9);
            w.push(0xd61f0120);
            if w.len() * 4 > 0x60 {
                return None;
            }
            code(mem, p, &w)?;
        }
        for (p, init) in [(assign_copy, copy), (assign_take, take)] {
            code(
                mem,
                p,
                &[
                    0xeb01001f,
                    branch_cond(p + 4, p + 32, 0),
                    0xa9be07e0,
                    0xf9000bfe,
                    call(p + 16, destroy),
                    0xf9400bfe,
                    0xa8c207e0,
                    jump(p + 28, init),
                    0xd65f03c0,
                ],
            )?;
        }
        mem.write_u64(metadata - 8, witness).ok()?;
        mem.write_u64(metadata, 0x303).ok()?;
        let count = u32::from(has_protocol);
        mem.write_u32(metadata + 8, 0x80000000 | count).ok()?;
        mem.write_u32(metadata + 12, count).ok()?;
        if let Some(proto) = protocol {
            mem.write_u64(metadata + 16, proto).ok()?;
        }
        for (off, val) in [
            (0, trap),
            (8, destroy),
            (0x10, copy),
            (0x18, assign_copy),
            (0x20, take),
            (0x28, assign_take),
            (0x30, trap),
            (0x38, trap),
            (0x40, size),
            (0x48, size),
            (0x50, 0x30007),
        ] {
            mem.write_u64(witness + off, val).ok()?;
        }
        Some(metadata)
    })();
    if let Some(meta) = result {
        mem.mark_inline_swift_existential(meta, protocol);
    } else {
        mem.release_scratch(base);
    }
    result
}

/// Accept only the actual shared generator metadata identity and complete
/// VWT/descriptor layout; never treat arbitrary kind-0x303 bytes as certified.
pub fn is_certified_inline_opaque(mem: &GuestMemory, metadata: u64) -> bool {
    let Some(protocol) = mem.inline_swift_existential_protocol(metadata) else {
        return false;
    };
    let Some(base) = metadata.checked_sub(0x100) else {
        return false;
    };
    let vwt = base + 0x200;
    let trap = base + 0x300;
    if !mem.is_scratch_base(base)
        || !mem.is_mapped(base, 4096)
        || mem.read_u64(metadata - 8).ok() != Some(vwt)
        || mem.read_u64(metadata).ok() != Some(0x303)
    {
        return false;
    }
    let n = u32::from(protocol.is_some());
    let size = 32 + 8 * u64::from(n);
    if mem.read_u32(metadata + 8).ok() != Some(0x80000000 | n)
        || mem.read_u32(metadata + 12).ok() != Some(n)
        || mem.read_u64(vwt + 64).ok() != Some(size)
        || mem.read_u64(vwt + 72).ok() != Some(size)
        || mem.read_u32(vwt + 80).ok() != Some(0x30007)
        || mem.read_u32(vwt + 84).ok() != Some(0)
    {
        return false;
    }
    if let Some(p) = protocol {
        if mem.read_u64(metadata + 16).ok() != Some(p)
            || !mem.is_mapped(p, 24)
            || !mem.read_u32(p).ok().is_some_and(|f| f & 0x1f == 3)
        {
            return false;
        }
    }
    let expected = [
        trap,
        trap + 0x20,
        trap + 0x80,
        trap + 0x140,
        trap + 0xe0,
        trap + 0x180,
        trap,
        trap,
    ];
    if !expected
        .iter()
        .enumerate()
        .all(|(i, &p)| mem.read_u64(vwt + i as u64 * 8).ok() == Some(p))
    {
        return false;
    }
    let d = if n == 0 { 0xf9400c01 } else { 0xa941a001 };
    let cp = if n == 0 { 0xf9400c22 } else { 0xa941a022 };
    [
        (trap, 0xd4200000),
        (trap + 0x20, d),
        (trap + 0x80, cp),
        (trap + 0xe0, cp),
        (trap + 0x140, 0xeb01001f),
        (trap + 0x180, 0xeb01001f),
    ]
    .iter()
    .all(|&(p, w)| mem.read_u32(p).ok() == Some(w))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::stubs::{stub_handler, StubOutcome};
    use crate::{CpuState, Machine, ResolvedImport, StubRegistry};
    use std::sync::{Arc, Mutex};
    #[test]
    fn any_inline_objc_values_follow_real_dynamic_witnesses() {
        let mut mem = GuestMemory::new();
        for p in [0x7000, 0x10000, 0x20000] {
            mem.map_region(p, 0x1000);
        }
        let meta = bind_inline_opaque(&mut mem, None).unwrap();
        let vwt = mem.read_u64(meta - 8).unwrap();
        assert_eq!(mem.read_u64(meta).unwrap(), 0x303);
        assert_eq!(mem.read_u32(meta + 8).unwrap(), 0x80000000);
        assert_eq!(mem.read_u32(meta + 12).unwrap(), 0);
        assert_eq!(mem.read_u64(vwt + 64).unwrap(), 32);
        assert_eq!(mem.read_u64(vwt + 72).unwrap(), 32);
        let dyn_meta = 0x10100;
        let dyn_wt = 0x10200;
        mem.write_u64(dyn_meta - 8, dyn_wt).unwrap();
        mem.write_u64(dyn_meta, 0x305).unwrap();
        mem.write_u64(dyn_wt + 64, 8).unwrap();
        mem.write_u64(dyn_wt + 72, 8).unwrap();
        mem.write_u32(dyn_wt + 80, 0x10007).unwrap();
        for (off, p) in [(8, 0x7000), (16, 0x7010), (32, 0x7020)] {
            mem.write_u64(dyn_wt + off, p).unwrap();
        }
        let trace = Arc::new(Mutex::new(Vec::<(usize, u64)>::new()));
        let mut reg = StubRegistry::new();
        let mut imports = Vec::new();
        for (i, name) in ["any_destroy", "any_copy", "any_take"]
            .into_iter()
            .enumerate()
        {
            let trace = trace.clone();
            reg.register(
                name,
                stub_handler(move |a, m, _| {
                    let (p, t) = if i == 0 {
                        (a.args[0], a.args[1])
                    } else {
                        (a.args[1], a.args[2])
                    };
                    assert_eq!(t, dyn_meta);
                    let value = m.read_u64(p).unwrap();
                    trace.lock().unwrap().push((i, value));
                    if i != 0 {
                        m.write_u64(a.args[0], value).unwrap();
                    }
                    StubOutcome::Return(a.args[0])
                }),
            );
            imports.push(ResolvedImport {
                name: name.into(),
                library: None,
                stub_addr: 0x7000 + i as u64 * 16,
                known: true,
            });
        }
        let src = 0x10300;
        let dst = 0x10400;
        mem.write_u64(src, 0xabcdef).unwrap();
        mem.write_u64(src + 24, dyn_meta).unwrap();
        mem.write_u64(dst + 32, 0xfeedface).unwrap();
        let w = (0..8)
            .map(|i| mem.read_u64(vwt + i * 8).unwrap())
            .collect::<Vec<_>>();
        let mut machine = Machine::new(CpuState::new(0, 0x20ff0), mem, reg, imports);
        assert_eq!(
            machine
                .call_guest(w[2], &[dst, src, meta], &[], 128)
                .unwrap()
                .exit_code,
            dst as i64
        );
        assert_eq!(machine.memory.read_u64(dst).unwrap(), 0xabcdef);
        assert_eq!(machine.memory.read_u64(dst + 24).unwrap(), dyn_meta);
        machine.memory.write_u64(src, 0x1234).unwrap();
        machine
            .call_guest(w[3], &[dst, src, meta], &[], 128)
            .unwrap();
        machine
            .call_guest(w[5], &[dst, src, meta], &[], 128)
            .unwrap();
        machine
            .call_guest(w[5], &[dst, dst, meta], &[], 128)
            .unwrap();
        machine.call_guest(w[1], &[dst, meta], &[], 128).unwrap();
        assert_eq!(
            *trace.lock().unwrap(),
            vec![
                (1, 0xabcdef),
                (0, 0xabcdef),
                (1, 0x1234),
                (0, 0x1234),
                (2, 0x1234),
                (0, 0x1234)
            ]
        );
        assert_eq!(machine.memory.read_u64(dst + 32).unwrap(), 0xfeedface);
        machine.memory.write_u64(dyn_meta, 0x200).unwrap();
        assert!(machine
            .call_guest(w[2], &[dst, src, meta], &[], 128)
            .is_err());
    }
}
