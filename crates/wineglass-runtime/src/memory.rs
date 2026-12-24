mod code_cache;
#[cfg(test)]
mod mapping_perf;
mod page_index;
mod whole_page_coverage;

#[cfg(test)]
pub(crate) const CODE_ALIAS_STRIDE: u64 = code_cache::SETS as u64 * PAGE_SIZE;

use std::collections::HashMap;
use std::fmt;

pub const PAGE_SIZE: u64 = 4096;
// Below the measured lookup crossover a short linear scan needs no index.
const REGION_INDEX_FROM: usize = 16;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MemoryError {
    Unmapped { addr: u64, len: u64 },
    Overflow { addr: u64 },
}
impl fmt::Display for MemoryError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unmapped { addr, len } => write!(
                f,
                "unmapped guest memory read/write at 0x{addr:x} len {len}"
            ),
            Self::Overflow { addr } => write!(f, "guest address overflow at 0x{addr:x}"),
        }
    }
}
impl std::error::Error for MemoryError {}
pub type MemResult<T> = Result<T, MemoryError>;

/// Sparse, bounds-checked guest memory. Pages are allocated on demand;
/// accessing an address outside any mapped region is an error, never UB.
#[derive(Debug, Default)]
pub struct GuestMemory {
    pub(crate) reservation: Option<(u64, usize)>,
    pub(crate) fast_string_paths: bool,
    code: code_cache::CodeCache,
    #[cfg(test)]
    code_cache_fills: u64,
    pages: page_index::PageIndex,
    whole_pages: whole_page_coverage::WholePageCoverage,
    largest: [(u64, u64); 2],
    mapped: Vec<(u64, u64)>, // [start, end)
    // Sorted (start, max end through this start); does not merge or own mappings.
    coverage_prefix: Vec<(u64, u64)>,
    scratch: HashMap<u64, u64>,
}

impl GuestMemory {
    pub fn new() -> Self {
        Self {
            fast_string_paths: std::env::var_os("WINEGLASS_FAST_STRING_PATHS").as_deref()
                == Some(std::ffi::OsStr::new("1")),
            ..Self::default()
        }
    }
    #[cfg(test)]
    pub(crate) fn code_cache_fill_count(&self) -> u64 {
        self.code_cache_fills
    }

    pub fn map_region(&mut self, start: u64, size: u64) {
        if size == 0 {
            return;
        }
        let end = start.saturating_add(size);
        self.mapped.push((start, end));
        self.whole_pages.admit_region(start, end);
        self.mapped.sort();
        self.refresh_large_ranges();
    }

    fn refresh_large_ranges(&mut self) {
        // map_region and every scratch release/split pass through here. A split
        // may insert a survivor beside overlapping ordinary mappings; never
        // assume the ownership list's current order when constructing this view.
        self.coverage_prefix.clear();
        if self.mapped.len() >= REGION_INDEX_FROM {
            self.coverage_prefix.extend_from_slice(&self.mapped);
            if !self.coverage_prefix.is_sorted_by_key(|r| r.0) {
                self.coverage_prefix.sort_unstable_by_key(|r| r.0);
            }
            let mut max_end = 0;
            for (_, high) in &mut self.coverage_prefix {
                max_end = max_end.max(*high);
                *high = max_end;
            }
        }
        self.largest = [(0, 0); 2];
        for &(lo, hi) in &self.mapped {
            if hi - lo > self.largest[1].1 - self.largest[1].0 {
                self.largest[1] = (lo, hi);
                if hi - lo > self.largest[0].1 - self.largest[0].0 {
                    self.largest.swap(0, 1);
                }
            }
        }
    }
    /// Allocate sparse, temporary guest storage disjoint from ordinary mappings.
    pub fn allocate_scratch(&mut self, len: u64) -> Option<u64> {
        const START: u64 = 0x6000_0000;
        const END: u64 = 0x7000_0000;
        let round = |value: u64| {
            value
                .checked_add(PAGE_SIZE - 1)
                .map(|v| v & !(PAGE_SIZE - 1))
        };
        let size = round(len.max(1))?;
        let mut start = START;
        for &(lo, hi) in &self.mapped {
            if hi <= start {
                continue;
            }
            if start.checked_add(size)? <= lo {
                break;
            }
            start = round(hi)?;
        }
        let end = start.checked_add(size)?;
        if end > END {
            return None;
        }
        self.map_region(start, size);
        self.scratch.insert(start, end);
        Some(start)
    }

    pub(crate) fn is_scratch_base(&self, base: u64) -> bool {
        self.scratch.contains_key(&base)
    }

    pub(crate) fn scratch_end(&self, base: u64) -> Option<u64> {
        self.scratch.get(&base).copied()
    }

    pub(crate) fn scratch_reserved_bytes(&self) -> u64 {
        self.scratch.iter().map(|(&lo, &hi)| hi - lo).sum()
    }

    /// Revoke only storage allocated by allocate_scratch.
    pub fn release_scratch(&mut self, start: u64) {
        if let Some(end) = self.scratch_end(start) {
            self.release_scratch_pages(start, start, end);
        }
    }

