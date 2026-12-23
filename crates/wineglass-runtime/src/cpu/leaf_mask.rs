//! Optional exact acceleration of a compiler-generated integer mask-test leaf.
//!
//! Recognizes A64 instruction/operand relationships at any guest PC, not an
//! application address or remembered classification result. Extracts immediate
//! fields from checked code, validates all 80 bytes on every admitted call,
//! and implements the selected original instructions with the same registers,
//! flags, memory reads and charge. Declines atomically on insufficient budget,
//! code/shape mismatch, memory fault, or an external execution boundary.
use super::{audio_dsp, decode_bitmask, gc_scan, CpuState};
use crate::GuestMemory;

pub(super) const BYTES: u64 = 80;
pub(super) const MIN_STEPS: u32 = 11;

#[inline]
pub(super) fn first(word: u32) -> bool {
    word & 0xffc0_03ff == 0xb940_0008 // LDR W8,[X0,#scaled immediate]
}

#[derive(Clone, Copy)]
pub(super) struct Leaf {
    first_off: u64,
    shr: u32,
    sub: u32,
    low_mask: u32,
    threshold: u32,
    table: u32,
    high_mask: u32,
    high_eq: u32,
    ptr1: u64,
    ptr2: u64,
    ptr3: u64,
    flag_bit: u32,
    yes: u32,
    no: u32,
}
impl Leaf {
    fn parse(words: &[u32; 20]) -> Option<Self> {
        let w = words;
        let mask = |i: usize, m: u32, v: u32| w[i] & m == v;
        // The fixed register/relative-control-flow shape ensures all
        // live-outs are known. Immediate fields are deliberately variable.
        if !first(w[0])
            || !mask(1,0xffe0_ffff,0x5300_7d09) // LSR W9,W8,#imm
            || !mask(2,0xff80_03ff,0x5100_0129) // SUB W9,W9,#imm
            || !mask(3,0xffc0_03ff,0x1200_012a) // AND W10,W9,#imm
            || !mask(4,0xff80_03ff,0x7100_015f) // CMP W10,#imm
            || w[5]!=0x5400_0082 // B.HS word 9
            || !mask(6,0xffc0_001f,0x5280_000a) // MOVZ W10,#imm
            || w[7]!=0x1ac9_2549 // LSRV W9,W10,W9
            || w[8]!=0x3700_0109 // TBNZ W9,#0,word 16
            || !mask(9,0xffc0_03ff,0x1200_0108) // AND W8,W8,#imm
            || !mask(10,0xff80_03ff,0x7100_011f) // CMP W8,#imm
            || w[11]!=0x5400_00e1 // B.NE word 18
            || !mask(12,0xffc0_03ff,0xf940_0008) // LDR X8,[X0,#imm]
            || !mask(13,0xffc0_03ff,0xf940_0108) // LDR X8,[X8,#imm]
            || !mask(14,0xffc0_03ff,0xb940_0108) // LDR W8,[X8,#imm]
            || !mask(15,0xff07_ffff,0x3700_0068) // TBNZ W8,#bit,word 18
            || !mask(16,0xffc0_001f,0x5280_0000) // MOVZ W0,#imm
            || w[17]!=0xd65f_03c0
            || !mask(18,0xffc0_001f,0x5280_0000)
            || w[19]!=0xd65f_03c0
            || w.iter().any(|&v|audio_dsp::span(v).is_some()||gc_scan::span(v).is_some()
                ||matches!(v,0x54ff_ff81|0x54ff_ff61))
        {
            return None;
        }
        let imm = |i: usize| ((w[i] >> 10) & 4095) << ((w[i] >> 22 & 1) * 12);
        let mov = |i: usize| ((w[i] >> 5) & 65535) << ((w[i] >> 21 & 1) * 16);
        let bitmask =
            |i: usize| decode_bitmask(0, w[i] >> 16 & 63, w[i] >> 10 & 63).map(|v| v as u32);
        Some(Self {
            first_off: u64::from(imm12(w[0])) * 4,
            shr: w[1] >> 16 & 31,
            sub: imm(2),
            low_mask: bitmask(3)?,
            threshold: imm(4),
            table: mov(6),
            high_mask: bitmask(9)?,
            high_eq: imm(10),
            ptr1: u64::from(imm12(w[12])) * 8,
            ptr2: u64::from(imm12(w[13])) * 8,
            ptr3: u64::from(imm12(w[14])) * 4,
            flag_bit: w[15] >> 19 & 31,
            yes: mov(16),
            no: mov(18),
        })
    }

