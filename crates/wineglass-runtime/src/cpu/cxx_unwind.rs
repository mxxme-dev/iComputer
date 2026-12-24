//! Narrow Darwin AArch64 C++ primary exception support. Only ordinary FRAME
//! compact unwind with no intervening cleanups, an exact RTTI match, and a
//! trivial object destructor. Unsupported cases stay explicit runtime errors.
mod metadata;
#[cfg(test)]
mod tests;
use super::{CpuState, Machine};
use crate::GuestMemory;
use std::ops::Range;

pub(super) struct Image {
    base: u64,
    code: Vec<Range<u64>>,
    info: Vec<u8>,
    ls_base: u64,
    lsda: Vec<u8>,
}
struct Row {
    lo: u64,
    hi: u64,
    encoding: u32,
    ls: Option<u64>,
    personality: Option<u64>,
}
struct Handler {
    landing: u64,
    selector: u32,
    action: u64,
    lsda: u64,
}
impl Image {
    fn code_at(&self, pc: u64) -> bool {
        self.code.iter().any(|r| r.contains(&pc))
    }
}

fn restore(m: &GuestMemory, cpu: &mut CpuState, stack: &Range<u64>, encoding: u32) -> Option<u64> {
    let fp = cpu.x[29];
    let sp = cpu.sp;
    if fp % 16 != 0
        || sp % 16 != 0
        || sp < stack.start
        || fp < sp
        || fp.checked_add(16)? > stack.end
    {
        return None;
    }
    let mut loc = fp;
    let mut saved = || {
        loc = loc.checked_sub(8)?;
        if loc < sp {
            return None;
        }
        m.read_u64(loc).ok()
    };
    // AArch64 frame mode saves participating pairs densely directly below FP.
    for p in 0..5 {
        if encoding & (1 << p) != 0 {
            cpu.x[19 + 2 * p] = saved()?;
            cpu.x[20 + 2 * p] = saved()?
        }
    }
    for p in 0..4 {
        if encoding & (1 << (8 + p)) != 0 {
            cpu.fp[8 + 2 * p] = saved()?;
            cpu.fp[9 + 2 * p] = saved()?
        }
    }
    // Only the low D8..D15 are callee-saved. Never overwrite untouched lanes.
    let caller = m.read_u64(fp).ok()?;
    let ret = m.read_u64(fp + 8).ok()?;
    if caller < fp + 16 || caller % 16 != 0 || caller.checked_add(16)? > stack.end || ret % 4 != 0 {
        return None;
    }
    cpu.sp = fp + 16;
    cpu.x[29] = caller;
    cpu.x[30] = ret;
    Some(ret)
}

impl Machine {
    /// Called only with __TEXT-owned original section ranges; never scan guest
    /// code to infer prologues, personalities or catch addresses.
    pub fn register_cxx_unwind_image(
        &mut self,
        base: u64,
        code: Vec<Range<u64>>,
        info: Range<u64>,
        lsda: Range<u64>,
    ) {
        // ARM64e has authenticated return and exception pointers; a plain
        // PC is not a valid replacement for that protocol, even in a FRAME row.
        let header_cpu = base
            .checked_add(4)
            .and_then(|p| self.memory.read_u32(p).ok());
        let subtype = base
            .checked_add(8)
            .and_then(|p| self.memory.read_u32(p).ok());
        if self.memory.read_u32(base).ok() != Some(0xfeed_facf)
            || header_cpu != Some(0x0100_000c)
            || !subtype.is_some_and(|s| matches!(s & 0x00ff_ffff, 0 | 1))
        {
            return;
        }
        let copy = |r: &Range<u64>| {
            let n = r.end.checked_sub(r.start)?;
            if n == 0 || n > 16 * 1024 * 1024 {
                return None;
            }
            self.memory.read_bytes(r.start, n as usize).ok()
        };
        if code.is_empty()
            || self.cxx_images.len() >= 16
            || self.cxx_images.iter().any(|i| i.base == base)
        {
            return;
        }
        if let (Some(info), Some(table)) = (copy(&info), copy(&lsda)) {
            self.cxx_images.push(Image {
                base,
                code,
                info,
                ls_base: lsda.start,
                lsda: table,
            });
        }
    }