    /// Split one owned mapping without copying or invalidating either survivor.
    /// The caller preflights ownership and page alignment for its entire range.
    pub(crate) fn release_scratch_pages(&mut self, owner: u64, start: u64, end: u64) {
        let owner_end = self
            .scratch_end(owner)
            .expect("preflighted scratch mapping");
        assert!(owner <= start && start < end && end <= owner_end);
        assert!(start % PAGE_SIZE == 0 && end % PAGE_SIZE == 0);
        let idx = self
            .mapped
            .binary_search(&(owner, owner_end))
            .expect("live scratch region");
        self.scratch.remove(&owner);
        self.mapped.remove(idx);
        if end < owner_end {
            self.mapped.insert(idx, (end, owner_end));
            self.scratch.insert(end, owner_end);
        }
        if owner < start {
            self.mapped.insert(idx, (owner, start));
            self.scratch.insert(owner, start);
        }
        self.whole_pages.revoke_pages(start, end);
        self.refresh_large_ranges();
        for page in (start..end).step_by(PAGE_SIZE as usize) {
            self.pages.remove(&page);
            self.code.invalidate(page / PAGE_SIZE);
        }
        if self
            .reservation
            .is_some_and(|(a, n)| a < end && a.saturating_add(n as u64) > start)
        {
            self.reservation = None;
        }
    }

    #[inline]
    pub fn is_mapped(&self, addr: u64, len: u64) -> bool {
        let end = match addr.checked_add(len) {
            Some(e) => e,
            None => return false,
        };
        if len != 0 && self.largest.iter().any(|&(s, e)| addr >= s && end <= e) {
            return true;
        }
        if self.whole_pages.proves(addr, len) {
            return true;
        }
        if !self.coverage_prefix.is_empty() {
            // Exactly one original interval must contain both ends. Earlier
            // intervals may nest the interval with the last eligible start.
            let n = self.coverage_prefix.partition_point(|r| r.0 <= addr);
            return n != 0 && end <= self.coverage_prefix[n - 1].1;
        }
        self.mapped.iter().any(|(s, e)| addr >= *s && end <= *e)
    }
    /// A C byte fill may cross neighboring virtual allocations. Do not merge
    /// ownership records or weaken the single-allocation checks used elsewhere.
    /// Preflight the complete span before writing, including sub-page holes.
    pub(crate) fn libc_fill(&mut self, start: u64, n: u64, pattern: &[u8; 16]) -> MemResult<usize> {
        if n == 0 {
            return Ok(0);
        }
        let invalid = || MemoryError::Unmapped {
            addr: start,
            len: n,
        };
        let end = start
            .checked_add(n)
            .ok_or(MemoryError::Overflow { addr: start })?;
        let mut spans = Vec::new();
        if !self.is_mapped(start, n) {
            let mut covered = start;
            for &(lo, hi) in &self.mapped {
                if lo > covered {
                    break;
                }
                if hi > covered {
                    let next = hi.min(end);
                    spans.push((covered, next));
                    covered = next;
                    if covered == end {
                        break;
                    }
                }
            }
            if covered != end {
                return Err(invalid());
            }
        }
        let one = [(start, end)];
        let spans = if spans.is_empty() {
            &one[..]
        } else {
            &spans[..]
        };
        // Preserve the phase relative to the original destination even when
        // a mapping ends halfway through the 16-byte pattern.
        let mut block = [0u8; 4096 + 16];
        if *pattern != [0; 16] {
            if pattern.iter().all(|&b| b == pattern[0]) {
                block.fill(pattern[0])
            } else {
                for row in block.chunks_exact_mut(16) {
                    row.copy_from_slice(pattern)
                }
            }
        }
        for &(mut p, hi) in spans {
            while p < hi {
                let count = (hi - p).min(4096) as usize;
                let phase = ((p - start) & 15) as usize;
                // Each chunk lies within one owner; retains normal code
                // invalidation and exclusive-monitor semantics.
                self.write_bytes(p, &block[phase..phase + count])?;
                p += count as u64;
            }
        }
        Ok(spans.len())
    }
    fn page_mut(&mut self, addr: u64) -> &mut Box<[u8; 4096]> {
        self.pages.get_or_alloc(addr & !(PAGE_SIZE - 1))
    }
    pub fn write_bytes(&mut self, mut addr: u64, mut data: &[u8]) -> MemResult<()> {
        if !data.is_empty() && !self.is_mapped(addr, data.len() as u64) {
            return Err(MemoryError::Unmapped {
                addr,
                len: data.len() as u64,
            });
        }
        if let Some((base, len)) = self.reservation {
            if addr < base + len as u64 && base < addr + data.len() as u64 {
                self.reservation = None;
            }
        }
        while !data.is_empty() {
            self.code.invalidate(addr / PAGE_SIZE);
            let page = addr & !(PAGE_SIZE - 1);
            let off = (addr - page) as usize;
            let n = (4096 - off).min(data.len());
            let p = self.page_mut(addr);
            p[off..off + n].copy_from_slice(&data[..n]);
            addr += n as u64;
            data = &data[n..];
        }
        Ok(())
    }
    /// Copy like the libc memmove bridge: snapshot overlapping source and
    /// destination, and preserve its no-op behavior on an invalid source.
    pub(crate) fn move_bytes(&mut self, dst: u64, src: u64, len: usize) -> MemResult<()> {
        const SMALL: usize = 256;
        if len <= SMALL {
            if len == 0 || !self.is_mapped(src, len as u64) {
                return self.write_bytes(dst, &[]);
            }
            let mut snapshot = [0; SMALL];
            let mut at = src;
            let mut rest = &mut snapshot[..len];
            while !rest.is_empty() {
                let base = at & !(PAGE_SIZE - 1);
                let off = (at - base) as usize;
                let n = (PAGE_SIZE as usize - off).min(rest.len());
                if let Some(page) = self.pages.get(&base) {
                    rest[..n].copy_from_slice(&page[off..off + n]);
                }
                at += n as u64;
                rest = &mut rest[n..];
            }
            return self.write_bytes(dst, &snapshot[..len]);
        }
        let snapshot = self.read_bytes(src, len).unwrap_or_default();
        self.write_bytes(dst, &snapshot)
    }