    // Work on local architectural values only. If any read or budget check
    // fails, the scalar path executes the original instructions and reports
    // their exact fault, flags and partially retired state.
    pub(super) fn run(self, cpu: &mut CpuState, memory: &GuestMemory, budget: u32) -> Option<u32> {
        if budget < MIN_STEPS || cpu.x[30] == 0 {
            return None;
        }
        let input = cpu.x[0];
        let mut w8 = memory.read_u32(input.wrapping_add(self.first_off)).ok()?;
        let mut w9 = (w8 >> self.shr).wrapping_sub(self.sub);
        let mut w10 = w9 & self.low_mask;
        let mut lhs = w10;
        let mut rhs = self.threshold;
        let mut n = 6;
        let mut yes = false;
        if w10 < self.threshold {
            w10 = self.table;
            w9 = w10 >> (w9 & 31);
            n += 3;
            yes = w9 & 1 != 0;
        }
        if !yes {
            w8 &= self.high_mask;
            lhs = w8;
            rhs = self.high_eq;
            n += 3;
            if w8 == self.high_eq {
                // Three dependent loads. No host dereference or address mask.
                let a = memory.read_u64(input.wrapping_add(self.ptr1)).ok()?;
                let b = memory.read_u64(a.wrapping_add(self.ptr2)).ok()?;
                w8 = memory.read_u32(b.wrapping_add(self.ptr3)).ok()?;
                n += 4;
                yes = w8 & (1u32 << self.flag_bit) == 0;
            }
        }
        n += 2; // MOVZ result and RET
        if n > budget {
            return None;
        }
        cpu.x[0] = u64::from(if yes { self.yes } else { self.no });
        cpu.x[8] = u64::from(w8);
        cpu.x[9] = u64::from(w9);
        cpu.x[10] = u64::from(w10);
        cpu.set_flags_sub(
            u64::from(lhs),
            u64::from(rhs),
            u64::from(lhs.wrapping_sub(rhs)),
            32,
        );
        cpu.pc = cpu.x[30];
        Some(n)
    }
}
#[inline]
fn imm12(w: u32) -> u32 {
    w >> 10 & 4095
}

struct Cached {
    pc: u64,
    words: [u8; BYTES as usize],
    leaf: Leaf,
}
#[derive(Clone, Copy, Default)]
struct Reject {
    pc: u64,
    word: u32,
    remaining: u8,
}
pub(super) struct Cache {
    entry: Option<Cached>,
    // A negative entry *only* declines to scalar for a bounded number of
    // encounters. It can never authorize execution; stale negatives after code
    // mutation are harmless and retried promptly. Positive entries always
    // validate all bytes before use.
    reject: [Reject; 64],
    pub(super) calls: u64,
    pub(super) steps: u64,
    pub(super) retry_at: u64,
    window: u64,
    useful: u64,
}
impl Default for Cache {
    fn default() -> Self {
        Self {
            entry: None,
            reject: [Reject::default(); 64],
            calls: 0,
            steps: 0,
            retry_at: 0,
            window: 0,
            useful: 0,
        }
    }
}
impl Cache {
    pub(super) fn snapshot(&self) -> [u64; 2] {
        [self.calls, self.steps]
    }
    // Cold code phases use the identical non-probing interpreter. We only
    // resample briefly after bounded guest instruction progress, so a hot new
    // phase can recover without a per-instruction clock or broad cache churn.
    #[inline]
    pub(super) fn note_window(&mut self, old: u64, now: u64, credited: u64) {
        self.window = self.window.saturating_add(now.saturating_sub(old));
        self.useful = self
            .useful
            .saturating_add(self.steps.saturating_sub(credited));
        if self.window >= 4096 {
            if self.useful.saturating_mul(64) < self.window {
                self.retry_at = now.saturating_add(64 * 1024);
            }
            self.window = 0;
            self.useful = 0;
        }
    }
    pub(super) fn probe(&mut self, pc: u64, word: u32, memory: &GuestMemory) -> Option<Leaf> {
        if pc & 3 != 0 || pc.checked_add(BYTES).is_none() {
            return None;
        }
        let at = (((pc >> 2) ^ (pc >> 11)) as usize) & 63;
        let has_positive = self.entry.as_ref().is_some_and(|e| e.pc == pc);
        if !has_positive {
            let r = &mut self.reject[at];
            if r.pc == pc && r.word == word && r.remaining != 0 {
                r.remaining -= 1;
                return None;
            }
        }
        let bytes = memory.page_slice(pc, BYTES as usize)?;
        // A successful acceleration always validates the entire leaf,
        // including both possible returns and untaken branches.
        if let Some(e) = &self.entry {
            if e.pc == pc && e.words.as_slice() == bytes {
                return Some(e.leaf);
            }
        }
        let second = u32::from_le_bytes(bytes[4..8].try_into().unwrap());
        if second & 0xffe0_ffff == 0x5300_7d09 {
            let mut words = [0; 20];
            for (out, chunk) in words.iter_mut().zip(bytes.chunks_exact(4)) {
                *out = u32::from_le_bytes(chunk.try_into().unwrap());
            }
            if let Some(leaf) = Leaf::parse(&words) {
                self.entry = Some(Cached {
                    pc,
                    words: bytes.try_into().unwrap(),
                    leaf,
                });
                return Some(leaf);
            }
        }
        if has_positive {
            self.entry = None;
        }
        self.reject[at] = Reject {
            pc,
            word,
            remaining: 63,
        };
        None
    }
}

#[cfg(test)]
mod tests;
