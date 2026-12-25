//! Swift Optional<Any>: a four-word existential, with a null dynamic metadata
//! pointer at +24 denoting None. Initialized inline payload ownership always
//! dispatches through the actual dynamic value witnesses. Boxed copy/destroy
//! is unsupported and traps; boxed take preserves the previous ownership
//! transfer (moving the complete 32-byte existential, not copying a box).
use super::{GuestMemory, StubOutcome};
use wineglass_runtime::stubs::StubArgs;
use wineglass_runtime::swift_existential::is_certified_inline_opaque;

const RET: u32 = 0xd65f03c0;
const TRAP: u32 = 0xd4200000;

fn code(m: &mut GuestMemory, p: u64, words: &[u32]) -> Option<()> {
    for (i, &word) in words.iter().enumerate() {
        m.write_u32(p + i as u64 * 4, word).ok()?;
    }
    Some(())
}
fn branch_cond(from: u64, to: u64, condition: u32) -> u32 {
    0x54000000 | ((((to as i64 - from as i64) / 4) as u32 & 0x7ffff) << 5) | condition
}
fn cbz(from: u64, to: u64, reg: u32, wide: bool) -> u32 {
    (if wide { 0xb4000000 } else { 0x34000000 })
        | ((((to as i64 - from as i64) / 4) as u32 & 0x7ffff) << 5)
        | reg
}
fn tbnz17(from: u64, to: u64, reg: u32) -> u32 {
    0x37880000 | ((((to as i64 - from as i64) / 4) as u32 & 0x3fff) << 5) | reg
}
fn jump(from: u64, to: u64, link: bool) -> u32 {
    (if link { 0x94000000 } else { 0x14000000 })
        | (((to as i64 - from as i64) / 4) as u32 & 0x3ffffff)
}
fn ldr(rt: u32, rn: u32, off: u32) -> u32 {
    0xf9400000 | ((off / 8) << 10) | (rn << 5) | rt
}

/// The known Any metadata import is the full metadata (address point - 8),
/// not a guessed descriptor. The Optional value witnesses work without this
/// import too, so no additional nominal metadata identity is fabricated.
fn any_payload_meta(a: &StubArgs, m: &GuestMemory) -> Option<u64> {
    let mut candidates = a.addr_names.iter().filter_map(|(&p, name)| {
        if name.trim_start_matches('_') != "$sypN" {
            return None;
        }
        let meta = p.checked_add(8)?;
        is_certified_inline_opaque(m, meta).then_some(meta)
    });
    let meta = candidates.next()?;
    candidates.next().is_none().then_some(meta)
}