    /// Borrow a mapped attribute directly when it fits in one guest page.
    pub fn page_slice(&self, addr: u64, len: usize) -> Option<&[u8]> {
        let base = addr & !(PAGE_SIZE - 1);
        let offset = (addr - base) as usize;
        if !self.is_mapped(addr, len as u64) {
            return None;
        }
        self.pages.get(&base)?.get(offset..offset.checked_add(len)?)
    }

    pub fn read_bytes(&self, addr: u64, len: usize) -> MemResult<Vec<u8>> {
        if len > 0 && !self.is_mapped(addr, len as u64) {
            return Err(MemoryError::Unmapped {
                addr,
                len: len as u64,
            });
        }
        let mut out = Vec::with_capacity(len);
        let mut cur = addr;
        let mut remain = len;
        while remain > 0 {
            let page = cur & !(PAGE_SIZE - 1);
            let off = (cur - page) as usize;
            let n = (4096 - off).min(remain);
            match self.pages.get(&page) {
                Some(p) => out.extend_from_slice(&p[off..off + n]),
                None => out.extend(std::iter::repeat(0u8).take(n)),
            }
            cur += n as u64;
            remain -= n;
        }
        Ok(out)
    }

    /// Compare mapped guest ranges directly, with implicit zero-filled pages.
    pub(crate) fn compare_bytes(&self, left: u64, right: u64, len: u64) -> MemResult<i32> {
        if len == 0 {
            return Ok(0);
        }
        for addr in [left, right] {
            if !self.is_mapped(addr, len) {
                return Err(MemoryError::Unmapped { addr, len });
            }
        }
        if left == right {
            return Ok(0);
        }
        static ZERO: [u8; PAGE_SIZE as usize] = [0; PAGE_SIZE as usize];
        let mut index = 0;
        while index < len {
            let a = left + index;
            let b = right + index;
            let ao = a % PAGE_SIZE;
            let bo = b % PAGE_SIZE;
            let n = (len - index).min(PAGE_SIZE - ao).min(PAGE_SIZE - bo) as usize;
            let ap = self
                .pages
                .get(&(a - ao))
                .map(|p| p.as_ref())
                .unwrap_or(&ZERO);
            let bp = self
                .pages
                .get(&(b - bo))
                .map(|p| p.as_ref())
                .unwrap_or(&ZERO);
            let x = &ap[ao as usize..ao as usize + n];
            let y = &bp[bo as usize..bo as usize + n];
            if x != y {
                for (&a, &b) in x.iter().zip(y) {
                    if a != b {
                        return Ok(i32::from(a) - i32::from(b));
                    }
                }
            }
            index += n as u64;
        }
        Ok(0)
    }

    /// Search a validated guest byte range without copying it. Unallocated
    /// pages inside a mapped range read as zero, just like `read_bytes`.
    pub(crate) fn find_byte(
        &self,
        addr: u64,
        len: u64,
        from: u64,
        needle: u8,
    ) -> MemResult<Option<u64>> {
        if len != 0 && !self.is_mapped(addr, len) {
            return Err(MemoryError::Unmapped { addr, len });
        }
        let mut index = from;
        while index < len {
            let at = addr + index;
            let base = at & !(PAGE_SIZE - 1);
            let offset = at - base;
            let count = (len - index).min(PAGE_SIZE - offset);
            match self.pages.get(&base) {
                Some(page) => {
                    let bytes = &page[offset as usize..(offset + count) as usize];
                    let found = if self.fast_string_paths && bytes.len() >= 16 {
                        memchr::memchr(needle, bytes)
                    } else {
                        bytes.iter().position(|&b| b == needle)
                    };
                    if let Some(i) = found {
                        return Ok(Some(index + i as u64));
                    }
                }
                None if needle == 0 => return Ok(Some(index)),
                None => {}
            }
            index += count;
        }
        Ok(None)
    }
    #[inline(always)]
    pub fn instruction(&mut self, pc: u64) -> MemResult<u32> {
        if pc & 3 != 0 {
            return self.read_u32(pc);
        }
        let tag = pc / PAGE_SIZE;
        let index = ((pc % PAGE_SIZE) / 4) as usize;
        if let Some(word) = self.code.get(tag, index) {
            return Ok(word);
        }
        self.instruction_miss(pc, tag, index)
    }

    /// A stamp is available only for a currently resident, fully mapped
    /// instruction page populated by the regular checked code fetch.
    #[inline]
    pub(crate) fn cached_instruction_generation(&mut self, pc: u64) -> Option<u64> {
        if pc & 3 != 0 {
            return None;
        }
        self.code.recent_generation(pc / PAGE_SIZE)
    }

