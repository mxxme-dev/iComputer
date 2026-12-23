//! Opt-in, read-only diagnostics for the verified Unity GraphicsStateCollection.
//! Observe the actual IsWarmedUp query, never change counters, readiness or shader state.
use super::{BASE, UUID};
mod accounting;
use std::collections::HashMap;
use wineglass_runtime::{CpuState, GuestMemory, Machine};

const WRAPPER: u64 = BASE + 0xef148c;
const HOOK: u64 = WRAPPER + 8;
const QUERY: u64 = BASE + 0xfd2804;
const WRAPPER_BYTES: [u8; 20] = super::pattern::bytes([
    0xa9bf_7bfd, // STP FP,LR,[SP,#-16]!
    0x9100_03fd, // MOV FP,SP
    0x9400_0000 | (((QUERY as i64 - HOOK as i64) / 4) as u32 & 0x03ff_ffff), // BL query
    0xa8c1_7bfd, // LDP FP,LR,[SP],#16
    0xd65f_03c0, // RET
]);
const RECORD_BYTES: u64 = 192;
const MAX_RECORDS: u64 = 4096;
const MAX_COLLECTIONS: usize = 8;
const MAX_LINES: u32 = 96;

fn hook_matches(memory: &GuestMemory) -> bool {
    memory.page_slice(WRAPPER, WRAPPER_BYTES.len()) == Some(&WRAPPER_BYTES[..])
}

fn verified(memory: &GuestMemory) -> bool {
    memory.page_slice(BASE + 0x1488, 16) == Some(&UUID[..])
        && hook_matches(memory)
        && crc32fast::hash(&WRAPPER_BYTES) == 0x970b27cd
        && [
            (QUERY, 0x50, 0xd5489f77),            // IsWarmedUp compares counters
            (BASE + 0xfd3a04, 0x84, 0x9193de06),  // total graphics states
            (BASE + 0xfd1ce0, 0x10, 0x2dcb3ce8),  // skipped increments
            (BASE + 0xfd1d44, 0xa4, 0x2ac58482),  // completed increments / flags
            (BASE + 0xfd1a30, 0x18, 0x1bd7f2f4),  // progressive budget ABI
            (BASE + 0xfd2040, 0x218, 0xaad612f1), // variant lookup ABI
        ]
        .into_iter()
        .all(|(addr, size, crc)| {
            memory
                .page_slice(addr, size)
                .is_some_and(|b| crc32fast::hash(b) == crc)
        })
}

