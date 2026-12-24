//! Exact-signature acceleration of a guest's stable 12-byte record bubble sort.
//! The native path preserves the unsigned key ordering and equal-key order.
use wineglass_runtime::{GuestMemory, Machine};
mod texture_helpers;
mod texture_scale;

// Verified function body, inclusive index range and single direct call site.
// No guest code or assets are patched. An unknown version uses guest execution.
const SITE: u64 = 0x102192310;
const TARGET: u64 = 0x102199b14;
const BODY: [u8; 124] = [
    63, 0, 2, 107, 160, 3, 0, 84, 255, 67, 0, 209, 41, 0, 128, 82, 136, 1, 128, 82, 234, 3, 1, 170,
    75, 1, 168, 155, 109, 1, 64, 185, 74, 5, 0, 17, 76, 1, 168, 155, 142, 1, 64, 185, 191, 1, 14,
    107, 73, 1, 0, 84, 9, 0, 128, 82, 109, 9, 64, 185, 110, 1, 64, 249, 143, 1, 64, 249, 111, 1, 0,
    249, 143, 9, 64, 185, 111, 9, 0, 185, 142, 1, 0, 249, 141, 9, 0, 185, 95, 1, 2, 107, 225, 253,
    255, 84, 169, 0, 0, 55, 41, 0, 128, 82, 234, 3, 1, 170, 63, 0, 2, 107, 65, 253, 255, 84, 255,
    67, 0, 145, 192, 3, 95, 214,
];

fn sort(mem: &mut GuestMemory, base: u64, start: u32, end: u32) -> Option<()> {
    if start == end {
        return Some(());
    }
    let count = u64::from(end.checked_sub(start)?) + 1;
    if count > 1_000_000 {
        return None;
    }
    let start = base.checked_add(u64::from(start) * 12)?;
    let len = count * 12;
    if !mem.is_mapped(start, len) {
        return None;
    }
    let bytes = mem.read_bytes(start, len as usize).ok()?;
    let mut records: Vec<[u8; 12]> = bytes
        .chunks_exact(12)
        .map(|r| r.try_into().unwrap())
        .collect();
    records.sort_by_key(|r| u32::from_le_bytes(r[..4].try_into().unwrap()));
    let mut sorted = Vec::with_capacity(len as usize);
    for r in records {
        sorted.extend_from_slice(&r);
    }
    mem.write_bytes(start, &sorted).ok()
}
// Reverse complete channel groups within each pixel. Preserve group byte order
// and the incomplete tail; ambiguous overlapping regions use guest execution.
fn swap_pixel_groups(
    mem: &mut GuestMemory,
    dst: u64,
    src: u64,
    len: u32,
    format: u16,
) -> Option<()> {
    let n = len as usize;
    if n > 64 * 1024 * 1024 {
        return None;
    }
    let high = format >> 8;
    if high < 16 && dst == src {
        return Some(());
    }
    let channel = usize::from((format >> 9) & 7) + 1;
    let groups = usize::from((format >> 12) & 15) + 1;
    let pixel = channel * groups;
    let count = if high < 16 { n } else { n / pixel * pixel };
    if count == 0 {
        return Some(());
    }
    let src_end = src.checked_add(count as u64)?;
    let dst_end = dst.checked_add(count as u64)?;
    if dst != src && dst < src_end && src < dst_end {
        return None;
    }
    if !mem.is_mapped(src, count as u64) || !mem.is_mapped(dst, count as u64) {
        return None;
    }
    let mut bytes = mem.read_bytes(src, count).ok()?;
    if high >= 16 {
        for p in bytes.chunks_exact_mut(pixel) {
            for i in 0..groups / 2 {
                for j in 0..channel {
                    p.swap(i * channel + j, (groups - 1 - i) * channel + j);
                }
            }
        }
    }
    mem.write_bytes(dst, &bytes).ok()
}

// The game's UI identifier comparison first tests reference identity, then
// compares string lengths, cached hashes and case-folded ASCII bytes. Do not
// skip the guest hash computation (a mutable cached field) on uncached inputs.
fn ui_id_equals(mem: &GuestMemory, id: u64, other: u64) -> Option<bool> {
    let pointer = mem.read_u64(id).ok()?;
    let left = if pointer == 0 { 0x1035363d8 } else { pointer };
    if left == other {
        return Some(true);
    }
    let len_r = mem.read_u32(other).ok()?;
    if len_r == 0 || len_r > 4097 {
        return None;
    }
    let hash_r = mem.read_u32(other.checked_add(0x20)?).ok()?;
    if hash_r == 0 && len_r != 1 {
        return None;
    }
    let len_l = mem.read_u32(left).ok()?;
    if len_l == 0 || len_l > 4097 {
        return None;
    }
    if len_l != len_r {
        return Some(false);
    }
    let hash_l = mem.read_u32(left.checked_add(0x20)?).ok()?;
    if hash_l == 0 && len_l != 1 {
        return None;
    }
    if hash_l != hash_r {
        return Some(false);
    }
    let n = (len_l - 1) as usize;
    if n == 0 {
        return Some(true);
    }
    let ptr = |s: u64, len: u32| -> Option<u64> {
        let p = s.checked_add(8)?;
        if len < 25 {
            Some(p)
        } else {
            mem.read_u64(p).ok()
        }
    };
    let a = ptr(left, len_l)?;
    let b = ptr(other, len_r)?;
    if let (Some(a), Some(b)) = (mem.page_slice(a, n), mem.page_slice(b, n)) {
        return Some(a.eq_ignore_ascii_case(b));
    }
    Some(
        mem.read_bytes(a, n)
            .ok()?
            .eq_ignore_ascii_case(&mem.read_bytes(b, n).ok()?),
    )
}

// These routines are separate from the case-insensitive comparison above.
// AsciiString compares unsigned lengths (including a trailing NUL), then its
// cached unsigned hash, then the actual bytes. Uncached hashes must execute
// guest code because Hash() computes and writes the cache.
fn ascii_value(mem: &GuestMemory, id: u64) -> Option<u64> {
    let value = mem.read_u64(id).ok()?;
    Some(if value == 0 { 0x1035363d8 } else { value })
}

fn ascii_len(mem: &GuestMemory, obj: u64) -> Option<u32> {
    let n = mem.read_u32(obj).ok()?;
    (n > 0 && n <= 4097).then_some(n)
}

fn ascii_hash(mem: &GuestMemory, obj: u64, len: u32) -> Option<u32> {
    let hash = mem.read_u32(obj.checked_add(0x20)?).ok()?;
    (hash != 0 || len == 1).then_some(hash)
}

fn ascii_pointer(mem: &GuestMemory, obj: u64, len: u32) -> Option<u64> {
    let p = obj.checked_add(8)?;
    if len < 25 {
        Some(p)
    } else {
        mem.read_u64(p).ok()
    }
}