fn bind(m: &mut GuestMemory, payload_meta: Option<u64>) -> Option<u64> {
    let base = m.allocate_scratch(4096)?;
    let result = (|| {
        let meta = base + 0x100;
        let vwt = base + 0x200;
        let trap = base + 0x300;
        let nil = base + 0x310;
        let destroy = base + 0x330;
        let copy = base + 0x390;
        let take = base + 0x3f0;
        let raw_take = base + 0x450;
        let assign_copy = base + 0x480;
        let assign_take = base + 0x4c0;
        let get_tag = base + 0x500;
        let project = base + 0x520;
        let inject = base + 0x540;
        let done = base + 0x570;
        code(m, trap, &[TRAP])?;
        code(m, done, &[RET])?;
        code(m, nil, &[0xa9007c1f, 0xa9017c1f, RET])?; // all four words zero
        code(
            m,
            raw_take,
            &[0xa9402428, 0xa9412c2a, 0xa9002408, 0xa9012c0a, RET],
        )?;

        for (p, source, dynamic_reg, op, empty, noninline) in [
            (destroy, 0, 1, 8, done, trap),
            (copy, 1, 2, 16, nil, trap),
            (take, 1, 2, 32, nil, raw_take),
        ] {
            let mut w = vec![ldr(dynamic_reg, source, 24)];
            w.push(cbz(p + 4, empty, dynamic_reg, true));
            w.push(0xf85f8009 | (dynamic_reg << 5)); // ldur x9,[dynamicMetadata,#-8]
            w.push(cbz(p + 12, trap, 9, true));
            w.push(0xb940512a); // ldr w10,[x9,#80], flags
            w.push(tbnz17(p + 20, noninline, 10));
            w.push(0xf940212b); // ldr x11,[x9,#64], dynamic size
            w.push(0xf100017f | (24 << 10)); // cmp x11,#24
            w.push(branch_cond(p + 32, trap, 8)); // hi, not inline buffer size
            w.push(0x12001d4a); // and w10,w10,#255 (alignment mask)
            w.push(0x71001d5f); // cmp w10,#7
            w.push(branch_cond(p + 44, trap, 8));
            if source == 1 {
                // Dynamic witness owns actual payload bytes only. Publish the
                // dynamic type suffix before tail forwarding to that witness.
                w.push(0xf9000c02); // str x2,[x0,#24]
            }
            w.push(ldr(9, 9, op));
            w.push(cbz(p + w.len() as u64 * 4, trap, 9, true));
            w.push(0xd61f0120); // br x9
            if w.len() * 4 > 0x60 {
                return None;
            }
            code(m, p, &w)?;
        }
        for (p, first) in [(assign_copy, copy), (assign_take, take)] {
            code(
                m,
                p,
                &[
                    0xeb01001f,                    // cmp x0,x1
                    branch_cond(p + 4, p + 36, 0), // self-assignment
                    0xa9be07e0,                    // save x0,x1
                    0xa9017be2,                    // save x2,LR
                    0xaa0203e1,                    // destroy receives own metadata
                    jump(p + 20, destroy, true),
                    0xa9417be2,
                    0xa8c207e0,
                    jump(p + 32, first, false),
                    RET,
                ],
            )?;
        }
        code(m, get_tag, &[0xf9400c08, 0xf100011f, 0x1a9f17e0, RET])?;
        code(
            m,
            project,
            &[0xf9400c08, cbz(project + 4, trap, 8, true), RET],
        )?;
        // Case 0 (Some) validates the already initialized payload. Case 1
        // (None) writes the null discriminator after caller consumed payload.
        code(
            m,
            inject,
            &[
                0x7100043f, // cmp w1,#1
                branch_cond(inject + 4, trap, 8),
                cbz(inject + 8, inject + 16, 1, false),
                jump(inject + 12, nil, false),
                0xf9400c08,
                cbz(inject + 20, trap, 8, true),
                RET,
            ],
        )?;
        m.write_u64(meta - 8, vwt).ok()?;
        m.write_u64(meta, 0x202).ok()?; // Optional enum metadata
        if let Some(payload_meta) = payload_meta {
            m.write_u64(meta + 16, payload_meta).ok()?;
        }
        // Required VWT slots, size, stride, flags/XI, then EnumValueWitness
        // getEnumTag, destructiveProjectEnumData, destructiveInjectEnumTag.
        // Optional<Any> itself is noninline in a three-word generic ValueBuffer.
        for (i, ptr) in [
            trap,
            destroy,
            copy,
            assign_copy,
            take,
            assign_take,
            trap,
            trap,
            32,
            32,
            0x230007,
            get_tag,
            project,
            inject,
        ]
        .into_iter()
        .enumerate()
        {
            m.write_u64(vwt + i as u64 * 8, ptr).ok()?;
        }
        Some(meta)
    })();
    if result.is_none() {
        m.release_scratch(base);
    }
    result
}