    // Only the aligned cache-hit path belongs in the dispatch loop.
    #[inline(never)]
    fn instruction_miss(&mut self, pc: u64, tag: u64, index: usize) -> MemResult<u32> {
        let base = tag * PAGE_SIZE;
        if !self.is_mapped(base, PAGE_SIZE) {
            return self.read_u32(pc);
        }
        let Some(page) = self.pages.get(&base) else {
            return Ok(0);
        };
        #[cfg(test)]
        {
            self.code_cache_fills += 1;
        }
        Ok(self.code.fill(tag, index, page))
    }

    /// Snapshot exactly the requested mapped bytes into caller-owned storage.
    /// Fault before touching the destination, allowing alias-safe stack copies.
    pub(crate) fn read_into(&self, mut addr: u64, mut dst: &mut [u8]) -> MemResult<()> {
        if dst.is_empty() {
            return Ok(());
        }
        if !self.is_mapped(addr, dst.len() as u64) {
            return Err(MemoryError::Unmapped {
                addr,
                len: dst.len() as u64,
            });
        }
        while !dst.is_empty() {
            let base = addr & !(PAGE_SIZE - 1);
            let off = (addr - base) as usize;
            let take = dst.len().min(PAGE_SIZE as usize - off);
            let (out, rest) = dst.split_at_mut(take);
            if let Some(page) = self.pages.get(&base) {
                out.copy_from_slice(&page[off..off + take]);
            } else {
                out.fill(0);
            }
            addr += take as u64;
            dst = rest;
        }
        Ok(())
    }

    /// A register access inside a single resident page needs no byte loop.
    /// Fall back before any mutation for reservations, faults, lazy pages
    /// and split operands, retaining the regular store's exact semantics.
    #[inline]
    pub(crate) fn try_register_access(
        &mut self,
        addr: u64,
        size: u32,
        store: bool,
        value: u64,
    ) -> Option<u64> {
        let n = 1usize << size;
        let off = addr as usize & 4095;
        if off + n > 4096
            || !self.is_mapped(addr, n as u64)
            || (store && self.reservation.is_some())
        {
            return None;
        }
        let page = self.pages.resident_mut(addr & !4095)?;
        if store {
            self.code.invalidate(addr / PAGE_SIZE);
            match size {
                0 => page[off] = value as u8,
                1 => page[off..off + 2].copy_from_slice(&(value as u16).to_le_bytes()),
                2 => page[off..off + 4].copy_from_slice(&(value as u32).to_le_bytes()),
                _ => page[off..off + 8].copy_from_slice(&value.to_le_bytes()),
            }
            Some(0)
        } else {
            Some(match size {
                0 => page[off] as u64,
                1 => u16::from_le_bytes(page[off..off + 2].try_into().unwrap()) as u64,
                2 => u32::from_le_bytes(page[off..off + 4].try_into().unwrap()) as u64,
                _ => u64::from_le_bytes(page[off..off + 8].try_into().unwrap()),
            })
        }
    }

    pub(crate) fn read_array<const N: usize>(&self, addr: u64) -> MemResult<[u8; N]> {
        let offset = addr as usize & 4095;
        if !self.is_mapped(addr, N as u64) {
            return Err(MemoryError::Unmapped {
                addr,
                len: N as u64,
            });
        }
        let mut bytes = [0; N];
        if offset + N <= 4096 {
            if let Some(page) = self.pages.get(&(addr & !4095)) {
                bytes.copy_from_slice(&page[offset..offset + N]);
            }
        } else {
            // Validate the entire operand above, then copy mapped portions
            // in order. Never allocate a host Vec for a scalar/SIMD access.
            let mut cursor = addr;
            let mut rest = bytes.as_mut_slice();
            while !rest.is_empty() {
                let offset = cursor as usize & 4095;
                let len = rest.len().min(4096 - offset);
                if let Some(page) = self.pages.get(&(cursor & !4095)) {
                    rest[..len].copy_from_slice(&page[offset..offset + len]);
                }
                rest = &mut rest[len..];
                cursor += len as u64;
            }
        }
        Ok(bytes)
    }
    pub fn read_u8(&self, addr: u64) -> MemResult<u8> {
        Ok(self.read_array::<1>(addr)?[0])
    }
    pub fn read_u32(&self, addr: u64) -> MemResult<u32> {
        Ok(u32::from_le_bytes(self.read_array(addr)?))
    }
    pub fn read_u64(&self, addr: u64) -> MemResult<u64> {
        Ok(u64::from_le_bytes(self.read_array(addr)?))
    }
    pub(crate) fn read_u128(&self, addr: u64) -> MemResult<u128> {
        Ok(u128::from_le_bytes(self.read_array(addr)?))
    }
    #[inline]
    pub(crate) fn read_scalar(&self, addr: u64, width: usize) -> MemResult<u64> {
        match width {
            1 => self.read_u8(addr).map(u64::from),
            2 => Ok(u64::from(u16::from_le_bytes(self.read_array(addr)?))),
            4 => self.read_u32(addr).map(u64::from),
            8 => self.read_u64(addr),
            _ => unreachable!("only fixed register operand widths are supported"),
        }
    }
    pub fn write_u32(&mut self, addr: u64, v: u32) -> MemResult<()> {
        self.write_bytes(addr, &v.to_le_bytes())
    }
    pub fn write_u64(&mut self, addr: u64, v: u64) -> MemResult<()> {
        self.write_bytes(addr, &v.to_le_bytes())
    }
    /// Find a raw NUL within at most count mapped guest bytes, from addr.
    /// No UTF-8 conversion, allocations or reads beyond the first NUL.
    pub(crate) fn find_nul(&self, addr: u64, count: u64) -> MemResult<Option<u64>> {
        let mut scanned = 0;
        while scanned < count {
            // Previous iterations were clipped to a checked mapping end, so
            // this addition cannot overflow even at the top guest address.
            let cur = addr + scanned;
            let off = cur % PAGE_SIZE;
            let page_limit = (PAGE_SIZE - off).min(count - scanned);
            let take = if self.is_mapped(cur, page_limit) {
                page_limit
            } else {
                // A short mapped prefix may contain the terminator. Report an
                // unmapped byte only after consuming every mapped byte before it.
                let end = self
                    .mapped
                    .iter()
                    .filter(|&&(start, end)| start <= cur && cur < end)
                    .map(|&(_, end)| end)
                    .max()
                    .ok_or(MemoryError::Unmapped { addr: cur, len: 1 })?;
                (end - cur).min(page_limit)
            };
            let Some(page) = self.pages.get(&(cur - off)) else {
                return Ok(Some(scanned)); // Mapped sparse storage reads as zero.
            };
            let bytes = &page[off as usize..(off + take) as usize];
            let found = if self.fast_string_paths && bytes.len() >= 16 {
                memchr::memchr(0, bytes)
            } else {
                bytes.iter().position(|&b| b == 0)
            };
            if let Some(n) = found {
                return Ok(Some(scanned + n as u64));
            }
            scanned += take;
        }
        Ok(None)
    }

