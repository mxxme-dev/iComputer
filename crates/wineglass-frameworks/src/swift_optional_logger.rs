//! Exact Optional<any IASDKCore.DTXSystemLoggerProtocol> layout. The guest
//! compiler uses a 40-byte opaque existential and null dynamic metadata at +24
//! as the empty case. All initialized Some ownership delegates to the actual
//! dynamic witness through the shared certified existential implementation.
use super::{branch_cond, code, descriptor_name, jump, relative, GuestMemory};
use std::collections::HashMap;
use wineglass_runtime::swift_existential::{bind_inline_opaque, is_certified_inline_opaque};

#[derive(Default)]
pub(super) struct Cache(HashMap<u64, u64>);
fn identify(m: &GuestMemory, addr: u64, name: &[u8]) -> Option<u64> {
    if name.len() != 9 || name[0] != 1 || &name[5..] != b"_pSg" {
        return None;
    }
    let p = relative(m, addr.checked_add(1)?)?;
    if m.read_u32(p).ok()? != 0x10043
        || descriptor_name(m, p).as_deref() != Some("DTXSystemLoggerProtocol")
        || m.read_u32(p + 12).ok()? != 0
        || m.read_u32(p + 16).ok()? != 1
        || m.read_u32(p + 20).ok()? != 0
        || m.read_u32(p + 24).ok()? != 0x11
    {
        return None;
    }
    let module = relative(m, p.checked_add(4)?)?;
    (m.read_u32(module).ok()? == 0 && descriptor_name(m, module).as_deref() == Some("IASDKCore"))
        .then_some(p)
}
fn cbz64(from: u64, to: u64, reg: u32, nonzero: bool) -> u32 {
    0xb4000000
        | ((nonzero as u32) << 24)
        | ((((to as i64 - from as i64) / 4) as u32 & 0x7ffff) << 5)
        | reg
}
fn call(from: u64, to: u64) -> u32 {
    0x94000000 | ((((to as i64 - from as i64) / 4) as u32) & 0x3ffffff)
}
fn bind(m: &mut GuestMemory, proto: u64) -> Option<u64> {
    let payload = bind_inline_opaque(m, Some(proto))?;
    let Some(base) = m.allocate_scratch(4096) else {
        m.release_scratch(payload - 0x100);
        return None;
    };
    let result = (|| {
        let meta = base + 0x100;
        let w = base + 0x200;
        let trap = base + 0x300;
        let destroy = trap + 0x20;
        let copy = trap + 0x60;
        let take = trap + 0xa0;
        let assign_copy = trap + 0xe0;
        let assign_take = trap + 0x120;
        let get_tag = trap + 0x160;
        let project = trap + 0x180;
        let inject = trap + 0x1a0;
        code(m, trap, &[0xd4200000])?;
        // nil metadata pointer => no initialized payload to destroy.
        code(
            m,
            destroy,
            &[
                0xf9400c08,
                cbz64(destroy + 4, destroy + 24, 8, false),
                0xf9400821,
                0xf85f8029,
                0xf9400529,
                0xd61f0120,
                0xd65f03c0,
            ],
        )?;
        for (p, off) in [(copy, 16u32), (take, 32)] {
            code(
                m,
                p,
                &[
                    0xf9400c28,
                    cbz64(p + 4, p + 24, 8, false),
                    0xf9400842,
                    0xf85f8049,
                    0xf9400129 | ((off / 8) << 10),
                    0xd61f0120,
                    0xa9007c1f,
                    0xa9017c1f,
                    0xf900101f,
                    0xd65f03c0,
                ],
            )?;
        }
        // Same address: no work. Otherwise destroy old destination before
        // forwarding initialization to its new actual payload lifetime.
        for (p, init) in [(assign_copy, copy), (assign_take, take)] {
            code(
                m,
                p,
                &[
                    0xeb01001f,
                    branch_cond(p + 4, p + 36, 0),
                    0xa9be07e0,
                    0xa9017be2,
                    0xaa0203e1,
                    call(p + 20, destroy),
                    0xa9417be2,
                    0xa8c207e0,
                    jump(p + 32, init),
                    0xd65f03c0,
                ],
            )?;
        }
        code(
            m,
            get_tag,
            &[0xf9400c08, 0xf100011f, 0x1a9f17e0, 0xd65f03c0],
        )?;
        code(
            m,
            project,
            &[0xf9400c08, cbz64(project + 4, trap, 8, false), 0xd65f03c0],
        )?;
        // Destructive injection does not release: the caller has already
        // consumed the payload when injecting None, per value witness ABI.
        code(
            m,
            inject,
            &[
                0x7100043f,
                branch_cond(inject + 4, trap, 8),
                super::cbz(inject + 8, inject + 28, 1, false),
                0xa9007c1f,
                0xa9017c1f,
                0xf900101f,
                0xd65f03c0,
                0xf9400c08,
                cbz64(inject + 32, trap, 8, false),
                0xd65f03c0,
            ],
        )?;
        m.write_u64(meta - 8, w).ok()?;
        m.write_u64(meta, 0x202).ok()?;
        // Reflection nominal descriptor unavailable; actual payload metadata.
        m.write_u64(meta + 16, payload).ok()?;
        for (i, v) in [
            trap,
            destroy,
            copy,
            assign_copy,
            take,
            assign_take,
            trap,
            trap,
            40,
            40,
            0x230007,
            get_tag,
            project,
            inject,
        ]
        .into_iter()
        .enumerate()
        {
            m.write_u64(w + 8 * i as u64, v).ok()?;
        }
        Some(meta)
    })();
    if result.is_none() {
        m.release_scratch(base);
        m.release_scratch(payload - 0x100);
    }
    result
}
impl Cache {
    pub(super) fn lookup(
        &mut self,
        m: &mut GuestMemory,
        addr: u64,
        name: &[u8],
    ) -> Option<super::super::StubOutcome> {
        use super::super::StubOutcome;
        let proto = identify(m, addr, name)?;
        if let Some(&meta) = self.0.get(&proto) {
            let valid = m.read_u64(meta + 16).ok().is_some_and(|p| {
                is_certified_inline_opaque(m, p) && m.read_u64(p + 16).ok() == Some(proto)
            });
            return Some(if valid {
                StubOutcome::Return(meta)
            } else {
                StubOutcome::Exit(134)
            });
        }
        let Some(meta) = bind(m, proto) else {
            return Some(StubOutcome::Exit(134));
        };
        self.0.insert(proto, meta);
        eprintln!(
            "[wineglass:swift] Optional DTXSystemLoggerProtocol metadata: verified opaque layout"
        );
        Some(StubOutcome::Return(meta))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use wineglass_runtime::{CpuState, Machine, StubRegistry};
    #[test]
    fn verified_logger_symbolic_optional_executes_nil_and_some_witnesses() {
        let mut m = GuestMemory::new();
        for p in [0x10000, 0x20000] {
            m.map_region(p, 0x1000);
        }
        let addr = 0x10100u64;
        let proto = 0x10200u64;
        let module = 0x10300u64;
        let mut name = [0u8; 9];
        name[0] = 1;
        name[1..5].copy_from_slice(&((proto - addr - 1) as i32).to_le_bytes());
        name[5..].copy_from_slice(b"_pSg");
        m.write_bytes(addr, &name).unwrap();
        m.write_u32(proto, 0x10043).unwrap();
        m.write_u32(proto + 4, (module - proto - 4) as u32).unwrap();
        m.write_u32(proto + 8, 0x10400 - proto as u32 - 8).unwrap();
        m.write_u32(proto + 16, 1).unwrap();
        m.write_u32(proto + 24, 0x11).unwrap();
        m.write_bytes(0x10400, b"DTXSystemLoggerProtocol\0")
            .unwrap();
        m.write_u32(module + 8, 0x10440 - module as u32 - 8)
            .unwrap();
        m.write_bytes(0x10440, b"IASDKCore\0").unwrap();
        assert_eq!(identify(&m, addr, &name), Some(proto));
        let mut cache = Cache::default();
        let super::super::super::StubOutcome::Return(meta) =
            cache.lookup(&mut m, addr, &name).unwrap()
        else {
            panic!("metadata")
        };
        assert_eq!(
            cache.lookup(&mut m, addr, &name),
            Some(super::super::super::StubOutcome::Return(meta))
        );
        let w = m.read_u64(meta - 8).unwrap();
        assert_eq!(m.read_u64(w + 64).unwrap(), 40);
        let src = 0x10500;
        let dst = 0x10540;
        m.write_u64(dst + 24, 1).unwrap();
        let destroy = m.read_u64(w + 8).unwrap();
        let copy = m.read_u64(w + 16).unwrap();
        let take = m.read_u64(w + 32).unwrap();
        let tag = m.read_u64(w + 88).unwrap();
        let dynamic = 0x10600;
        let dynamic_w = 0x10700;
        m.write_u64(dynamic - 8, dynamic_w).unwrap();
        m.write_u64(dynamic_w + 64, 8).unwrap();
        m.write_u32(dynamic_w + 80, 7).unwrap();
        let cp = 0x10800;
        let de = 0x10820;
        code(&mut m, cp, &[0xf9400028, 0xf9000008, 0xd65f03c0]).unwrap();
        code(&mut m, de, &[0xf900001f, 0xd65f03c0]).unwrap();
        for off in [16, 32] {
            m.write_u64(dynamic_w + off, cp).unwrap();
        }
        m.write_u64(dynamic_w + 8, de).unwrap();
        let mut vm = Machine::new(CpuState::new(0, 0x20ff0), m, StubRegistry::new(), vec![]);
        vm.call_guest(copy, &[dst, src, meta], &[], 128).unwrap();
        assert_eq!(vm.memory.read_u64(dst + 24).unwrap(), 0);
        assert_eq!(
            vm.call_guest(tag, &[dst, meta], &[], 128)
                .unwrap()
                .exit_code,
            1
        );
        vm.call_guest(destroy, &[dst, meta], &[], 128).unwrap();
        vm.memory.write_u64(src, 99).unwrap();
        vm.memory.write_u64(src + 24, dynamic).unwrap();
        vm.memory.write_u64(src + 32, 0x10900).unwrap();
        vm.call_guest(copy, &[dst, src, meta], &[], 128).unwrap();
        assert_eq!(vm.memory.read_u64(dst).unwrap(), 99);
        assert_eq!(vm.memory.read_u64(dst + 32).unwrap(), 0x10900);
        assert_eq!(
            vm.call_guest(tag, &[dst, meta], &[], 128)
                .unwrap()
                .exit_code,
            0
        );
        vm.call_guest(destroy, &[dst, meta], &[], 128).unwrap();
        assert_eq!(vm.memory.read_u64(dst).unwrap(), 0);
        vm.call_guest(take, &[dst, src, meta], &[], 128).unwrap();
        assert_eq!(vm.memory.read_u64(dst).unwrap(), 99);
        vm.memory.write_u32(proto + 16, 2).unwrap();
        assert!(identify(&vm.memory, addr, &name).is_none());
    }
}