#[derive(Default)]
pub(super) struct MetadataCache(Option<u64>);
impl MetadataCache {
    pub(super) fn lookup(&mut self, a: &StubArgs, m: &mut GuestMemory) -> StubOutcome {
        if let Some(meta) = self.0 {
            return StubOutcome::Return(meta);
        }
        let payload = any_payload_meta(a, m);
        let Some(meta) = bind(m, payload) else {
            eprintln!("[Swift] could not initialize Optional<Any> value witnesses");
            return StubOutcome::Exit(134);
        };
        self.0 = Some(meta);
        StubOutcome::Return(meta)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};
    use wineglass_runtime::{stub_handler, CpuState, Machine, ResolvedImport, StubRegistry};

    #[test]
    fn optional_any_metadata_cache_has_stable_address_point() {
        let mut mem = GuestMemory::new();
        let any = wineglass_runtime::swift_existential::bind_inline_opaque(&mut mem, None).unwrap();
        let mut registry = StubRegistry::new();
        let mut cache = MetadataCache::default();
        registry.register(
            "fixture_lookup",
            stub_handler(move |a, m, _| cache.lookup(a, m)),
        );
        registry.set_resolved_imports(&[ResolvedImport {
            name: "_$sypN".into(),
            library: None,
            stub_addr: any - 8,
            known: true,
        }]);
        let Some(StubOutcome::Return(meta)) =
            registry.dispatch("fixture_lookup", [0; 8], 0, 0, 0, &mut mem)
        else {
            panic!("initial Optional<Any> metadata lookup")
        };
        assert_eq!(
            registry.dispatch("fixture_lookup", [0; 8], 0, 0, 0, &mut mem),
            Some(StubOutcome::Return(meta))
        );
        assert_eq!(mem.read_u64(meta + 16).unwrap(), any);
        assert_ne!(
            meta,
            wineglass_runtime::HEAP_BASE + wineglass_runtime::HEAP_SIZE - 0x3000 + 0x100
        );
    }

