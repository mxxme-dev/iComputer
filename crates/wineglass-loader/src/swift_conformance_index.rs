//! Loader-certified Swift protocol conformance descriptor addresses. Swift ABI
//! Metadata.h `TargetProtocolConformanceRecord`: signed direct rel32 to the
//! descriptor. Enumerate only actual file-backed `__TEXT,__swift5_proto`
//! sections and mapped image targets, never arbitrary scratch/heap candidates.
//! Consumers still verify nominal/protocol identities and descriptor flags.
use wineglass_macho::MachO;
use wineglass_runtime::GuestMemory;

const MAX_RECORDS: u64 = 1_000_000;
fn file_backed(
    macho: &MachO,
    file_len: usize,
    addr: u64,
    size: u64,
    section_segment: Option<&str>,
) -> bool {
    let Some(end) = addr.checked_add(size) else {
        return false;
    };
    macho.segments.iter().any(|seg| {
        if seg.name == "__PAGEZERO" || section_segment.is_some_and(|s| s != seg.name) {
            return false;
        }
        let Some(fileoff) = (macho.thin_offset as u64).checked_add(seg.fileoff) else {
            return false;
        };
        let available = (file_len as u64)
            .saturating_sub(fileoff)
            .min(seg.filesize)
            .min(seg.vmsize);
        addr >= seg.vmaddr
            && seg
                .vmaddr
                .checked_add(available)
                .is_some_and(|limit| end <= limit)
    })
}
pub(super) fn collect(macho: &MachO, file_len: usize, mem: &GuestMemory) -> Vec<u64> {
    let mut result = Vec::new();
    let mut scanned = 0u64;
    for sec in &macho.sections {
        if sec.name != "__swift5_proto"
            || sec.segname != "__TEXT"
            || sec.addr % 4 != 0
            || sec.size % 4 != 0
            || !file_backed(macho, file_len, sec.addr, sec.size, Some("__TEXT"))
            || !mem.is_mapped(sec.addr, sec.size)
        {
            continue;
        }
        let len = sec.size / 4;
        if scanned.checked_add(len).is_none_or(|n| n > MAX_RECORDS) {
            break;
        }
        scanned += len;
        for i in 0..len {
            let field = sec.addr + i * 4;
            let Ok(raw) = mem.read_u32(field) else {
                continue;
            };
            if raw == 0 {
                continue;
            }
            let Some(d) = field.checked_add_signed(raw as i32 as i64) else {
                continue;
            };
            if d % 4 != 0 || !file_backed(macho, file_len, d, 16, None) || !mem.is_mapped(d, 16) {
                continue;
            }
            result.push(d);
        }
    }
    result.sort_unstable();
    result.dedup();
    result
}