    /// Read a NUL-terminated string, capped to avoid runaway scans.
    pub fn read_cstring(&self, addr: u64, max: usize) -> MemResult<String> {
        let mut out = Vec::new();
        let mut cur = addr;
        while out.len() < max {
            // Validate only the part we may actually inspect. Adjacent and
            // overlapping mappings are allowed, and a NUL in this span must
            // succeed even if a later byte would fault.
            let end = self
                .mapped
                .iter()
                .filter(|&&(start, end)| start <= cur && cur < end)
                .map(|&(_, end)| end)
                .max()
                .ok_or(MemoryError::Unmapped { addr: cur, len: 1 })?;
            let off = (cur % PAGE_SIZE) as usize;
            let n = (end - cur)
                .min(PAGE_SIZE - off as u64)
                .min((max - out.len()) as u64) as usize;
            let Some(page) = self.pages.get(&(cur - off as u64)) else {
                // An unallocated mapped page reads as zero.
                break;
            };
            let bytes = &page[off..off + n];
            let nul = bytes.iter().position(|&b| b == 0);
            let take = nul.unwrap_or(n);
            if out.is_empty() && (nul.is_some() || n == max) {
                return Ok(String::from_utf8_lossy(&bytes[..take]).into_owned());
            }
            out.extend_from_slice(&bytes[..take]);
            if nul.is_some() {
                break;
            }
            cur += n as u64;
        }
        Ok(String::from_utf8_lossy(&out).into_owned())
    }
}

#[test]
fn short_memmove_matches_snapshot_with_overlap_sparse_pages_and_faults() {
    let mut m = GuestMemory::new();
    m.map_region(0x1000, 0x2000);
    m.write_bytes(0x1ffc, b"abcd").unwrap();
    // Copies the original bytes before writing, even across a sparse page.
    m.move_bytes(0x1fff, 0x1ffc, 7).unwrap();
    assert_eq!(m.read_bytes(0x1fff, 7).unwrap(), b"abcd\0\0\0");
    m.move_bytes(0x1ffd, 0x1fff, 7).unwrap();
    assert_eq!(m.read_bytes(0x1ffd, 7).unwrap(), b"abcd\0\0\0");
    m.reservation = Some((0x1ffd, 7));
    m.move_bytes(0x1fff, 0x3000, 1).unwrap();
    assert_eq!(m.reservation, None, "preserve legacy empty-write behavior");
    assert_eq!(m.read_bytes(0x1ffd, 7).unwrap(), b"abcd\0\0\0");
    assert_eq!(
        m.move_bytes(0x2fff, 0x1ffd, 2),
        Err(MemoryError::Unmapped {
            addr: 0x2fff,
            len: 2
        }),
    );
    m.write_u32(0x1100, 1).unwrap();
    m.write_u32(0x1200, 2).unwrap();
    assert_eq!(m.instruction(0x1100).unwrap(), 1);
    m.move_bytes(0x1100, 0x1200, 4).unwrap();
    assert_eq!(m.instruction(0x1100).unwrap(), 2);
}

#[test]
fn code_cache_tracks_writes_and_aliases() {
    let mut m = GuestMemory::new();
    m.map_region(0x1000, 0x22000);
    m.write_u32(0x1000, 1).unwrap();
    assert_eq!(m.instruction(0x1000).unwrap(), 1);
    m.write_u32(0x1000, 2).unwrap();
    assert_eq!(m.instruction(0x1000).unwrap(), 2);
    m.write_u32(0x21000, 3).unwrap();
    assert_eq!(m.instruction(0x21000).unwrap(), 3);
    assert_eq!(m.instruction(0x1000).unwrap(), 2);
    m.write_u64(0x1ffd, 99).unwrap();
    assert_eq!(m.read_u64(0x1ffd).unwrap(), 99);
    assert!(m.instruction(0).is_err());
}

