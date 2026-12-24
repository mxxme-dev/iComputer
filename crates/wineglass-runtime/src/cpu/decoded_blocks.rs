//! Bounded predecoded A64 blocks for unobserved, budgeted interpreter slices.
//! This is an interpreter, not a JIT: blocks contain Rust enums, never executable bytes.
//! Cache only contiguous instructions within a single guest memory page and mapping.
//! Verify exact bytes on every positive hit unless the opt-in resident
//! instruction-page generation stamp proves they are unchanged. A store or
//! branch always ends a block, so a block cannot execute modified lookahead.
//! Block retirement preserves scalar GPR, NZCV, PC, fault and scheduler accounting.
use super::{
    audio_dsp, bit_reverse_loop, gc_scan, sign_extend, stub_callbacks, CpuState, ExecError,
    EXIT_SENTINEL,
};
use crate::{memory::PAGE_SIZE, GuestMemory};
// Fixed cost: at most 128 blocks and 16 guest instructions in a block.
const CAP: usize = 16;
const SLOTS: usize = 128;

#[derive(Clone, Copy, Debug)]
enum Op {
    Add {
        d: u8,
        n: u8,
        m: u8,
        imm: u32,
        reg: bool,
        wide: bool,
        sub: bool,
        flags: bool,
    },
    Logic {
        d: u8,
        n: u8,
        m: u8,
        kind: u8,
        wide: bool,
    },
    Wide {
        d: u8,
        v: u64,
    },
    Mem {
        t: u8,
        n: u8,
        width: u8,
        off: u32,
        store: bool,
    },
    Pair {
        a: u8,
        b: u8,
        n: u8,
        width: u8,
        off: i16,
    },
    Jump(u64),
    Cond {
        condition: u8,
        target: u64,
    },
    Cb {
        t: u8,
        nz: bool,
        wide: bool,
        target: u64,
    },
    Tb {
        t: u8,
        nz: bool,
        bit: u8,
        target: u64,
    },
    Empty,
}
impl Op {
    fn terminal(self) -> bool {
        matches!(
            self,
            Self::Jump(_)
                | Self::Cond { .. }
                | Self::Cb { .. }
                | Self::Tb { .. }
                | Self::Mem { store: true, .. }
        )
    }
}
fn decode(w: u32, pc: u64, fast_bit_reverse: bool) -> Option<Op> {
    // Do not replace interpreter accelerator-signature entry points.
    if audio_dsp::span(w).is_some()
        || gc_scan::span(w).is_some()
        || (fast_bit_reverse && bit_reverse_loop::span(w).is_some())
        || matches!(w, 0x54ff_ff81 | 0x54ff_ff61)
    {
        return None;
    }
    let wide = w >> 31 != 0;
    let d = (w & 31) as u8;
    let n = (w >> 5 & 31) as u8;
    let m = (w >> 16 & 31) as u8;
    let flags = w >> 29 & 1 != 0;
    let sub = w >> 30 & 1 != 0;
    let branch = |bits: u32, v: u32| -> Option<u64> {
        let t = pc.wrapping_add((sign_extend(v as i64, bits) << 2) as u64);
        (t != 0).then_some(t)
    };
    Some(if w & 0x1f80_0000 == 0x1100_0000 {
        Op::Add {
            d,
            n,
            m: 0,
            imm: ((w >> 10) & 4095) << ((w >> 22 & 1) * 12),
            reg: false,
            wide,
            sub,
            flags,
        }
    } else if w & 0x1fe0_fc00 == 0x0b00_0000 {
        Op::Add {
            d,
            n,
            m,
            imm: 0,
            reg: true,
            wide,
            sub,
            flags,
        }
    } else if w & 0x1fe0_fc00 == 0x0a00_0000 {
        Op::Logic {
            d,
            n,
            m,
            kind: (w >> 29 & 3) as u8,
            wide,
        }
    } else if w & 0x7f80_0000 == 0x5280_0000 && (wide || w >> 22 & 1 == 0) {
        Op::Wide {
            d,
            v: u64::from(w >> 5 & 0xffff) << ((w >> 21 & 3) * 16),
        }
    } else if w & 0x3f80_0000 == 0x3900_0000 {
        let sh = w >> 30;
        Op::Mem {
            t: d,
            n,
            width: 1 << sh,
            off: (w >> 10 & 4095) << sh,
            store: w >> 22 & 1 == 0,
        }
    } else if w & 0x7fc0_0000 == 0x2940_0000 {
        let width = if wide { 8 } else { 4 };
        Op::Pair {
            a: d,
            b: (w >> 10 & 31) as u8,
            n,
            width,
            off: sign_extend((w >> 15 & 127) as i64, 7) as i16 * width as i16,
        }
    } else if w & 0xfc00_0000 == 0x1400_0000 {
        Op::Jump(branch(26, w & 0x3ff_ffff)?)
    } else if w & 0xff00_0010 == 0x5400_0000 {
        Op::Cond {
            condition: d & 15,
            target: branch(19, w >> 5 & 0x7ffff)?,
        }
    } else if w & 0x7e00_0000 == 0x3400_0000 {
        Op::Cb {
            t: d,
            nz: w >> 24 & 1 != 0,
            wide,
            target: branch(19, w >> 5 & 0x7ffff)?,
        }
    } else if w & 0x7e00_0000 == 0x3600_0000 {
        Op::Tb {
            t: d,
            nz: w >> 24 & 1 != 0,
            bit: ((u32::from(wide) << 5) | (w >> 19 & 31)) as u8,
            target: branch(14, w >> 5 & 0x3fff)?,
        }
    } else {
        return None;
    })
}
#[derive(Clone)]
struct Block {
    pc: u64,
    len: u8,
    generation: Option<u64>,
    words: [u8; 4 * CAP],
    ops: [Op; CAP],
}
pub(super) struct Cache {
    slots: Vec<Option<Block>>,
    generations: bool,
    #[cfg(test)]
    stamp_hits: u64,
    reject: [(u64, u32, Option<u32>); SLOTS],
    pub(super) retry_at: u64,
    window: u64,
    useful: u64,
    pub(super) steps: u64,
    pub(super) hits: u64,
    pub(super) builds: u64,
}
impl Default for Cache {
    fn default() -> Self {
        Self {
            slots: vec![None; SLOTS],
            generations: std::env::var_os("WINEGLASS_FAST_DECODED_GENERATIONS").as_deref()
                == Some(std::ffi::OsStr::new("1")),
            #[cfg(test)]
            stamp_hits: 0,
            reject: [(0, 0, None); SLOTS],
            retry_at: 0,
            window: 0,
            useful: 0,
            steps: 0,
            hits: 0,
            builds: 0,
        }
    }
}
const START: [bool; 1024] = {
    let mut v = [false; 1024];
    let mut i = 0;
    while i < 1024 {
        let w = (i as u32) << 22;
        v[i] = (w & 0x1f80_0000 == 0x1100_0000)
            || (w & 0x1fc0_0000 == 0x0b00_0000)
            || (w & 0x1fc0_0000 == 0x0a00_0000)
            || (w & 0x7f80_0000 == 0x5280_0000)
            || (w & 0x3fc0_0000 == 0x3940_0000)
            || (w & 0x7fc0_0000 == 0x2940_0000);
        i += 1;
    }
    v
};
impl Cache {
    pub(super) fn snapshot(&self) -> [u64; 3] {
        [self.steps, self.hits, self.builds]
    }
    // Unpromising code phases pay no per-instruction probing: use the same
    // old interpreter specialization for a bounded 32K guest-instruction
    // cooldown, then allow one new 1K-instruction observation window.
    #[inline]
    pub(super) fn note_window(&mut self, old: u64, now: u64, credited: u64) {
        self.window = self.window.saturating_add(now.saturating_sub(old));
        self.useful = self
            .useful
            .saturating_add(self.steps.saturating_sub(credited));
        if self.window >= 1024 {
            if self.useful.saturating_mul(16) < self.window {
                self.retry_at = now.saturating_add(32 * 1024);
            }
            self.window = 0;
            self.useful = 0;
        }
    }
    #[inline]
    pub(super) fn admits(&self, pc: u64, word: u32, memory: &mut GuestMemory) -> bool {
        if !START[(word >> 22) as usize] {
            return false;
        }
        let (tag, first, next) = self.reject[(((pc >> 2) ^ (pc >> 11)) as usize) & (SLOTS - 1)];
        if tag != pc || first != word {
            return true;
        }
        // A wholly unsupported first word is enough to decline. If only a
        // one-op prefix was supported, recheck its second word via the normal
        // instruction cache. Its code write/revocation invalidation is exact.
        next.is_some_and(|expected| {
            pc.checked_add(4)
                .and_then(|next_pc| memory.instruction(next_pc).ok())
                != Some(expected)
        })
    }
    pub(super) fn run(
        &mut self,
        c: &mut CpuState,
        m: &mut GuestMemory,
        steps: &mut u64,
        budget: u32,
        stublo: u64,
        stubhi: u64,
        native: Option<u64>,
        fast_bit_reverse: bool,
    ) -> Result<u32, ExecError> {
        let pc = c.pc;
        if budget < 2 || pc & 3 != 0 || pc == 0 {
            return Ok(0);
        }
        let room = (PAGE_SIZE as usize - (pc as usize & (PAGE_SIZE as usize - 1))).min(4 * CAP);
        if room < 8 || pc.checked_add(room as u64).is_none() {
            return Ok(0);
        }
        let index = ((pc >> 2) ^ (pc >> 11)) as usize & (SLOTS - 1);
        // Stamp hits require an aligned, fully mapped resident code page
        // observed by the preceding ordinary instruction fetch. Otherwise
        // keep the same exact byte and owner check as the reference route.
        let generation = if self.generations {
            m.cached_instruction_generation(pc)
        } else {
            None
        };
        let stamp_hit = generation.is_some()
            && self.slots[index]
                .as_ref()
                .is_some_and(|b| b.pc == pc && b.generation == generation);
        if stamp_hit {
            #[cfg(test)]
            {
                self.stamp_hits += 1;
            }
            self.hits += 1;
        } else {
            let Some(view) = m.page_slice(pc, room) else {
                return Ok(0);
            };
            let hit = self.slots[index].as_ref().is_some_and(|b| {
                let n = 4 * usize::from(b.len.max(1));
                b.pc == pc && b.words[..n] == view[..n]
            });
            if hit {
                self.slots[index].as_mut().unwrap().generation = generation;
                self.hits += 1;
            } else {
                let mut b = Block {
                    pc,
                    len: 0,
                    generation,
                    words: [0; 4 * CAP],
                    ops: [Op::Empty; CAP],
                };
                b.words[..4].copy_from_slice(&view[..4]);
                for (j, chunk) in view.chunks_exact(4).enumerate() {
                    let w = u32::from_le_bytes(chunk.try_into().unwrap());
                    let Some(op) = decode(w, pc + 4 * j as u64, fast_bit_reverse) else {
                        break;
                    };
                    b.words[4 * j..4 * j + 4].copy_from_slice(chunk);
                    b.ops[j] = op;
                    b.len += 1;
                    if op.terminal() {
                        break;
                    }
                }
                if b.len < 2 {
                    self.reject[index] = (
                        pc,
                        u32::from_le_bytes(view[..4].try_into().unwrap()),
                        (b.len == 1).then(|| u32::from_le_bytes(view[4..8].try_into().unwrap())),
                    );
                    return Ok(0);
                }
                self.slots[index] = Some(b);
                self.builds += 1;
            }
        }
        let b = self.slots[index].as_ref().unwrap();
        if b.len < 2 {
            return Ok(0);
        }
        let count = u32::from(b.len).min(budget);
        let end = pc + u64::from(count) * 4;
        let has = |p: u64| (pc..end).contains(&p);
        if has(EXIT_SENTINEL)
            || has(stub_callbacks::CALLBACK_RETURN)
            || (pc <= stubhi && stublo < end)
            || native.is_some_and(has)
        {
            return Ok(0);
        }
        let trim = |v: u64, wide: bool| if wide { v } else { u64::from(v as u32) };
        for j in 0..count {
            let at = pc + 4 * u64::from(j);
            let lr = c.x[30];
            *steps += 1;
            c.pc = at + 4;
            let fld = |e| ExecError::GuestMemoryFault {
                pc: at,
                lr,
                error: e,
            };
            match b.ops[j as usize] {
                Op::Add {
                    d,
                    n,
                    m,
                    reg,
                    imm,
                    wide,
                    sub,
                    flags,
                } => {
                    let a = if reg {
                        c.read(n.into())
                    } else {
                        c.read_sp(n.into())
                    };
                    let b = if reg {
                        c.read(m.into())
                    } else {
                        u64::from(imm)
                    };
                    let v = if sub {
                        a.wrapping_sub(b)
                    } else {
                        a.wrapping_add(b)
                    };
                    if flags {
                        let w = if wide { 64 } else { 32 };
                        if sub {
                            c.set_flags_sub(a, b, v, w)
                        } else {
                            c.set_flags_add(a, b, v, w)
                        }
                    }
                    if !reg && !flags {
                        c.write_sp(d.into(), trim(v, wide))
                    } else {
                        c.write(d.into(), trim(v, wide))
                    }
                }
                Op::Logic {
                    d,
                    n,
                    m,
                    kind,
                    wide,
                } => {
                    let a = c.read(n.into());
                    let b = c.read(m.into());
                    let v = trim(
                        match kind {
                            0 | 3 => a & b,
                            1 => a | b,
                            _ => a ^ b,
                        },
                        wide,
                    );
                    if kind == 3 {
                        c.z = v == 0;
                        c.n = (v >> (if wide { 63 } else { 31 }) & 1) != 0;
                        c.c = false;
                        c.v = false
                    }
                    c.write(d.into(), v);
                }
                Op::Wide { d, v } => c.write(d.into(), v),
                Op::Mem {
                    t,
                    n,
                    width,
                    off,
                    store,
                } => {
                    let a = c.read_sp(n.into()).wrapping_add(off.into());
                    if store {
                        m.write_bytes(a, &c.read(t.into()).to_le_bytes()[..width as usize])
                            .map_err(fld)?
                    } else {
                        let v = m.read_scalar(a, width as usize).map_err(fld)?;
                        c.write(t.into(), v)
                    }
                }
                Op::Pair {
                    a,
                    b,
                    n,
                    width,
                    off,
                } => {
                    let addr = c.read_sp(n.into()).wrapping_add(off as u64);
                    let lo = m.read_scalar(addr, width as usize).map_err(fld)?;
                    let hi = m
                        .read_scalar(addr.wrapping_add(width.into()), width as usize)
                        .map_err(fld)?;
                    c.write(a.into(), lo);
                    c.write(b.into(), hi)
                }
                Op::Jump(t) => c.pc = t,
                Op::Cond { condition, target } => {
                    if c.cond(condition.into()) {
                        c.pc = target
                    }
                }
                Op::Cb {
                    t,
                    nz,
                    wide,
                    target,
                } => {
                    if (trim(c.read(t.into()), wide) != 0) == nz {
                        c.pc = target
                    }
                }
                Op::Tb { t, nz, bit, target } => {
                    if (c.read(t.into()) >> bit & 1 != 0) == nz {
                        c.pc = target
                    }
                }
                Op::Empty => unreachable!(),
            }
        }
        self.steps += u64::from(count);
        Ok(count)
    }
}

#[cfg(test)]
mod tests;