fn u32_at(memory: &GuestMemory, base: u64, offset: u64) -> Option<u32> {
    let addr = base.checked_add(offset)?;
    addr.checked_add(4)?;
    memory.read_u32(addr).ok()
}
fn u64_at(memory: &GuestMemory, base: u64, offset: u64) -> Option<u64> {
    let addr = base.checked_add(offset)?;
    addr.checked_add(8)?;
    memory.read_u64(addr).ok()
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
struct Snapshot {
    variants: u64,
    psos: u64,
    parallel_slots: i32,
    total: u64,
    completed: u64,
    skipped: u64,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Status {
    Pending,
    Ready,
    Overshot,
    Empty,
}

impl Snapshot {
    fn status(self) -> Status {
        // The observed native getter requires equality (not >=). Report an
        // overshoot independently; no arithmetic or readiness is changed.
        let sum = u128::from(self.completed) + u128::from(self.skipped);
        if self.total == 0 {
            Status::Empty
        } else if sum == u128::from(self.total) {
            Status::Ready
        } else if sum > u128::from(self.total) {
            Status::Overshot
        } else {
            Status::Pending
        }
    }
}

fn snapshot(memory: &GuestMemory, collection: u64) -> Option<Snapshot> {
    // Verified asset is IPhonePlayer-Metal-Combined, renderer=Metal 16,
    // platform=iPhonePlayer 8. Also reject bad pointers/map bounds and count
    // discrepancies before reading any state counters.
    if collection == 0
        || collection % 8 != 0
        || u32_at(memory, collection, 0x198)? != 16
        || u32_at(memory, collection, 0x19c)? != 8
    {
        return None;
    }
    let variants = u64::from(u32_at(memory, collection, 0xb4)?);
    let mut psos = 0u64;
    if variants != 0 {
        let map = u64_at(memory, collection, 0xa8)?;
        // The native total method derives end = base + 3*field_0xb0 + 192
        // and scans occupied records in increments of 192 bytes.
        let bytes = u64::from(u32_at(memory, collection, 0xb0)?)
            .checked_mul(3)?
            .checked_add(RECORD_BYTES)?;
        if map == 0
            || map % 8 != 0
            || bytes % RECORD_BYTES != 0
            || bytes / RECORD_BYTES > MAX_RECORDS
            || variants > bytes / RECORD_BYTES
            || !memory.is_mapped(map, bytes)
        {
            return None;
        }
        let mut occupied = 0;
        for offset in (0..bytes).step_by(RECORD_BYTES as usize) {
            let item = map.checked_add(offset)?;
            let marker = u32_at(memory, item, 0)?;
            if marker >= u32::MAX - 1 {
                continue;
            }
            occupied += 1;
            psos = psos.checked_add(u64::from(u32_at(memory, item, 0xa4)?))?;
        }
        if occupied != variants || psos > 65536 {
            return None;
        }
    }
    let parallel_slots = u32_at(memory, collection, 0x1a4)? as i32;
    if parallel_slots > 4096 {
        return None;
    }
    let total = if parallel_slots > 0 { psos } else { variants };
    Some(Snapshot {
        variants,
        psos,
        parallel_slots,
        total,
        completed: u64_at(memory, collection, 0x188)?,
        skipped: u64_at(memory, collection, 0x190)?,
    })
}

#[derive(Default)]
struct Counter {
    calls: u64,
    last: Option<Status>,
}

impl Counter {
    fn report(&mut self, current: Status) -> bool {
        self.calls = self.calls.saturating_add(1);
        let transition = self.last != Some(current);
        self.last = Some(current);
        self.calls <= 4 || self.calls % 8 == 0 || transition
    }
}

#[derive(Default)]
struct Trace {
    collections: HashMap<u64, Counter>,
    lines: u32,
    rejected: bool,
}

impl Trace {
    fn observe(&mut self, cpu: &CpuState, memory: &GuestMemory) {
        if self.lines >= MAX_LINES
            || cpu.x[30] != HOOK + 4
            || cpu.pc != HOOK + 4
            || !verified(memory)
        {
            return;
        }
        let collection = cpu.x[0];
        let Some(s) = snapshot(memory, collection) else {
            if !self.rejected {
                eprintln!("[warmup-progress] verified query but collection layout rejected; counters not read");
                self.rejected = true;
            }
            return;
        };
        if !self.collections.contains_key(&collection) && self.collections.len() >= MAX_COLLECTIONS
        {
            return;
        }
        let counter = self.collections.entry(collection).or_default();
        let status = s.status();
        if counter.report(status) {
            self.lines += 1;
            eprintln!(
                "[warmup-progress] query={} variants={} psos={} parallel_slots={} total={} completed={} skipped={} sum={} status={:?} asset_match={}",
                counter.calls, s.variants, s.psos, s.parallel_slots,
                s.total, s.completed, s.skipped,
                u128::from(s.completed) + u128::from(s.skipped), status,
                s.variants == 45 && s.psos == 224
            );
        }
    }
}

// Install after any existing ASTC native-call hooks. Never disturb their
// call list, ordering, return values, or handler state. Our hook explicitly
// returns false so the original BL and readiness query execute unchanged.
fn chain(machine: &mut Machine) -> bool {
    if machine
        .native_calls
        .as_ref()
        .is_some_and(|(sites, _)| sites.contains(&HOOK))
    {
        return false;
    }
    let (mut sites, mut previous) = match machine.native_calls.take() {
        Some((sites, handler)) => (sites, Some(handler)),
        None => (Vec::new(), None),
    };
    sites.push(HOOK);
    let mut trace = Trace::default();
    machine.native_calls = Some((
        sites,
        Box::new(move |pc, cpu, memory| {
            if pc == HOOK {
                trace.observe(cpu, memory);
                false
            } else {
                previous
                    .as_mut()
                    .is_some_and(|handler| handler(pc, cpu, memory))
            }
        }),
    ));
    true
}

pub(super) fn install(machine: &mut Machine) {
    accounting::install(machine);
    if std::env::var_os("WINEGLASS_TRACE_WARMUP_PROGRESS").as_deref()
        == Some(std::ffi::OsStr::new("1"))
        && verified(&machine.memory)
        && chain(machine)
    {
        eprintln!(
            "[warmup-progress] verified read-only GraphicsStateCollection query diagnostic enabled"
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{
        atomic::{AtomicUsize, Ordering},
        Arc,
    };
    use wineglass_runtime::StubRegistry;

    const OBJECT: u64 = 0x1_0000;
    const MAP: u64 = 0x2_0000;
    const OLD: u64 = 0x3_0000;

    fn fixture() -> GuestMemory {
        let mut m = GuestMemory::new();
        m.map_region(OBJECT, 0x200);
        m.map_region(MAP, 3 * RECORD_BYTES);
        for (off, value) in [(0xb0, 128), (0xb4, 2), (0x198, 16), (0x19c, 8), (0x1a4, 4)] {
            m.write_u32(OBJECT + off, value).unwrap();
        }
        m.write_u64(OBJECT + 0xa8, MAP).unwrap();
        m.write_u64(OBJECT + 0x188, 8).unwrap();
        m.write_u64(OBJECT + 0x190, 0).unwrap();
        m.write_u32(MAP, 1).unwrap();
        m.write_u32(MAP + 0xa4, 5).unwrap();
        m.write_u32(MAP + RECORD_BYTES, u32::MAX - 1).unwrap(); // deleted
                                                                // An invalid count on the tombstone must never be read.
        m.write_u32(MAP + RECORD_BYTES + 0xa4, u32::MAX).unwrap();
        m.write_u32(MAP + 2 * RECORD_BYTES, 2).unwrap();
        m.write_u32(MAP + 2 * RECORD_BYTES + 0xa4, 7).unwrap();
        m
    }

    #[test]
    fn exact_wrapper_encoding_and_mutation_guard() {
        let mut m = GuestMemory::new();
        m.map_region(WRAPPER, WRAPPER_BYTES.len() as u64);
        m.write_bytes(WRAPPER, &WRAPPER_BYTES).unwrap();
        assert_eq!(crc32fast::hash(&WRAPPER_BYTES), 0x970b27cd);
        assert!(hook_matches(&m));
        // Complete verification also requires all exact ABI functions and UUID.
        assert!(!verified(&m));
        m.write_u32(HOOK, 0xd503_201f).unwrap();
        assert!(!hook_matches(&m));
    }

    #[test]
    fn exact_pso_and_variant_totals_report_real_overshoot() {
        let mut m = fixture();
        let before = m.read_bytes(OBJECT, 0x200).unwrap();
        assert_eq!(
            snapshot(&m, OBJECT),
            Some(Snapshot {
                variants: 2,
                psos: 12,
                parallel_slots: 4,
                total: 12,
                skipped: 0,
                completed: 8,
            })
        );
        assert_eq!(snapshot(&m, OBJECT).unwrap().status(), Status::Pending);
        assert_eq!(m.read_bytes(OBJECT, 0x200).unwrap(), before);
        m.write_u64(OBJECT + 0x190, 4).unwrap();
        assert_eq!(snapshot(&m, OBJECT).unwrap().status(), Status::Ready);
        m.write_u64(OBJECT + 0x190, 5).unwrap();
        assert_eq!(snapshot(&m, OBJECT).unwrap().status(), Status::Overshot);
        m.write_u32(OBJECT + 0x1a4, 0).unwrap();
        let s = snapshot(&m, OBJECT).unwrap();
        assert_eq!(s.total, 2);
        assert_eq!(s.psos, 12);
        assert_eq!(s.status(), Status::Overshot);
    }

    #[test]
    fn reject_invalid_abi_map_counts_and_overflow() {
        for change in 0..5 {
            let mut m = fixture();
            match change {
                0 => m.write_u32(OBJECT + 0x198, 1).unwrap(), // renderer
                1 => m.write_u32(OBJECT + 0xb4, 3).unwrap(),  // two occupied
                2 => m.write_u32(OBJECT + 0xb0, 129).unwrap(), // non-stride size
                3 => m.write_u64(OBJECT + 0xa8, u64::MAX - 7).unwrap(),
                _ => m.write_u32(OBJECT + 0xb0, u32::MAX).unwrap(), // bounded
            }
            assert!(snapshot(&m, OBJECT).is_none());
        }
        let m = fixture();
        assert!(snapshot(&m, 0).is_none());
        assert!(snapshot(&m, OBJECT + 1).is_none());
        assert!(snapshot(&m, u64::MAX - 7).is_none());
    }

    #[test]
    fn bounded_query_sampling_and_status_transition() {
        let mut c = Counter::default();
        for n in 1..=16 {
            assert_eq!(c.report(Status::Pending), n <= 4 || n % 8 == 0);
        }
        assert!(c.report(Status::Overshot));
        assert!(!c.report(Status::Overshot));
        assert!(c.report(Status::Ready));
        assert!(!c.report(Status::Ready));
    }

    #[test]
    fn chained_hook_is_read_only_and_preserves_prior_calls() {
        let hits = Arc::new(AtomicUsize::new(0));
        let copy = hits.clone();
        let mut cpu = CpuState::new(HOOK + 4, 0x4_0000);
        cpu.x[0] = OBJECT;
        cpu.x[30] = HOOK + 4;
        let mut machine = Machine::new(cpu, fixture(), StubRegistry::new(), vec![]);
        machine.native_calls = Some((
            vec![OLD],
            Box::new(move |pc, cpu, _| {
                assert_eq!(pc, OLD);
                copy.fetch_add(1, Ordering::SeqCst);
                cpu.x[7] = 123;
                true
            }),
        ));
        assert!(chain(&mut machine));
        assert!(!chain(&mut machine)); // no duplicate, still original handler
        let cpu_before = format!("{:?}", machine.cpu);
        let object_before = machine.memory.read_bytes(OBJECT, 0x200).unwrap();
        let map_before = machine
            .memory
            .read_bytes(MAP, (3 * RECORD_BYTES) as usize)
            .unwrap();
        let (sites, handler) = machine.native_calls.as_mut().unwrap();
        assert_eq!(sites, &[OLD, HOOK]);
        // Fake fixture intentionally lacks the real instruction fingerprints:
        // the diagnostic rejects it and the original guest query still runs.
        assert!(!handler(HOOK, &mut machine.cpu, &mut machine.memory));
        assert_eq!(format!("{:?}", machine.cpu), cpu_before);
        assert_eq!(
            machine.memory.read_bytes(OBJECT, 0x200).unwrap(),
            object_before
        );
        assert_eq!(
            machine
                .memory
                .read_bytes(MAP, (3 * RECORD_BYTES) as usize)
                .unwrap(),
            map_before
        );
        assert_eq!(hits.load(Ordering::SeqCst), 0);
        assert!(handler(OLD, &mut machine.cpu, &mut machine.memory));
        assert_eq!(machine.cpu.x[7], 123);
        assert_eq!(hits.load(Ordering::SeqCst), 1);
    }
}