#[test]
fn raw_nul_search_preserves_boundaries_sparse_pages_and_inclusive_strlen_cap() {
    let mut m = GuestMemory::new();
    m.map_region(0x1ffe, 2);
    m.map_region(0x2000, 3);
    m.write_bytes(0x1ffe, &[0xc3, 0x9f]).unwrap();
    m.write_bytes(0x2000, &[0xff, 0, 0x41]).unwrap();
    assert_eq!(m.find_nul(0x1ffe, 3), Ok(None));
    assert_eq!(m.find_nul(0x1ffe, 16), Ok(Some(3)));
    assert_eq!(
        m.find_nul(0x2002, 16),
        Err(MemoryError::Unmapped {
            addr: 0x2003,
            len: 1
        }),
    );
    m.map_region(0x3000, 1);
    assert_eq!(m.find_nul(0x3000, u64::MAX), Ok(Some(0)));
    assert_eq!(m.find_nul(u64::MAX, 0), Ok(None));
    m.map_region(u64::MAX - 2, 4);
    m.write_bytes(u64::MAX - 2, b"xy").unwrap();
    assert_eq!(
        m.find_nul(u64::MAX - 2, 4),
        Err(MemoryError::Unmapped {
            addr: u64::MAX,
            len: 1
        }),
    );

    let start = 0x1_0000;
    m.map_region(start, 1_000_002);
    m.write_bytes(start, &vec![b'x'; 1_000_001]).unwrap();
    m.write_bytes(start + 1_000_000, b"\0").unwrap();
    assert_eq!(m.find_nul(start, 1_000_000), Ok(None));
    assert_eq!(m.find_nul(start, 1_000_001), Ok(Some(1_000_000)));
    m.write_bytes(start + 1_000_000, b"x").unwrap();
    assert_eq!(m.find_nul(start, 1_000_001), Ok(None));
}

#[test]
fn cstring_preserves_lossy_utf8_and_cap_across_adjacent_pages() {
    let mut m = GuestMemory::new();
    m.map_region(0x1000, PAGE_SIZE);
    m.map_region(0x2000, PAGE_SIZE);
    m.write_bytes(0x1ffe, &[b'a', 0xc3]).unwrap();
    m.write_bytes(0x2000, &[0xa9, 0xff, 0, b'z']).unwrap();
    assert_eq!(m.read_cstring(0x1ffe, 8).unwrap(), "aé\u{fffd}");
    assert_eq!(m.read_cstring(0x1ffe, 3).unwrap(), "aé");
    assert_eq!(m.read_cstring(0x1ffe, 2).unwrap(), "a\u{fffd}");
}

#[test]
fn cstring_stops_at_cap_or_first_unmapped_byte() {
    let mut m = GuestMemory::new();
    m.map_region(0x2000, PAGE_SIZE);
    assert_eq!(m.read_cstring(0x2000, 8).unwrap(), "");
    m.write_bytes(0x2ffe, b"xy").unwrap();
    assert_eq!(m.read_cstring(0x2ffe, 2).unwrap(), "xy");
    assert_eq!(
        m.read_cstring(0x2ffe, 3),
        Err(MemoryError::Unmapped {
            addr: 0x3000,
            len: 1
        }),
    );
    assert_eq!(m.read_cstring(u64::MAX, 0).unwrap(), "");
}

#[test]
fn cstring_handles_partial_overlaps_and_stops_before_a_hole() {
    let mut m = GuestMemory::new();
    m.map_region(0x20f0, 7);
    m.map_region(0x20f3, 5);
    m.map_region(0x20f9, 6);
    m.write_bytes(0x20f0, b"abcdEFG").unwrap();
    m.write_bytes(0x20f7, b"H").unwrap();
    assert_eq!(m.read_cstring(0x20f0, 8).unwrap(), "abcdEFGH");
    assert_eq!(
        m.read_cstring(0x20f0, 9),
        Err(MemoryError::Unmapped {
            addr: 0x20f8,
            len: 1,
        }),
    );
    m.write_bytes(0x20f7, b"\0").unwrap();
    assert_eq!(m.read_cstring(0x20f0, 1024).unwrap(), "abcdEFG");
    assert_eq!(m.read_cstring(0x20f9, 1024).unwrap(), "");
}

#[test]
fn same_set_guest_code_pages_fill_once_each_in_an_alternating_loop() {
    let a = 0x1000;
    let b = a + CODE_ALIAS_STRIDE;
    let mut m = GuestMemory::new();
    m.map_region(a, PAGE_SIZE);
    m.map_region(b, PAGE_SIZE);
    m.write_u32(a, 0x9100_0400).unwrap();
    m.write_u32(b, 0xd65f_03c0).unwrap();
    for _ in 0..8 {
        assert_eq!(m.instruction(a).unwrap(), 0x9100_0400);
        assert_eq!(m.instruction(b).unwrap(), 0xd65f_03c0);
    }
    assert_eq!(
        m.code_cache_fill_count(),
        2,
        "same-set pages should stay hot"
    );
}