// Match the emulator's memcmp stub exactly, including the first differing
// unsigned-byte difference. On a fault, fall back so errno is not lost.
fn byte_difference(mem: &GuestMemory, a: u64, b: u64, n: usize) -> Option<i32> {
    if n == 0 {
        return Some(0);
    }
    fn diff(a: &[u8], b: &[u8]) -> i32 {
        if a == b {
            return 0;
        }
        a.iter()
            .zip(b)
            .find_map(|(&x, &y)| (x != y).then_some(i32::from(x) - i32::from(y)))
            .unwrap_or(0)
    }
    if let (Some(a), Some(b)) = (mem.page_slice(a, n), mem.page_slice(b, n)) {
        return Some(diff(a, b));
    }
    Some(diff(
        &mem.read_bytes(a, n).ok()?,
        &mem.read_bytes(b, n).ok()?,
    ))
}

fn ascii_compare(mem: &GuestMemory, a: u64, b: u64) -> Option<u64> {
    let na = ascii_len(mem, a)?;
    let nb = ascii_len(mem, b)?;
    let order = |a: u32, b: u32| -> u64 {
        match a.cmp(&b) {
            std::cmp::Ordering::Less => u32::MAX as u64,
            std::cmp::Ordering::Equal => 0,
            std::cmp::Ordering::Greater => 1,
        }
    };
    if na != nb {
        return Some(order(na, nb));
    }
    let ha = ascii_hash(mem, a, na)?;
    let hb = ascii_hash(mem, b, nb)?;
    if ha != hb {
        return Some(order(ha, hb));
    }
    let p = ascii_pointer(mem, a, na)?;
    let q = ascii_pointer(mem, b, nb)?;
    // Tail call to memcmp: the runtime stub sign extends its return value.
    Some(i64::from(byte_difference(mem, p, q, (na - 1) as usize)?) as u64)
}

fn ascii_equals(mem: &GuestMemory, a: u64, b: u64, len: u64, hash: u32) -> Option<bool> {
    let n = ascii_len(mem, a)?;
    if u64::from(n - 1) != len {
        return Some(false);
    }
    if ascii_hash(mem, a, n)? != hash {
        return Some(false);
    }
    Some(byte_difference(mem, ascii_pointer(mem, a, n)?, b, len as usize)? == 0)
}

fn ascii_equals_i(mem: &GuestMemory, a: u64, b: u64, len: u64, hash: u32) -> Option<bool> {
    let n = ascii_len(mem, a)?;
    if u64::from(n - 1) != len {
        return Some(false);
    }
    if ascii_hash(mem, a, n)? != hash {
        return Some(false);
    }
    let a = ascii_pointer(mem, a, n)?;
    let len = len as usize;
    if len == 0 {
        return Some(true);
    }
    // The guest folds A..Z only, and compares all other bytes unchanged.
    if let (Some(a), Some(b)) = (mem.page_slice(a, len), mem.page_slice(b, len)) {
        return Some(a.eq_ignore_ascii_case(b));
    }
    Some(
        mem.read_bytes(a, len)
            .ok()?
            .eq_ignore_ascii_case(&mem.read_bytes(b, len).ok()?),
    )
}

// The nonzero cached hash branch never changes NZCV. The zero-length
// branch reports zero after comparing the stored length with one.
// Unknown or uncached nonempty strings must execute guest code.
fn ascii_cached_hash(mem: &GuestMemory, obj: u64) -> Option<(u32, bool)> {
    let hash = mem.read_u32(obj.checked_add(0x20)?).ok()?;
    if hash != 0 {
        Some((hash, false))
    } else if mem.read_u32(obj).ok()? == 1 {
        Some((0, true))
    } else {
        None
    }
}

fn ui_id_equals_exact(mem: &GuestMemory, id: u64, other: u64) -> Option<bool> {
    let left = ascii_value(mem, id)?;
    if left == other {
        return Some(true);
    }
    let len = ascii_len(mem, other)?;
    let ptr = ascii_pointer(mem, other, len)?;
    let hash = ascii_hash(mem, other, len)?;
    ascii_equals(mem, left, ptr, u64::from(len - 1), hash)
}

fn ui_id_less(mem: &GuestMemory, id: u64, other: u64) -> Option<bool> {
    let left = ascii_value(mem, id)?;
    if left == other {
        return Some(false);
    }
    Some((ascii_compare(mem, left, other)? as u32 as i32) < 0)
}

// This overload receives two IDString objects, unlike the AsciiString overload
// above. Its original implementation first compares object identity and raw
// pointers, then tail-branches to the AsciiString case-insensitive overload.
fn ui_id_equals_id(mem: &GuestMemory, a: u64, b: u64) -> Option<bool> {
    if a == b {
        return Some(true);
    }
    let raw_a = mem.read_u64(a).ok()?;
    let raw_b = mem.read_u64(b).ok()?;
    if raw_a == raw_b {
        return Some(true);
    }
    ui_id_equals(mem, a, if raw_b == 0 { 0x1035363d8 } else { raw_b })
}

fn cmp_flags64(cpu: &mut wineglass_runtime::CpuState, a: u64, b: u64) {
    let difference = a.wrapping_sub(b);
    cpu.n = difference >> 63 != 0;
    cpu.z = difference == 0;
    cpu.c = a >= b;
    cpu.v = ((a ^ b) & (a ^ difference)) >> 63 != 0;
}

const UNICODE_TABLE: u64 = 0x1029661b8;
const UNICODE_COUNT: usize = 0x4240;
const UNICODE_FUNCS: [(u64, usize, u32); 2] = [
    (0x10227ca44, 0x54, 0x95f9af2f), // utf8::is_lower
    (0x10227ca98, 0x38, 0xe13c81c1), // utf8::to_upper
];

#[derive(Clone, Copy)]
struct UnicodeEntry {
    codepoint: u32,
    kind: u8,
    upper: u32,
}

fn verify_functions(mem: &GuestMemory, funcs: &[(u64, usize, u32)]) -> bool {
    funcs.iter().all(|&(addr, len, crc)| {
        mem.read_bytes(addr, len)
            .is_ok_and(|bytes| crc32fast::hash(&bytes) == crc)
    })
}

