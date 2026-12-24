//! Bounded Mach-O compact-unwind v1 / Itanium LSDA reader. No symbols or app PCs.
use super::{Handler, Image, Row};
use crate::GuestMemory;

fn u16_(b: &[u8], p: usize) -> Option<usize> {
    Some(u16::from_le_bytes(b.get(p..)?.get(..2)?.try_into().ok()?) as usize)
}
fn u32_(b: &[u8], p: usize) -> Option<u32> {
    Some(u32::from_le_bytes(b.get(p..)?.get(..4)?.try_into().ok()?))
}
fn word(b: &[u8], off: usize, n: usize) -> Option<u32> {
    u32_(b, off.checked_add(n.checked_mul(4)?)?)
}
fn region(b: &[u8], off: usize, count: usize, stride: usize) -> Option<&[u8]> {
    b.get(off..)?.get(..count.checked_mul(stride)?)
}
fn floor(n: usize, key: u32, at: impl Fn(usize) -> Option<u32>) -> Option<usize> {
    let (mut lo, mut hi) = (0, n);
    while lo < hi {
        let mid = lo + (hi - lo) / 2;
        if at(mid)? <= key {
            lo = mid + 1
        } else {
            hi = mid
        }
    }
    lo.checked_sub(1)
}
fn uleb(b: &[u8], p: &mut usize) -> Option<u32> {
    let mut v = 0;
    for i in 0..5 {
        let x = *b.get(*p)?;
        *p += 1;
        if i == 4 && x & 0xf0 != 0 {
            return None;
        }
        v |= ((x & 0x7f) as u32) << (7 * i);
        if x & 0x80 == 0 {
            return Some(v);
        }
    }
    None
}
// Only a positive first action is in this subset; noncanonical negative
// large selectors and cleanups must never be treated as positive catches.
fn positive_sleb(b: &[u8], p: &mut usize) -> Option<u32> {
    let v = uleb(b, p)?;
    (v != 0 && v <= i32::MAX as u32 && b[*p - 1] & 0x40 == 0).then_some(v)
}

impl Image {
    pub(super) fn row(&self, ip: u64) -> Option<Row> {
        let q = u32::try_from(ip.checked_sub(self.base)?).ok()?;
        let b = &self.info[..];
        if word(b, 0, 0)? != 1 {
            return None;
        }
        let common = region(b, word(b, 0, 1)? as usize, word(b, 0, 2)? as usize, 4)?;
        let personalities = region(b, word(b, 0, 3)? as usize, word(b, 0, 4)? as usize, 4)?;
        let idx = region(b, word(b, 0, 5)? as usize, word(b, 0, 6)? as usize, 12)?;
        let i = floor(idx.len() / 12, q, |i| word(idx, i * 12, 0))?;
        let next = idx.get((i + 1) * 12..)?.get(..12)?;
        let first = word(idx, i * 12, 0)?;
        let limit = word(next, 0, 0)?;
        if q < first || q >= limit {
            return None;
        }
        let page = b.get(word(idx, i * 12, 1)? as usize..)?;
        let kind = word(page, 0, 0)?;
        let stride = match kind {
            2 => 8,
            3 => 4,
            _ => return None,
        };
        let count = u16_(page, 6)?;
        let entries = region(page, u16_(page, 4)?, count, stride)?;
        let start = |i: usize| {
            let w = word(entries, i * stride, 0)?;
            if kind == 2 {
                Some(w)
            } else {
                first.checked_add(w & 0xffffff)
            }
        };
        let k = floor(count, q, start)?;
        let lo = start(k)?;
        let hi = if k + 1 < count { start(k + 1)? } else { limit };
        if lo < first || q < lo || q >= hi || hi > limit {
            return None;
        }
        let e = if kind == 2 {
            word(entries, k * stride, 1)?
        } else {
            let code = (word(entries, k * stride, 0)? >> 24) as usize;
            if code < common.len() / 4 {
                word(common, 0, code)?
            } else {
                let more = region(page, u16_(page, 8)?, u16_(page, 10)?, 4)?;
                word(more, 0, code - common.len() / 4)?
            }
        };
        // Unsupported encodings must not be used, even on a handler frame.
        // FRAME only: five X pairs and four D pairs; no PAC/DWARF/frameless.
        if (e & !0x7000_0f1f) != 0x0400_0000 {
            return None;
        }
        let pi = ((e >> 28) & 3) as usize;
        let has = e & 0x4000_0000 != 0;
        if has != (pi != 0) {
            return None;
        }
        let (ls, personality) = if has {
            let p = word(idx, i * 12, 2)? as usize;
            let end = word(next, 0, 2)? as usize;
            if end < p || (end - p) % 8 != 0 {
                return None;
            }
            let table = b.get(p..end)?;
            let j = floor(table.len() / 8, lo, |j| word(table, j * 8, 0))?;
            if word(table, j * 8, 0)? != lo {
                return None;
            }
            (
                Some(self.base.checked_add(word(table, j * 8, 1)? as u64)?),
                Some(
                    self.base
                        .checked_add(word(personalities, 0, pi - 1)? as u64)?,
                ),
            )
        } else {
            (None, None)
        };
        Some(Row {
            lo: self.base.checked_add(lo as u64)?,
            hi: self.base.checked_add(hi as u64)?,
            encoding: e,
            ls,
            personality,
        })
    }