#[test]
fn code_cache_cross_page_writes_do_not_evict_distinct_alias_tags() {
    let a = 0x1000;
    let b = a + CODE_ALIAS_STRIDE;
    let mut m = GuestMemory::new();
    m.map_region(a, PAGE_SIZE * 2);
    m.map_region(b, PAGE_SIZE * 2);
    m.write_u32(a + PAGE_SIZE - 4, 0x1122_3344).unwrap();
    m.write_u32(a + PAGE_SIZE, 0x4455_6677).unwrap();
    m.write_u32(b + PAGE_SIZE - 4, 0x1000_1000).unwrap();
    m.write_u32(b + PAGE_SIZE, 0x2000_2000).unwrap();
    for (pc, word) in [
        (a + PAGE_SIZE - 4, 0x1122_3344),
        (a + PAGE_SIZE, 0x4455_6677),
        (b + PAGE_SIZE - 4, 0x1000_1000),
        (b + PAGE_SIZE, 0x2000_2000),
    ] {
        assert_eq!(m.instruction(pc).unwrap(), word);
    }
    assert_eq!(m.code_cache_fill_count(), 4);
    m.write_u32(a + PAGE_SIZE - 2, 0xddcc_bbaa).unwrap();
    assert_eq!(m.instruction(b + PAGE_SIZE - 4).unwrap(), 0x1000_1000);
    assert_eq!(m.instruction(b + PAGE_SIZE).unwrap(), 0x2000_2000);
    assert_eq!(
        m.code_cache_fill_count(),
        4,
        "write only invalidates exact tags"
    );
    assert_eq!(m.instruction(a + PAGE_SIZE - 4).unwrap(), 0xbbaa_3344);
    assert_eq!(m.instruction(a + PAGE_SIZE).unwrap(), 0x4455_ddcc);
    assert_eq!(m.code_cache_fill_count(), 6);
}

#[test]
fn code_cache_release_and_reuse_does_not_restore_stale_code_or_alias() {
    let mut m = GuestMemory::new();
    let a = m.allocate_scratch(PAGE_SIZE).unwrap();
    let b = a + CODE_ALIAS_STRIDE;
    m.map_region(b, PAGE_SIZE);
    m.write_u32(a, 0x9100_0400).unwrap();
    m.write_u32(b, 0xd65f_03c0).unwrap();
    assert_eq!(m.instruction(a).unwrap(), 0x9100_0400);
    assert_eq!(m.instruction(b).unwrap(), 0xd65f_03c0);
    m.release_scratch(a);
    assert!(matches!(
        m.instruction(a),
        Err(MemoryError::Unmapped { .. })
    ));
    assert_eq!(m.instruction(b).unwrap(), 0xd65f_03c0);
    assert_eq!(m.code_cache_fill_count(), 2, "alias survives revocation");
    assert_eq!(m.allocate_scratch(PAGE_SIZE), Some(a));
    assert_eq!(
        m.instruction(a).unwrap(),
        0,
        "fresh sparse page has no old code"
    );
    m.write_u32(a, 0x5280_0540).unwrap();
    assert_eq!(m.instruction(a).unwrap(), 0x5280_0540);
    assert_eq!(m.instruction(b).unwrap(), 0xd65f_03c0);
    assert_eq!(m.code_cache_fill_count(), 3);
}