fn verified_unicode_table(mem: &GuestMemory) -> Option<Vec<UnicodeEntry>> {
    if std::env::var_os("WINEGLASS_DISABLE_FAST_UNICODE_LOOKUP").is_some()
        || !verify_functions(mem, &UNICODE_FUNCS)
    {
        return None;
    }
    // The guest's own immutable __TEXT,__const table: do not substitute the
    // host Unicode library or assume ASCII-only. Every input and missing key
    // retains the exact guest version's case conversion.
    let bytes = mem.read_bytes(UNICODE_TABLE, UNICODE_COUNT * 20).ok()?;
    if crc32fast::hash(&bytes) != 0xb913da9c {
        return None;
    }
    let entries: Vec<_> = bytes
        .chunks_exact(20)
        .map(|row| UnicodeEntry {
            codepoint: u32::from_le_bytes(row[0..4].try_into().unwrap()),
            kind: row[4],
            upper: u32::from_le_bytes(row[8..12].try_into().unwrap()),
        })
        .collect();
    if !entries
        .windows(2)
        .all(|pair| pair[0].codepoint < pair[1].codepoint)
    {
        return None;
    }
    Some(entries)
}

// These two leaf functions originally do a linear scan; preserve leaf
// scratch registers and flags as well as the returned Unicode result.
fn unicode_lookup(
    entries: &[UnicodeEntry],
    upper: bool,
    cpu: &mut wineglass_runtime::CpuState,
) -> u64 {
    let c = cpu.x[0] as u32;
    let found = entries
        .binary_search_by_key(&c, |entry| entry.codepoint)
        .ok();
    let count = entries.len() as u64;
    if upper {
        if let Some(i) = found {
            let value = entries[i].upper;
            cpu.x[8] = u64::from(value);
            cpu.x[9] = count - i as u64;
            cpu.x[10] = u64::from(c);
            let sum = value.wrapping_add(1);
            cpu.n = sum >> 31 != 0;
            cpu.z = sum == 0;
            cpu.c = value == u32::MAX;
            cpu.v = value == i32::MAX as u32;
            u64::from(if value == u32::MAX { c } else { value })
        } else {
            cpu.x[8] = UNICODE_TABLE + 8 + 20 * count;
            cpu.x[9] = 0;
            cpu.x[10] = entries.last().map_or(0, |entry| u64::from(entry.codepoint));
            cmp_flags64(cpu, 1, 1);
            cpu.x[0]
        }
    } else {
        cpu.x[9] = count - 1;
        cpu.x[11] = count;
        let lower = found.filter(|&i| entries[i].kind == 2);
        if let Some(i) = lower {
            cpu.x[8] = 1;
            cpu.x[10] = i as u64;
            cpu.x[12] = UNICODE_TABLE + 4 + 20 * i as u64;
            cpu.x[13] = 2;
        } else {
            cpu.x[8] = 0;
            cpu.x[10] = count;
            cpu.x[12] = UNICODE_TABLE + 4 + 20 * count;
            cpu.x[13] = count;
        }
        // Both exit branches have Z=C=1, N=V=0.
        cmp_flags64(cpu, 1, 1);
        u64::from(lower.is_some())
    }
}

fn install_ascii_calls(machine: &mut Machine) {
    // Each group has independent opt-out, body/dependency CRC and exact BL
    // site count. A guest version mismatch leaves original execution intact.
    const ASCII_FUNCS: [(u64, usize, u32); 10] = [
        (0x1022a48e8, 0xa4, 0x0d0ae754), // Compare
        (0x1022a4ba8, 0x7c, 0xa20a3276), // Equals
        (0x10218faf8, 0x18, 0x1979aa97), // GetValue
        (0x1001b87b0, 0x44, 0x9a130a6a), // operator<
        (0x1001051f0, 0x7c, 0x930c56ec), // operator== (case sensitive)
        (0x1022a4c24, 0xb8, 0x26d4c2e9), // EqualsI
        (0x10218fb34, 0x20, 0xc88f318f), // ReferenceEquals
        (0x1022a498c, 0x60, 0x70bd351a), // Hash
        (0x1001b8388, 0x48, 0xe34d7621), // EqualsI(IDString)
        (0x10218fb10, 0x24, 0xec9f1cdc), // ReferenceEquals(IDString)
    ];
    let ascii_enabled = std::env::var_os("WINEGLASS_DISABLE_FAST_ASCII_STRING").is_none()
        && verify_functions(&machine.memory, &ASCII_FUNCS)
        && verify_functions(
            &machine.memory,
            &[
                (0x1022a44b8, 0x14, 0x4425ebce), // _GetPtr
                (0x1001b83d0, 0x7c, 0x85e75fb7), // EqualsI(AsciiString)
            ],
        );
    let unicode = verified_unicode_table(&machine.memory);
    let groups: [(&[(u64, usize, u32)], &[usize], bool); 3] = [
        (
            &ASCII_FUNCS,
            &[57, 433, 328, 2, 17, 128, 7, 524, 43, 89],
            ascii_enabled,
        ),
        (&UNICODE_FUNCS, &[2, 2], unicode.is_some()),
        (
            &texture_helpers::FUNCS,
            &[1044, 9, 353],
            texture_helpers::verified(&machine.memory),
        ),
    ];
    let mut func_kinds = std::collections::HashMap::new();
    let mut offset = 0;
    for &(funcs, _, enabled) in &groups {
        if enabled {
            for (i, &(addr, _, _)) in funcs.iter().enumerate() {
                func_kinds.insert(addr, offset + i);
            }
        }
        offset += funcs.len();
    }
    if func_kinds.is_empty() {
        return;
    }
    const TEXT: u64 = 0x100008000;
    const TEXT_SIZE: usize = 0x2464cc0;
    let Ok(bytes) = machine.memory.read_bytes(TEXT, TEXT_SIZE) else {
        return;
    };
    let mut targets = std::collections::HashMap::new();
    let mut counts = vec![0usize; offset];
    for (i, b) in bytes.chunks_exact(4).enumerate() {
        let w = u32::from_le_bytes(b.try_into().unwrap());
        if w >> 26 != 0x25 {
            continue;
        }
        let pc = TEXT + i as u64 * 4;
        let delta = ((w << 6) as i32 >> 4) as i64; // signed imm26 * 4
        let target = pc.wrapping_add(delta as u64);
        if let Some(&kind) = func_kinds.get(&target) {
            counts[kind] += 1;
            targets.insert(pc, (kind, w));
        }
    }
    let mut offset = 0;
    for &(funcs, expected, enabled) in &groups {
        let range = offset..offset + funcs.len();
        if enabled && &counts[range.clone()] != expected {
            targets.retain(|_, (kind, _)| !range.contains(kind));
            counts[range.clone()].fill(0);
        }
        offset += funcs.len();
    }
    if targets.is_empty() {
        return;
    }
    let sites: Vec<_> = targets.keys().copied().collect();
    machine.set_indexed_native_calls(
        sites,
        Box::new(move |pc, cpu, mem| {
            let Some(&(kind, word)) = targets.get(&pc) else {
                return false;
            };
            // Do not accelerate after guest executable text is modified.
            if mem.read_u32(pc).ok() != Some(word) {
                return false;
            }
            let result = match kind {
                0 => ascii_compare(mem, cpu.x[0], cpu.x[1]),
                1 => {
                    ascii_equals(mem, cpu.x[0], cpu.x[1], cpu.x[2], cpu.x[3] as u32).map(u64::from)
                }
                2 => {
                    // This leaf has a small exact architectural result, so keep
                    // its temporary registers and NZCV as well as x0.
                    let Ok(p) = mem.read_u64(cpu.x[0]) else {
                        return false;
                    };
                    const EMPTY: u64 = 0x1035363d8;
                    cpu.x[8] = p;
                    cpu.x[9] = EMPTY;
                    cpu.n = (p >> 63) != 0;
                    cpu.z = p == 0;
                    cpu.c = true;
                    cpu.v = false;
                    Some(if p == 0 { EMPTY } else { p })
                }
                3 => ui_id_less(mem, cpu.x[0], cpu.x[1]).map(u64::from),
                4 => ui_id_equals_exact(mem, cpu.x[0], cpu.x[1]).map(u64::from),
                5 => ascii_equals_i(mem, cpu.x[0], cpu.x[1], cpu.x[2], cpu.x[3] as u32)
                    .map(u64::from),
                6 => {
                    let Ok(pointer) = mem.read_u64(cpu.x[0]) else {
                        return false;
                    };
                    let selected = if pointer == 0 { 0x1035363d8 } else { pointer };
                    let other = cpu.x[1];
                    let difference = selected.wrapping_sub(other);
                    cpu.x[8] = selected;
                    cpu.x[9] = pointer;
                    cpu.n = difference >> 63 != 0;
                    cpu.z = difference == 0;
                    cpu.c = selected >= other;
                    cpu.v = ((selected ^ other) & (selected ^ difference)) >> 63 != 0;
                    Some(u64::from(cpu.z))
                }
                7 => {
                    let Some((hash, empty)) = ascii_cached_hash(mem, cpu.x[0]) else {
                        return false;
                    };
                    if empty {
                        cpu.x[8] = 1;
                        cpu.n = false;
                        cpu.z = true;
                        cpu.c = true;
                        cpu.v = false;
                    }
                    Some(u64::from(hash))
                }

                8 => ui_id_equals_id(mem, cpu.x[0], cpu.x[1]).map(u64::from),
                9 => {
                    let a = cpu.x[0];
                    let b = cpu.x[1];
                    if a == b {
                        cmp_flags64(cpu, b, a);
                    } else {
                        let Ok(raw_b) = mem.read_u64(b) else {
                            return false;
                        };
                        let Ok(raw_a) = mem.read_u64(a) else {
                            return false;
                        };
                        cpu.x[8] = raw_b;
                        cpu.x[9] = raw_a;
                        cmp_flags64(cpu, raw_b, raw_a);
                    }
                    Some(u64::from(cpu.z))
                }
                10 | 11 => unicode
                    .as_ref()
                    .map(|entries| unicode_lookup(entries, kind == 11, cpu)),
                12..=14 => return texture_helpers::run(kind - 12, cpu, mem),
                _ => None,
            };
            if let Some(result) = result {
                cpu.x[0] = result;
                cpu.pc = cpu.x[30];
                true
            } else {
                false
            }
        }),
    );
    eprintln!("[wineglass:runtime] enabled verified indexed native paths: {counts:?}");
}