    /// Some(None) means an explicit "continue unwinding" call-site.
    /// No row, malformed/unknown encodings, mismatched type, cleanup or
    /// negative filters fail the *entire* search. Never jump past a cleanup,
    /// noexcept region, custom personality, or possible base-class handler.
    pub(super) fn handler(
        &self,
        mem: &GuestMemory,
        r: &Row,
        ip: u64,
        ty: u64,
    ) -> Option<Option<Handler>> {
        self.handler_matching(mem, r, ip, |candidate| {
            ty != 0 && candidate == ty && mem.is_mapped(ty, 16)
        })
    }

    /// Resolve a checked type-table entry with a runtime-specific matcher.
    pub(super) fn handler_matching(
        &self,
        mem: &GuestMemory,
        r: &Row,
        ip: u64,
        accept: impl Fn(u64) -> bool,
    ) -> Option<Option<Handler>> {
        let Some(ls) = r.ls else { return Some(None) };
        let p = usize::try_from(ls.checked_sub(self.ls_base)?).ok()?;
        let b = &self.lsda[p.min(self.lsda.len())..];
        let mut p = 2;
        if b.get(..2)? != [0xffu8, 0x9b] {
            return None;
        } // omitted LPStart, indirect pcrel sdata4 type refs
        let n = uleb(b, &mut p)? as usize;
        let types = p.checked_add(n)?;
        if types > b.len() || *b.get(p)? != 1 {
            return None;
        }
        p += 1; // ULEB call sites
        let n = uleb(b, &mut p)? as usize;
        let acts = p.checked_add(n)?;
        if acts > types || n > 1 << 20 {
            return None;
        }
        let calls = b.get(..acts)?;
        let rel = ip.checked_sub(r.lo)?;
        let mut prev = 0u64;
        for _ in 0..8192 {
            if p == acts {
                return None;
            }
            let start = uleb(calls, &mut p)? as u64;
            let len = uleb(calls, &mut p)? as u64;
            let pad = uleb(calls, &mut p)? as u64;
            let action = uleb(calls, &mut p)?;
            let end = start.checked_add(len)?;
            if start < prev || r.lo.checked_add(end)? > r.hi {
                return None;
            }
            prev = end;
            if !(start..end).contains(&rel) {
                continue;
            }
            if pad == 0 {
                return (action == 0).then_some(None);
            }
            let landing = r.lo.checked_add(pad)?;
            if landing % 4 != 0 || landing >= r.hi || !self.code_at(landing) || action == 0 {
                return None;
            }
            let rec = acts.checked_add(action.checked_sub(1)? as usize)?;
            let mut a = rec;
            let id = positive_sleb(b.get(..types)?, &mut a)?;
            let entry = types.checked_sub((id as usize).checked_mul(4)?)?;
            if a >= entry || entry < acts {
                return None;
            }
            let disp = u32_(b, entry)? as i32;
            let candidate = if disp == 0 {
                0
            } else {
                let slot = ls
                    .checked_add(entry as u64)?
                    .checked_add_signed(disp as i64)?;
                if slot % 8 != 0 {
                    return None;
                }
                mem.read_u64(slot).ok()?
            };
            if !accept(candidate) {
                return None;
            }
            return Some(Some(Handler {
                landing,
                selector: id,
                action: ls.checked_add(rec as u64)?,
                lsda: ls,
            }));
        }
        None
    }
}