#[cfg(test)]
mod string_perf_tests {
    use super::*;
    #[test]
    fn fast_string_search_matches_scalar_at_all_fragment_boundaries() {
        let mut m = GuestMemory::new();
        // Adjacent small fragments intentionally do not authorize a single
        // read crossing them. The NUL walker may traverse them separately.
        m.map_region(0x1fe0, 0x20);
        m.map_region(0x2000, 0x37);
        m.map_region(0x2050, 0x3000);
        let a: Vec<_> = (0..32_u8).map(|i| i.wrapping_mul(7)).collect();
        let b: Vec<_> = (0..55_u8).map(|i| i.wrapping_mul(13)).collect();
        m.write_bytes(0x1fe0, &a).unwrap();
        m.write_bytes(0x2000, &b).unwrap();
        m.write_bytes(0x2050, &vec![0xb2; 6000]).unwrap();
        for at in [
            0x1fe0,
            0x1fe1,
            0x1ffa,
            0x1fff,
            0x2000,
            0x2032,
            0x2037,
            0x204f,
            0x2050,
            0x2fee,
            0x4000,
            u64::MAX - 1,
        ] {
            for n in [
                0,
                1,
                2,
                7,
                19,
                25,
                32,
                55,
                80,
                1024,
                4096,
                6000,
                8001,
                u64::MAX,
            ] {
                m.fast_string_paths = false;
                let scalar = m.find_nul(at, n);
                m.fast_string_paths = true;
                assert_eq!(m.find_nul(at, n), scalar, "NUL {at:#x} limit {n}");
                for pos in [0, 1, 17, 31, 54, 1025, 4096, u64::MAX] {
                    for byte in [0, 1, 0x4f, 0x52, 0xb2, 0xff] {
                        m.fast_string_paths = false;
                        let scalar = m.find_byte(at, n, pos, byte);
                        m.fast_string_paths = true;
                        assert_eq!(
                            m.find_byte(at, n, pos, byte),
                            scalar,
                            "byte {at:#x}/{n}/{pos}/{byte}"
                        );
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod whole_page_coverage_oracle {
    use super::*;

    fn reference(m: &GuestMemory, addr: u64, len: u64) -> bool {
        addr.checked_add(len)
            .is_some_and(|end| m.mapped.iter().any(|&(lo, hi)| addr >= lo && end <= hi))
    }
    fn check(m: &GuestMemory, addr: u64, len: u64) {
        assert_eq!(
            m.is_mapped(addr, len),
            reference(m, addr, len),
            "addr={addr:x} len={len}"
        );
    }
    fn rng(s: &mut u64) -> u64 {
        *s ^= *s << 13;
        *s ^= *s >> 7;
        *s ^= *s << 17;
        *s
    }

    #[test]
    fn exact_guest_mapping_queries_with_bitmap() {
        let mut m = GuestMemory::new();
        let mut seed = 0x18b70adcd642f08bu64;
        // Two larger owners fill the existing largest slots; many other
        // full, partial and overlapping owners exercise indexed lookups.
        m.map_region(0x1000_0000, 0x1000_0000);
        m.map_region(0x3000_0000, 0x2000_0000);
        for i in 0..768 {
            let base = 0x7000_0000 + (rng(&mut seed) % 1024) * PAGE_SIZE;
            let start = base
                + if i % 3 == 0 {
                    0
                } else {
                    rng(&mut seed) % PAGE_SIZE
                };
            let len = 1 + rng(&mut seed) % (5 * PAGE_SIZE);
            m.map_region(start, len);
        }
        for i in 0..100_000 {
            let addr = match i % 5 {
                0 => 0x7000_0000 + rng(&mut seed) % (1032 * PAGE_SIZE),
                1 => rng(&mut seed),
                2 => 0x1000_0000 + rng(&mut seed) % 0x1000_1000,
                3 => 0x3000_0000 + rng(&mut seed) % 0x2000_1000,
                _ => (8u64 << 30)
                    .wrapping_sub(0x2000)
                    .wrapping_add(rng(&mut seed) % 0x4000),
            };
            let len = match i % 10 {
                0 => 0,
                1 => 1,
                2 => 2,
                3 => 4,
                4 => 8,
                5 => 16,
                6 => 32,
                7 => 4095,
                8 => 4096,
                _ => 4097,
            };
            check(&m, addr, len);
        }
        m.map_region((8u64 << 30) - PAGE_SIZE, PAGE_SIZE);
        m.map_region(8u64 << 30, PAGE_SIZE);
        for (addr, len) in [
            ((8u64 << 30) - 8, 8),
            ((8u64 << 30) - 8, 9),
            (8u64 << 30, 8),
            (u64::MAX - 3, 8),
            (u64::MAX, 0),
            (0, 0),
        ] {
            check(&m, addr, len);
        }
    }

    #[test]
    fn scratch_revoke_overlap_sparse_and_cross_page_owner_are_exact() {
        let mut m = GuestMemory::new();
        m.map_region(0x1000_0000, 0x1000_0000);
        m.map_region(0x3000_0000, 0x2000_0000);
        let a = m.allocate_scratch(4 * PAGE_SIZE).unwrap();
        assert!(m.whole_pages.proves(a + PAGE_SIZE, 8));
        assert_eq!(m.read_u64(a + PAGE_SIZE).unwrap(), 0);
        m.write_u64(a + PAGE_SIZE, 0x1234).unwrap();
        // Another ordinary owner survives revocation. A cleared proof must
        // fall back to canonical bounds and the removed backing page's zero.
        m.map_region(a + PAGE_SIZE, PAGE_SIZE);
        m.release_scratch_pages(a, a + PAGE_SIZE, a + 2 * PAGE_SIZE);
        assert!(!m.whole_pages.proves(a + PAGE_SIZE, 8));
        assert!(m.is_mapped(a + PAGE_SIZE, 8));
        assert_eq!(m.read_u64(a + PAGE_SIZE).unwrap(), 0);
        assert!(m.whole_pages.proves(a + 2 * PAGE_SIZE, 8));
        assert!(m.whole_pages.proves(a, 8));
        for off in [
            0,
            PAGE_SIZE - 4,
            PAGE_SIZE,
            2 * PAGE_SIZE - 4,
            2 * PAGE_SIZE,
            4 * PAGE_SIZE,
        ] {
            for len in [0, 1, 4, 8, 16, PAGE_SIZE] {
                check(&m, a + off, len);
            }
        }
        // Never merge adjacent owners or partial pages.
        let b = 0x7200_0000;
        m.map_region(b, PAGE_SIZE);
        m.map_region(b + PAGE_SIZE, PAGE_SIZE);
        assert!(!m.is_mapped(b + PAGE_SIZE - 4, 8));
        assert!(m.read_u64(b + PAGE_SIZE - 4).is_err());
        let c = b + 4 * PAGE_SIZE;
        m.map_region(c, 2 * PAGE_SIZE);
        assert!(m.is_mapped(c + PAGE_SIZE - 4, 8));
        assert_eq!(m.read_u64(c + PAGE_SIZE - 4).unwrap(), 0);
        let d = b + 8 * PAGE_SIZE;
        m.map_region(d, 0x800);
        m.map_region(d + 0x800, 0x800);
        assert!(!m.whole_pages.proves(d, 1));
        assert!(!m.is_mapped(d + 0x7fc, 8));
        check(&m, d + 0x7fc, 8);
    }
}