    #[test]
    fn optional_any_executes_actual_guest_witnesses_for_nil_and_typed_payloads() {
        let mut mem = GuestMemory::new();
        for p in [0x7000, 0x10000, 0x20000] {
            mem.map_region(p, 0x1000);
        }
        let any = wineglass_runtime::swift_existential::bind_inline_opaque(&mut mem, None).unwrap();
        let meta = bind(&mut mem, Some(any)).unwrap();
        let vwt = mem.read_u64(meta - 8).unwrap();
        assert_eq!(mem.read_u64(meta + 16).unwrap(), any);
        assert_eq!(mem.read_u64(vwt + 64).unwrap(), 32);
        let (objc_meta, swift_meta) = (0x10100, 0x10300);
        for (dynamic, kind, size, flags) in
            [(objc_meta, 0x305, 8, 0x10007), (swift_meta, 0x200, 16, 7)]
        {
            let table = dynamic + 0x40;
            mem.write_u64(dynamic - 8, table).unwrap();
            mem.write_u64(dynamic, kind).unwrap();
            mem.write_u64(table + 64, size).unwrap();
            mem.write_u64(table + 72, size).unwrap();
            mem.write_u32(table + 80, flags).unwrap();
            for (off, ptr) in [(8, 0x7000), (16, 0x7010), (32, 0x7020)] {
                mem.write_u64(table + off, ptr).unwrap();
            }
        }
        let events = Arc::new(Mutex::new(Vec::new()));
        let mut registry = StubRegistry::new();
        let mut imports = Vec::new();
        for (i, name) in ["fixture_destroy", "fixture_copy", "fixture_take"]
            .into_iter()
            .enumerate()
        {
            let events = events.clone();
            registry.register(
                name,
                stub_handler(move |a, m, _| {
                    let (src, dynamic) = if i == 0 {
                        (a.args[0], a.args[1])
                    } else {
                        (a.args[1], a.args[2])
                    };
                    assert!(matches!(dynamic, 0x10100 | 0x10300));
                    let size = if dynamic == 0x10100 { 8 } else { 16 };
                    let bytes = m.read_bytes(src, size).unwrap();
                    events.lock().unwrap().push((i, dynamic, bytes.clone()));
                    if i != 0 {
                        m.write_bytes(a.args[0], &bytes).unwrap();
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
        let words = (0..14)
            .map(|i| mem.read_u64(vwt + i * 8).unwrap())
            .collect::<Vec<_>>();
        let mut machine = Machine::new(CpuState::new(0, 0x20ff0), mem, registry, imports);
        let (src, dst) = (0x10500, 0x10600);
        machine.memory.write_bytes(dst, &[0xa5; 40]).unwrap();
        machine
            .call_guest(words[2], &[dst, src, meta], &[], 128)
            .unwrap(); // nil copy
        assert_eq!(machine.memory.read_bytes(dst, 32).unwrap(), [0; 32]);
        assert_eq!(
            machine.memory.read_u64(dst + 32).unwrap(),
            0xa5a5a5a5a5a5a5a5
        );
        machine
            .call_guest(words[1], &[dst, meta], &[], 128)
            .unwrap();
        assert!(events.lock().unwrap().is_empty());
        assert_eq!(
            machine
                .call_guest(words[11], &[dst, meta], &[], 128)
                .unwrap()
                .exit_code,
            1
        );
        machine.memory.write_u64(src, 0x1234).unwrap();
        machine.memory.write_u64(src + 24, objc_meta).unwrap();
        machine
            .call_guest(words[2], &[dst, src, meta], &[], 128)
            .unwrap();
        assert_eq!(machine.memory.read_u64(dst).unwrap(), 0x1234);
        assert_eq!(machine.memory.read_u64(dst + 24).unwrap(), objc_meta);
        assert_eq!(
            machine
                .call_guest(words[11], &[dst, meta], &[], 128)
                .unwrap()
                .exit_code,
            0
        );
        machine
            .call_guest(words[12], &[dst, meta], &[], 128)
            .unwrap();
        machine.memory.write_u64(src, 0x5678).unwrap();
        machine.memory.write_u64(src + 8, 0x9abc).unwrap();
        machine.memory.write_u64(src + 24, swift_meta).unwrap();
        machine
            .call_guest(words[3], &[dst, src, meta], &[], 128)
            .unwrap();
        assert_eq!(machine.memory.read_u64(dst + 8).unwrap(), 0x9abc);
        assert_eq!(machine.memory.read_u64(dst + 24).unwrap(), swift_meta);
        machine
            .call_guest(words[5], &[dst, src, meta], &[], 128)
            .unwrap();
        machine
            .call_guest(words[5], &[dst, dst, meta], &[], 128)
            .unwrap();
        machine
            .call_guest(words[1], &[dst, meta], &[], 128)
            .unwrap();
        machine
            .call_guest(words[13], &[dst, 1, meta], &[], 128)
            .unwrap();
        assert_eq!(machine.memory.read_bytes(dst, 32).unwrap(), [0; 32]);
        assert_eq!(
            events
                .lock()
                .unwrap()
                .iter()
                .map(|(op, ty, _)| (*op, *ty))
                .collect::<Vec<_>>(),
            [
                (1, objc_meta),
                (0, objc_meta),
                (1, swift_meta),
                (0, swift_meta),
                (2, swift_meta),
                (0, swift_meta)
            ]
        );
        // Boxed payloads require separate ownership logic; copy/destroy must
        // trap. Preserve the prior exact transfer of its original 32 bytes.
        machine
            .memory
            .write_u32(swift_meta + 0x40 + 80, 0x20007)
            .unwrap();
        assert!(machine
            .call_guest(words[2], &[dst, src, meta], &[], 128)
            .is_err());
        assert!(machine
            .call_guest(words[1], &[src, meta], &[], 128)
            .is_err());
        machine
            .call_guest(words[4], &[dst, src, meta], &[], 128)
            .unwrap();
        assert_eq!(
            machine.memory.read_bytes(dst, 32).unwrap(),
            machine.memory.read_bytes(src, 32).unwrap()
        );
    }
}