    fn find_typed_catch(&self, ret: u64, ty: u64) -> Option<(CpuState, Handler)> {
        let stack = self.threads.cxx_stack()?;
        let mut cpu = self.cpu.clone();
        let mut ret = ret;
        for _ in 0..64 {
            if ret % 4 != 0 {
                return None;
            }
            // A return PC can equal the next function's entry. Attribute it
            // to the calling instruction, as _Unwind_GetIP()-1 does.
            let ip = ret.checked_sub(1)?;
            let image = self.cxx_images.iter().find(|img| img.code_at(ip))?;
            let row = image.row(ip)?;
            if let Some(slot) = row.personality {
                let ptr = self.memory.read_u64(slot).ok()?;
                if !matches!(
                    self.stub_for_addr(ptr)?.name.as_str(),
                    "___gxx_personality_v0" | "__gxx_personality_v0"
                ) {
                    return None;
                }
            }
            if let Some(h) = image.handler(&self.memory, &row, ip, ty)? {
                if cpu.sp % 16 != 0
                    || cpu.x[29] % 16 != 0
                    || cpu.sp < stack.start
                    || cpu.x[29] < cpu.sp
                    || cpu.x[29].checked_add(16)? > stack.end
                {
                    return None;
                }
                return Some((cpu, h));
            }
            ret = restore(&self.memory, &mut cpu, &stack, row.encoding)?;
            // No host callback or thread boundary has an unwindable row.
        }
        None
    }
    /// Objective-C exact-class / id catches use the same validated compact
    /// unwind data. Decline intervening cleanups, unsupported frame encodings,
    /// arbitrary RTTI and nested exception ownership rather than guessing.
    pub(super) fn try_objc_throw(&mut self, object: u64, class: &str, ret: u64) -> bool {
        if object == 0
            || class.is_empty()
            || self.objc_catches.contains_key(&self.threads.current_id())
        {
            return false;
        }
        let trace = std::env::var_os("WINEGLASS_TRACE_EXCEPTION").is_some();
        let result = (|| {
            let stack = self.threads.cxx_stack()?;
            let mut ctx = self.cpu.clone();
            let mut ret = ret;
            for _ in 0..64 {
                if ret % 4 != 0 {
                    return None;
                }
                let ip = ret.checked_sub(1)?;
                let image = self.cxx_images.iter().find(|img| img.code_at(ip))?;
                let row = image.row(ip)?;
                if trace {
                    eprintln!(
                        "[objc-exception] checking frame ip={ip:#x} encoding={:#x}",
                        row.encoding
                    );
                }
                if let Some(slot) = row.personality {
                    let ptr = self.memory.read_u64(slot).ok()?;
                    let personality = self.stub_for_addr(ptr)?.name.trim_start_matches('_');
                    if personality != "objc_personality_v0" {
                        return None;
                    }
                }
                let h = image.handler_matching(&self.memory, &row, ip, |candidate| {
                    if candidate == 0 {
                        return true;
                    }
                    let Some(ty) = self.stub_for_addr(candidate) else {
                        return false;
                    };
                    let ty = ty.name.trim_start_matches('_');
                    ty == "OBJC_EHTYPE_id" || ty.strip_prefix("OBJC_EHTYPE_$_") == Some(class)
                })?;
                if let Some(h) = h {
                    if ctx.sp % 16 != 0
                        || ctx.x[29] % 16 != 0
                        || ctx.sp < stack.start
                        || ctx.x[29] < ctx.sp
                        || ctx.x[29].checked_add(16)? > stack.end
                    {
                        return None;
                    }
                    return Some((ctx, h));
                }
                ret = restore(&self.memory, &mut ctx, &stack, row.encoding)?;
            }
            None
        })();
        let Some((mut ctx, h)) = result else {
            if trace {
                eprintln!("[objc-exception] no supported catch path");
            }
            return false;
        };
        let Some(token) = self.memory.allocate_scratch(32) else {
            return false;
        };
        // A guest-owned opaque _Unwind_Exception token. Only objc_begin_catch
        // may consume it; never expose or invoke a host unwinder pointer.
        self.objc_catches
            .insert(self.threads.current_id(), (token, object, false));
        ctx.x[0] = token;
        ctx.x[1] = u64::from(h.selector);
        ctx.pc = h.landing;
        self.memory.reservation = None;
        self.cpu = ctx;
        crate::crash_summary::caught(self.threads.on_main_thread(), h.landing, h.selector);
        if trace {
            eprintln!(
                "[objc-exception] entering guest catch at {:#x} selector={}",
                h.landing, h.selector
            );
        }
        true
    }
    pub(super) fn objc_begin_catch(&mut self, token: u64) -> Option<u64> {
        let active = self.objc_catches.get_mut(&self.threads.current_id())?;
        if active.0 != token || active.2 {
            return None;
        }
        active.2 = true;
        Some(active.1)
    }
    pub(super) fn objc_end_catch(&mut self) -> bool {
        let id = self.threads.current_id();
        if !self.objc_catches.get(&id).is_some_and(|active| active.2) {
            return false;
        }
        let (token, _, _) = self.objc_catches.remove(&id).unwrap();
        self.memory.release_scratch(token);
        true
    }

    pub(super) fn try_primary_throw(&mut self, args: [u64; 8], ret: u64) -> bool {
        if args[0] == 0 || args[1] == 0 || args[2] != 0 {
            return false;
        }
        // __pointer_type_info does NOT have class-object catch semantics:
        // it must adjust the primary payload to the stored pointer value.
        // Match only verified class RTTI vtables at their Itanium address
        // point (two 64-bit slots past the start). Everything else is unmodeled.
        let Some(vtable) = self
            .memory
            .read_u64(args[1])
            .ok()
            .and_then(|v| v.checked_sub(16))
            .and_then(|a| self.stub_for_addr(a))
        else {
            return false;
        };
        if !matches!(
            vtable.name.trim_start_matches('_'),
            "ZTVN10__cxxabiv117__class_type_infoE"
                | "ZTVN10__cxxabiv120__si_class_type_infoE"
                | "ZTVN10__cxxabiv121__vmi_class_type_infoE"
        ) {
            return false;
        }
        let Some((mut ctx, h)) = self.find_typed_catch(ret, args[1]) else {
            return false;
        };
        let Some(unwind) = self.stubs.cxx_commit_primary(
            self.threads.current_id(),
            &mut self.memory,
            args[0],
            args[1],
            args[2],
            h.selector,
            h.action,
            h.lsda,
            h.landing,
        ) else {
            return false;
        };
        ctx.x[0] = unwind;
        ctx.x[1] = u64::from(h.selector);
        ctx.pc = h.landing;
        self.memory.reservation = None;
        self.cpu = ctx;
        crate::crash_summary::caught(self.threads.on_main_thread(), h.landing, h.selector);
        if std::env::var_os("WINEGLASS_TRACE_EXCEPTION").is_some() {
            eprintln!(
                "[exception] entering guest typed catch at {:#x} selector={}",
                h.landing, h.selector
            );
        }
        true
    }
}