pub fn install(machine: &mut Machine) {
    if std::env::var_os("WINEGLASS_DISABLE_FAST_RECORD_SORT").is_some()
        || machine.native_calls.is_some()
        || !machine
            .memory
            .read_bytes(TARGET, BODY.len())
            .is_ok_and(|b| b == BODY)
        || machine.memory.read_u32(SITE).ok() != Some(0x94001e01)
    {
        return;
    }
    install_ascii_calls(machine);
    const LOAD_SITE: u64 = 0x10009eb58;
    let trace_loading = std::env::var_os("WINEGLASS_JETPACK_LOADING_TRACE").as_deref()
        == Some(std::ffi::OsStr::new("1"))
        && machine.memory.read_u32(LOAD_SITE).ok() == Some(0x940b161f);
    let mut sites = vec![SITE];
    let fast_texture_scale = texture_scale::enabled(machine);
    if fast_texture_scale {
        sites.push(texture_scale::SITE);
    }
    const SWAP_SITES: [(u64, u32); 4] = [
        (0x102275bd0, 0x97fffdc5),
        (0x102275c58, 0x97fffda3),
        (0x102285c38, 0x97ffbdab),
        (0x102285ccc, 0x97ffbd86),
    ];
    let fast_swap = std::env::var_os("WINEGLASS_DISABLE_FAST_PIXEL_SWAP").is_none()
        && machine
            .memory
            .read_bytes(0x1022752e4, 0x1fc)
            .is_ok_and(|b| crc32fast::hash(&b) == 0xcc88026f)
        && SWAP_SITES
            .iter()
            .all(|&(p, w)| machine.memory.read_u32(p).ok() == Some(w));
    if fast_swap {
        sites.extend(SWAP_SITES.iter().map(|&(p, _)| p));
    }
    const UI_ID_SITES: [(u64, u32); 17] = [
        (0x10219579c, 0x97808b0d),
        (0x1021f207c, 0x977f18d5),
        (0x1021f21f0, 0x977f1878),
        (0x10223b27c, 0x977df455),
        (0x10223bc00, 0x977df1f4),
        (0x10223bc10, 0x977df1f0),
        (0x102242234, 0x977dd867),
        (0x10230017c, 0x977ae095),
        (0x102301538, 0x977adba6),
        (0x102302c48, 0x977ad5e2),
        (0x10230413c, 0x977ad0a5),
        (0x1023054c4, 0x977acbc3),
        (0x1023066d8, 0x977ac73e),
        (0x1023075a8, 0x977ac38a),
        (0x1023087bc, 0x977abf05),
        (0x102309614, 0x977abb6f),
        (0x10230aa28, 0x977ab66a),
    ];
    let fast_ui_id = std::env::var_os("WINEGLASS_DISABLE_FAST_UI_ID").is_none()
        && [
            (0x1001b83d0, 0x7c, 0x85e75fb7),
            (0x10218fb34, 0x20, 0xc88f318f),
            (0x10218faf8, 0x18, 0x1979aa97),
            (0x1022a44b8, 0x14, 0x4425ebce),
            (0x1022a498c, 0x60, 0x70bd351a),
            (0x1022a4c24, 0xb8, 0x26d4c2e9),
        ]
        .iter()
        .all(|&(addr, len, crc)| {
            machine
                .memory
                .read_bytes(addr, len)
                .is_ok_and(|bytes| crc32fast::hash(&bytes) == crc)
        })
        && UI_ID_SITES
            .iter()
            .all(|&(p, w)| machine.memory.read_u32(p).ok() == Some(w));
    if fast_ui_id {
        sites.extend(UI_ID_SITES.iter().map(|&(p, _)| p));
        eprintln!("[wineglass:runtime] enabled verified UI identifier comparison fast path");
    }
    if trace_loading {
        sites.push(LOAD_SITE);
    }
    // Match this guest version before observing the real asset lookup.
    const CONFIG_SITES: [(u64, u32); 8] = [
        (0x10013264c, 0x94816902), // BL File::Exists, filename in x0
        (0x1001326cc, 0x9482dbb7), // BL JSON reader parse
        (0x10000c1e4, 0x940008ba), // BL Sync(default local path)
        (0x10000e6a8, 0x9491917d), // BL stringbuf::str (filename assembly)
        (0x1000122d4, 0x949190d6), // strcmp category and script
        (0x10001238c, 0x94918244), // local default filename stringbuf
        (0x100012418, 0x97fff110), // next constructor, default should be set
        (0x1000124bc, 0x949181f8), // alternate filename stringbuf
    ];
    let trace_config = trace_loading
        && CONFIG_SITES
            .iter()
            .all(|&(p, w)| machine.memory.read_u32(p).ok() == Some(w));
    if trace_config {
        sites.extend(CONFIG_SITES.iter().map(|&(p, _)| p));
    }
    let mut config_count = 0u32;
    let mut sync_count = 0u32;
    let mut build_count = 0u32;
    let mut local_count = 0u32;
    let mut local_log = false;
    let read_string = |mem: &GuestMemory, obj: u64| -> Option<String> {
        let repr = mem.read_bytes(obj, 24).ok()?;
        let (p, n) = if repr[23] & 128 != 0 {
            (
                u64::from_le_bytes(repr[0..8].try_into().ok()?),
                u64::from_le_bytes(repr[8..16].try_into().ok()?),
            )
        } else {
            (obj, u64::from(repr[23]))
        };
        if n > 512 {
            return None;
        }
        String::from_utf8(mem.read_bytes(p, n as usize).ok()?).ok()
    };
    // Structural, read-only atlas diagnostics scoped to exact guest BL sites.
    const ATLAS_SITES: [(u64, u32); 7] = [
        (0x102273114, 0x97ffff32), // dynamic atlas lookup with name and hash
        (0x1021cb5a0, 0x97fff3f3), // VertBatchTexture::GetAtlasRec
        (0x1021cb5b0, 0x94029a11), // TextureAtlasPage::GetTexture
        (0x10215c3bc, 0x94000184), // successful source data before selecting GL format
        (0x10215c5a0, 0x94051ef6), // precache failure, source or format missing
        (0x10215c560, 0x9401e972), // successful precache swaps source data
        (0x10215c678, 0x9401e92c), // GLUpload swaps precache data to null
    ];
    let trace_atlas = std::env::var_os("WINEGLASS_JETPACK_ATLAS_TRACE").as_deref()
        == Some(std::ffi::OsStr::new("1"))
        && ATLAS_SITES
            .iter()
            .all(|&(p, w)| machine.memory.read_u32(p).ok() == Some(w));
    if trace_atlas {
        sites.extend(ATLAS_SITES.iter().map(|&(p, _)| p));
    }
    let mut seen_atlas = std::collections::BTreeSet::new();
    let mut seen_lookup = std::collections::BTreeSet::new();
    let mut seen_upload = std::collections::BTreeSet::new();
    const PLAYER_SITES: [(u64, u32); 10] = [
        (0x100198e28, 0x97fff879), // Player::DrawBarry
        (0x100197228, 0x94000034), // Player::DrawBarryEx
        (0x1001973b0, 0x94079748), // Utils::GetAtlasSize
        (0x1001974c8, 0x97f9c39c), // current clothing texture obtained
        (0x100197788, 0x9480c721), // AddQuadEx
        (0x102274d10, 0x9785f696), // pending atlas items sorted
        (0x102274d98, 0x9403385e), // pending texture weak ref CAS
        (0x102274e34, 0x97fff8ed), // add texture to dynamic page
        (0x102274e5c, 0x97fd4dc0), // set resolved request
        (0x102274e14, 0x97fd4dd2), // set existing request
    ];
    let trace_player = std::env::var_os("WINEGLASS_JETPACK_PLAYER_TRACE").as_deref()
        == Some(std::ffi::OsStr::new("1"))
        && PLAYER_SITES
            .iter()
            .all(|&(p, w)| machine.memory.read_u32(p).ok() == Some(w));
    if trace_player {
        sites.extend(PLAYER_SITES.iter().map(|&(p, _)| p));
    }
    let mut player_count = [0u32; 10];
    let mut last = None;
    machine.native_calls = Some((
        sites,
        Box::new(move |pc, cpu, mem| {
            if fast_ui_id && UI_ID_SITES.iter().any(|&(p, _)| p == pc) {
                if let Some(equal) = ui_id_equals(mem, cpu.x[0], cpu.x[1]) {
                    cpu.x[0] = u64::from(equal);
                    cpu.pc = cpu.x[30];
                    return true;
                }
                return false;
            }
            if fast_swap && SWAP_SITES.iter().any(|&(p, _)| p == pc) {
                if swap_pixel_groups(mem, cpu.x[0], cpu.x[1], cpu.x[2] as u32, cpu.x[3] as u16)
                    .is_some()
                {
                    cpu.pc = cpu.x[30];
                    return true;
                }
                return false;
            }
            if trace_player {
                if let Some(i) = PLAYER_SITES.iter().position(|&(p, _)| p == pc) {
                    player_count[i] += 1;
                    if player_count[i] <= 8 || player_count[i] % 120 == 0 {
                        let rd = |p: u64| mem.read_u64(p).unwrap_or(0);
                        let f = |p: u64| f32::from_bits(mem.read_u32(p).unwrap_or(0));
                        match i {
                            0=>eprintln!("[player-trace] DrawBarry count={} obj={:#x} loc=({}, {})",player_count[i],cpu.x[0],f(cpu.x[1]),f(cpu.x[1]+4)),
                            1=>eprintln!("[player-trace] DrawBarryEx count={} loc=({}, {}) clothing={:#x} entries={:x?}",player_count[i],f(cpu.x[0]),f(cpu.x[0]+4),cpu.x[5],(0..5).map(|j|rd(cpu.x[5]+j*8)).collect::<Vec<_>>()),
                            2=>eprintln!("[player-trace] AtlasSize count={} container={:#x} data={:#x}",player_count[i],cpu.x[0],rd(cpu.x[0])),
                            3=>{
                                let item=rd(cpu.x[20]+cpu.x[22]*8);
                                let container=rd(item+0xd0);
                                let vt=rd(container);
                                let request=rd(container+0x30);
                                eprintln!("[player-trace] ClothingTexture count={} clothing={:#x} index={} texture={:#x} item={item:#x} container={container:#x} vt={vt:#x} fn={:#x} direct={:#x} record={:#x} request={request:#x} atlas={:#x} request-record={:#x}",player_count[i],cpu.x[20],cpu.x[22],cpu.x[19],rd(vt+0x10),rd(container+0x20),rd(container+0x28),rd(request+8),rd(request+0x48));
                            },
                            4=>eprintln!("[player-trace] AddQuadEx count={} pos=({}, {}, {}) size=({}, {}) tex={:#x} color={:x?}",player_count[i],f(cpu.x[1]),f(cpu.x[1]+4),f(cpu.x[1]+8),f(cpu.x[2]),f(cpu.x[2]+4),cpu.x[3],mem.read_u32(cpu.x[4])),
                            5=>eprintln!("[player-trace] AtlasPending count={} loader={:#x} atlas={:#x} items={}",player_count[i],cpu.x[21],cpu.x[19],cpu.x[2]),
                            6=>eprintln!("[player-trace] AtlasCAS count={} node={:#x} weak={:#x} refcount={} item={:#x}",player_count[i],cpu.x[23],rd(cpu.x[23]+0x40),cpu.x[2],rd(cpu.x[23]+0x38)),
                            7=>eprintln!("[player-trace] AtlasAdd count={} atlas={:#x} width={} height={} key={:x?} node={:#x} locked={:#x}",player_count[i],cpu.x[0],cpu.x[2],cpu.x[3],mem.read_u32(cpu.x[4]),cpu.x[23],rd(cpu.sp+0x28)),
                            8|9=>eprintln!("[player-trace] AtlasSet count={} texture={:#x} request={:#x} rec={:#x}",player_count[i],cpu.x[0],rd(cpu.x[1]),rd(rd(cpu.x[1])+0x48)),
                            _=>{},
                        }
                    }
                    return false;
                }
            }
            if trace_atlas && ATLAS_SITES.iter().any(|&(p, _)| p == pc) {
                let ptr = |p: u64, off: u64| mem.read_u64(p.wrapping_add(off)).unwrap_or(0);
                let ascii = |p: u64| -> Option<String> {
                    let len = mem.read_u32(p).ok()? as usize;
                    if len == 0 || len > 512 {
                        return None;
                    }
                    let data = if len < 25 { p + 8 } else { ptr(p, 8) };
                    let bytes = mem.read_bytes(data, len).ok()?;
                    let name = String::from_utf8_lossy(&bytes)
                        .trim_end_matches('\0')
                        .to_string();
                    name.bytes()
                        .all(|c| c.is_ascii_graphic() || c == b' ')
                        .then_some(name)
                };
                if matches!(pc, 0x10215c3bc | 0x10215c5a0 | 0x10215c560 | 0x10215c678) {
                    let obj = if pc == 0x10215c678 {
                        cpu.x[20]
                    } else {
                        cpu.x[19]
                    };
                    let pre = if pc == 0x10215c678 {
                        ptr(obj, 0xd0)
                    } else {
                        cpu.x[20]
                    };
                    let data = ptr(pre, 0);
                    let fmt = ptr(pre, 8);
                    let f = mem.read_bytes(data.wrapping_add(8), 12).ok();
                    let gl_format = mem.read_u32(fmt).ok();
                    let dims = mem.read_u32(obj.wrapping_add(0x20)).unwrap_or(0);
                    if seen_upload.len() < 1000
                        && (last.is_some_and(|s| s >= 59) || pc == 0x10215c5a0)
                        && seen_upload.insert((pc, obj, data, fmt))
                    {
                        eprintln!("[jetpack-atlas-upload] site={pc:x} obj={obj:#x} src={:#x} pre={pre:#x} data={data:#x} fmt={fmt:#x} pixel={f:02x?} gl={gl_format:x?} dim={}x{}",ptr(obj,0xc8),dims&0xffff,dims>>16);
                    }
                } else if pc == 0x102273114 {
                    if last.is_some_and(|s| s >= 59) && seen_lookup.len() < 500 {
                        let key = mem.read_u32(cpu.x[1]).unwrap_or(0);
                        if let Some(name) = ascii(cpu.x[2]) {
                            if seen_lookup.insert((key, name.clone())) {
                                eprintln!("[jetpack-atlas] lookup key={key:08x} atlas={:#x} name={name:?}",cpu.x[0]);
                            }
                        }
                    }
                } else if pc == 0x1021cb5b0
                    && last.is_some_and(|s| s >= 64)
                    && seen_atlas.len() < 800
                {
                    let obj = cpu.x[20];
                    let request = ptr(obj, 0x30);
                    let rec = if request != 0 && ptr(request, 0x48) != 0 {
                        ptr(request, 0x48)
                    } else {
                        ptr(obj, 0x28)
                    };
                    let page = cpu.x[0];
                    let texture = ptr(page, 0x68);
                    let id = mem.read_u32(texture.wrapping_add(0xb4)).unwrap_or(0);
                    if seen_atlas.insert((obj, rec, page, id)) {
                        let name = (request != 0).then(|| ascii(request + 0x20)).flatten();
                        let request_key = mem.read_u32(request.wrapping_add(0x10)).unwrap_or(0);
                        let record_key = mem.read_u32(rec.wrapping_add(0x38)).unwrap_or(0);
                        eprintln!("[jetpack-atlas] bind obj={obj:#x} request_key={request_key:08x} rec_key={record_key:08x} page={page:#x} texture={texture:#x} id={id} request={name:?}");
                    }
                }
                return false;
            }
            if trace_config && CONFIG_SITES.iter().any(|&(p, _)| p == pc) {
                match pc {
                    0x10013264c => {
                        let path = mem.read_cstring(cpu.x[0], 512).unwrap_or_default();
                        config_count += 1;
                        if config_count <= 20 || path.to_ascii_lowercase().contains("mission") {
                            eprintln!("[wineglass:jetpack-config] filename={path:?}");
                        }
                    }
                    0x1001326cc if config_count <= 20 => {
                        eprintln!("[wineglass:jetpack-config] JSON file reached parser")
                    }
                    0x10000c1e4 => {
                        let path = read_string(mem, cpu.x[1]);
                        sync_count += 1;
                        if sync_count <= 20
                            || path
                                .as_ref()
                                .is_some_and(|p| p.to_ascii_lowercase().contains("mission"))
                        {
                            eprintln!("[wineglass:jetpack-config] sync local default={path:?}");
                        }
                    }
                    0x10000e6a8 => {
                        let path = read_string(mem, cpu.x[0].saturating_add(64));
                        build_count += 1;
                        if build_count <= 20
                            || path
                                .as_ref()
                                .is_some_and(|p| p.to_ascii_lowercase().contains("mission"))
                        {
                            eprintln!("[wineglass:jetpack-config] filename assembly={path:?}");
                        }
                    }
                    0x1000122d4 => {
                        let category = mem.read_cstring(cpu.x[0], 128).unwrap_or_default();
                        local_count += 1;
                        local_log = local_count <= 20 || category.contains("mission");
                        if local_log {
                            eprintln!("[wineglass:jetpack-config] local category={category:?}");
                        }
                    }
                    0x10001238c if local_log => eprintln!(
                        "[wineglass:jetpack-config] local path constructed={:?}",
                        read_string(mem, cpu.x[0].saturating_add(64))
                    ),
                    0x100012418 if local_log => eprintln!(
                        "[wineglass:jetpack-config] local path assigned={:?} temp={:?}",
                        read_string(mem, cpu.x[19].saturating_add(0x20)),
                        read_string(mem, cpu.sp.saturating_add(0x28))
                    ),
                    0x1000124bc if local_log => eprintln!(
                        "[wineglass:jetpack-config] alternate local path={:?}",
                        read_string(mem, cpu.x[0].saturating_add(64))
                    ),
                    _ => {}
                }
                return false;
            }
            if pc == LOAD_SITE {
                if let Ok(stage) = mem.read_u32(cpu.x[1]) {
                    if last != Some(stage) {
                        last = Some(stage);
                        let name = if stage < 71 {
                            mem.read_u64(0x1033bc3c8 + u64::from(stage) * 0x30 + 0x28)
                                .ok()
                                .and_then(|p| mem.read_cstring(p & 0xffff_ffff_ffff, 128).ok())
                                .filter(|s| s.bytes().all(|b| b.is_ascii_graphic() || b == b' '))
                        } else {
                            None
                        };
                        eprintln!("[wineglass:jetpack-loading] stage={stage} name={name:?}");
                    }
                }
                // Read-only observation: allow the original BL and function.
                return false;
            }

            if fast_texture_scale && pc == texture_scale::SITE {
                return texture_scale::run(cpu, mem);
            }
            if sort(mem, cpu.x[0], cpu.x[1] as u32, cpu.x[2] as u32).is_some() {
                cpu.pc = cpu.x[30];
                true
            } else {
                false
            }
        }),
    ));
    eprintln!("[wineglass:runtime] enabled verified stable record-sort acceleration");
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn id_overload_checks_raw_reference_and_casefold_tail() {
        let mut m = GuestMemory::new();
        m.map_region(0x1000, 0x1000);
        let a = 0x1000;
        let b = 0x1008;
        let x = 0x1100;
        let y = 0x1200;
        assert_eq!(ui_id_equals_id(&m, a, b), Some(true)); // raw nulls
        assert_eq!(ui_id_equals_id(&m, 0x4000, 0x4000), Some(true)); // same ID
        m.write_u64(a, x).unwrap();
        m.write_u64(b, y).unwrap();
        for (addr, chars) in [(x, b"Foo\0"), (y, b"fOO\0")] {
            m.write_u32(addr, 4).unwrap();
            m.write_bytes(addr + 8, chars).unwrap();
            m.write_u32(addr + 0x20, 42).unwrap();
        }
        assert_eq!(ui_id_equals_id(&m, a, b), Some(true));
        m.write_bytes(y + 8, b"bAr\0").unwrap();
        assert_eq!(ui_id_equals_id(&m, a, b), Some(false));
        m.write_u32(y + 0x20, 0).unwrap();
        assert_eq!(ui_id_equals_id(&m, a, b), None);
    }

    #[test]
    fn unicode_guest_table_lookup_matches_lower_upper_and_missing() {
        let entries = [
            UnicodeEntry {
                codepoint: 65,
                kind: 1,
                upper: u32::MAX,
            },
            UnicodeEntry {
                codepoint: 97,
                kind: 2,
                upper: 65,
            },
            UnicodeEntry {
                codepoint: 233,
                kind: 2,
                upper: 201,
            },
        ];
        let mut cpu = wineglass_runtime::CpuState::default();
        cpu.x[0] = 233;
        assert_eq!(unicode_lookup(&entries, false, &mut cpu), 1);
        assert!(cpu.z && cpu.c && !cpu.n && !cpu.v);
        assert_eq!(cpu.x[10], 2);
        assert_eq!(unicode_lookup(&entries, true, &mut cpu), 201);
        assert_eq!(cpu.x[9], 1);
        cpu.x[0] = 65;
        assert_eq!(unicode_lookup(&entries, false, &mut cpu), 0);
        assert_eq!(unicode_lookup(&entries, true, &mut cpu), 65);
        assert!(cpu.z && cpu.c && !cpu.n && !cpu.v);
        cpu.x[0] = 0xabcd0001f600;
        assert_eq!(unicode_lookup(&entries, false, &mut cpu), 0);
        assert_eq!(unicode_lookup(&entries, true, &mut cpu), 0xabcd0001f600);
        assert_eq!(cpu.x[10], 233);
    }

    #[test]
    fn ascii_casefold_and_cached_hash_match_guest_rules() {
        let mut m = GuestMemory::new();
        m.map_region(0x1000, 0x1000);
        let a = 0x1100;
        let b = 0x1200;
        m.write_u32(a, 4).unwrap();
        m.write_bytes(a + 8, &[b'A', b'z', 0xc0, 0]).unwrap();
        m.write_u32(a + 0x20, 42).unwrap();
        m.write_bytes(b, &[b'a', b'Z', 0xc0]).unwrap();
        assert_eq!(ascii_equals_i(&m, a, b, 3, 42), Some(true));
        assert_eq!(ascii_equals(&m, a, b, 3, 42), Some(false));
        assert_eq!(ascii_cached_hash(&m, a), Some((42, false)));
        m.write_bytes(b + 2, &[0xe0]).unwrap();
        assert_eq!(ascii_equals_i(&m, a, b, 3, 42), Some(false));
        assert_eq!(ascii_equals_i(&m, a, b, 3, 0), Some(false));
        m.write_u32(a + 0x20, 0).unwrap();
        assert_eq!(ascii_cached_hash(&m, a), None);
        assert_eq!(ascii_equals_i(&m, a, b, 3, 0), None);
        m.write_u32(a, 1).unwrap();
        assert_eq!(ascii_cached_hash(&m, a), Some((0, true)));
        assert_eq!(ascii_equals_i(&m, a, 0, 0, 0), Some(true));
    }

    #[test]
    fn ascii_fast_paths_keep_length_hash_byte_order_and_uncached_fallback() {
        let mut m = GuestMemory::new();
        m.map_region(0x1000, 0x3000);
        let a = 0x1100;
        let b = 0x1200;
        let id = 0x1000;
        m.write_u64(id, a).unwrap();
        for (addr, chars) in [(a, b"abc\0"), (b, b"Abc\0")] {
            m.write_u32(addr, 4).unwrap();
            m.write_bytes(addr + 8, chars).unwrap();
            m.write_u32(addr + 0x20, 42).unwrap();
        }
        assert_eq!(ascii_compare(&m, a, b), Some(32));
        assert_eq!(ascii_compare(&m, b, a), Some((-32i64) as u64));
        assert_eq!(ascii_equals(&m, a, b + 8, 3, 42), Some(false));
        assert_eq!(ui_id_equals_exact(&m, id, a), Some(true));
        assert_eq!(ui_id_equals_exact(&m, id, b), Some(false));
        assert_eq!(ui_id_less(&m, id, b), Some(false));
        m.write_u32(b + 0x20, 99).unwrap();
        assert_eq!(ascii_compare(&m, a, b), Some(u32::MAX as u64));
        assert_eq!(ui_id_less(&m, id, b), Some(true));
        m.write_u32(a + 0x20, 0).unwrap();
        assert_eq!(ascii_compare(&m, a, b), None);
        assert_eq!(ascii_equals(&m, a, b + 8, 3, 42), None);
        m.write_u32(b, 5).unwrap();
        assert_eq!(ascii_compare(&m, a, b), Some(u32::MAX as u64));
        assert_eq!(ascii_equals(&m, a, b + 8, 4, 42), Some(false));
        m.write_u64(id, 0).unwrap();
        assert_eq!(ascii_value(&m, id), Some(0x1035363d8));
    }

    #[test]
    fn ascii_fast_paths_support_heap_strings_and_cross_page_comparison() {
        let mut m = GuestMemory::new();
        m.map_region(0x1000, 0x4000);
        let a = 0x1100;
        let b = 0x1200;
        let mut chars = [b'x'; 30];
        chars[29] = 0;
        for (obj, data) in [(a, 0x1ff0), (b, 0x2ff0)] {
            m.write_u32(obj, 30).unwrap();
            m.write_u64(obj + 8, data).unwrap();
            m.write_u32(obj + 0x20, 1).unwrap();
            m.write_bytes(data, &chars).unwrap();
        }
        assert_eq!(ascii_compare(&m, a, b), Some(0));
        assert_eq!(ascii_equals(&m, a, 0x2ff0, 29, 1), Some(true));
        m.write_bytes(0x3000, b"\xff").unwrap();
        assert_eq!(ascii_compare(&m, a, b), Some((-135i64) as u64));
        assert_eq!(ascii_equals(&m, a, 0x2ff0, 29, 1), Some(false));
        m.write_u64(b + 8, 0x5ff0).unwrap();
        assert_eq!(ascii_compare(&m, a, b), None);
    }

    #[test]
    fn cached_ui_equality_preserves_case_and_falls_back_on_uncached_hashes() {
        let mut m = GuestMemory::new();
        m.map_region(0x1000, 4096);
        m.write_u64(0x1000, 0x1100).unwrap();
        for (addr, bytes) in [(0x1100, b"Score\0"), (0x1200, b"sCORE\0")] {
            m.write_u32(addr, 6).unwrap();
            m.write_bytes(addr + 8, bytes).unwrap();
            m.write_u32(addr + 0x20, 123).unwrap();
        }
        assert_eq!(ui_id_equals(&m, 0x1000, 0x1100), Some(true));
        assert_eq!(ui_id_equals(&m, 0x1000, 0x1200), Some(true));
        m.write_bytes(0x1208, b"sCXR").unwrap();
        assert_eq!(ui_id_equals(&m, 0x1000, 0x1200), Some(false));
        m.write_u32(0x1220, 0).unwrap();
        assert_eq!(ui_id_equals(&m, 0x1000, 0x1200), None);
        m.write_u32(0x1220, 124).unwrap();
        assert_eq!(ui_id_equals(&m, 0x1000, 0x1200), Some(false));
    }
    #[test]
    fn channel_swap_preserves_group_bytes_and_incomplete_tail() {
        let mut m = GuestMemory::new();
        m.map_region(0x1000, 4096);
        m.write_bytes(0x1000, &[1, 2, 3, 4, 5, 6, 7, 8, 9]).unwrap();
        m.write_bytes(0x1100, &[99; 9]).unwrap();
        // Two groups, each 2 bytes: 0x1200. Two pixels + one tail byte.
        assert_eq!(
            swap_pixel_groups(&mut m, 0x1100, 0x1000, 9, 0x1200),
            Some(())
        );
        assert_eq!(
            m.read_bytes(0x1100, 9).unwrap(),
            [3, 4, 1, 2, 7, 8, 5, 6, 99]
        );
        assert_eq!(
            swap_pixel_groups(&mut m, 0x1000, 0x1000, 9, 0x1200),
            Some(())
        );
        assert_eq!(
            m.read_bytes(0x1000, 9).unwrap(),
            [3, 4, 1, 2, 7, 8, 5, 6, 9]
        );
        assert_eq!(swap_pixel_groups(&mut m, 0x1001, 0x1000, 9, 0x1200), None);
        assert_eq!(
            swap_pixel_groups(&mut m, 0x1100, 0x1000, 9, 0x0200),
            Some(())
        );
        assert_eq!(
            m.read_bytes(0x1100, 9).unwrap(),
            [3, 4, 1, 2, 7, 8, 5, 6, 9]
        );
    }
    #[test]
    fn stable_unsigned_sort_only_selected_records() {
        let mut mem = GuestMemory::new();
        mem.map_region(0x1000, 4096);
        for (i, key) in [99u32, 7, u32::MAX, 0, 7, 88].into_iter().enumerate() {
            let a = 0x1000 + i as u64 * 12;
            mem.write_u32(a, key).unwrap();
            mem.write_u64(a + 4, i as u64).unwrap();
        }
        assert!(sort(&mut mem, 0x1000, 1, 4).is_some());
        let keys: Vec<_> = (0..6)
            .map(|i| mem.read_u32(0x1000 + i * 12).unwrap())
            .collect();
        let tags: Vec<_> = (0..6)
            .map(|i| mem.read_u64(0x1004 + i * 12).unwrap())
            .collect();
        assert_eq!(keys, [99, 0, 7, 7, u32::MAX, 88]);
        assert_eq!(tags, [0, 3, 1, 4, 2, 5]);
        assert!(sort(&mut mem, 0x1000, 4, 1).is_none());
    }
}
