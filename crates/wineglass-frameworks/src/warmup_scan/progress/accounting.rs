//! Exact observed accounting for the specific unmodified Unity Metal collection.
//! Never change shader returns, PSO attempted flags, or the native readiness query.
use super::*;
use std::collections::{BTreeMap, BTreeSet};

const CALL: u64 = BASE + 0xfd1c88;
const CALLEE: u64 = BASE + 0xfd2040;
const RET: u64 = BASE + 0xfd2258;
const RETURN: u64 = CALL + 4;
const EDGES: [(u64, u32, u64); 3] = [
    (CALL, 0x9400_00ee, CALLEE),
    (RET, 0xd65f_03c0, RETURN),
    (HOOK, 0x9403_84dc, QUERY),
];
const VARIANT_CRC: u32 = 0x94d29c2a;
// Both fingerprints were independently derived from the package's 224
// serialized PSOs. Native field layout is proven by GraphicsStateInfo's exact
// transfer schema at UnityFramework+0xfde8f8..0xfdecc4. The live original
// collection reported this same native CRC before any warmup work.
const SERIALIZED_STATE_CRC: u32 = 0x6e7df1c8;
const NATIVE_STATE_CRC: u32 = 0x89604651;
type Key = [u8; 16];
type StateKey = [u8; 60];
type States = BTreeMap<StateKey, bool>;

/// Transform the native-only field ordering into the serialized asset order.
/// The transfer schema has subPassIndex at native +0x34 instead of +0x18;
/// topology through slopeDepthBias occupy +0x18..0x34. Native boolean order
/// is wireframe, userBackface, appBackface, invertProjectionMatrix; asset
/// order is userBackface, appBackface, wireframe, invertProjectionMatrix.
/// All 60 bytes are used exactly once, with no lossy masking or defaults.
fn serialized_state(native: &StateKey) -> StateKey {
    let mut out = [0; 60];
    out[..0x18].copy_from_slice(&native[..0x18]);
    out[0x18..0x1c].copy_from_slice(&native[0x34..0x38]);
    out[0x1c..0x38].copy_from_slice(&native[0x18..0x34]);
    out[0x38..0x3c].copy_from_slice(&[native[0x39], native[0x3a], native[0x38], native[0x3b]]);
    out
}

fn exact_code(m: &GuestMemory) -> bool {
    verified(m)
        && [
            (BASE + 0xfd1a10, 0x514, 0x0fd42e2a),
            (CALLEE, 0x21c, 0xc7c5978a),
            (BASE + 0xfde8f8, 0x3d0, 0x7df6aae2), // GraphicsStateInfo field transfer schema
        ]
        .into_iter()
        .all(|(p, n, h)| m.page_slice(p, n).is_some_and(|b| crc32fast::hash(b) == h))
        && m.read_u32(RETURN).ok() == Some(0x3100_041f)
        && EDGES.iter().all(|&(p, w, _)| m.read_u32(p).ok() == Some(w))
}

fn read_array<const N: usize>(m: &GuestMemory, p: u64) -> Option<[u8; N]> {
    p.checked_add(N as u64)?;
    m.read_bytes(p, N).ok()?.try_into().ok()
}

fn scan_map(
    m: &GuestMemory,
    map: u64,
    raw: u32,
    count: u32,
    stride: u64,
    factor: u64,
) -> Option<Vec<u64>> {
    let bytes = u64::from(raw).checked_mul(factor)?.checked_add(stride)?;
    if map == 0
        || map % 8 != 0
        || bytes % stride != 0
        || bytes / stride > 4096
        || u64::from(count) > bytes / stride
        || !m.is_mapped(map, bytes)
    {
        return None;
    }
    let mut out = Vec::new();
    for off in (0..bytes).step_by(stride as usize) {
        let p = map.checked_add(off)?;
        if u32_at(m, p, 0)? < u32::MAX - 1 {
            out.push(p);
        }
    }
    (out.len() == count as usize).then_some(out)
}

fn variant(m: &GuestMemory, node: u64) -> Option<(Key, States)> {
    let key = read_array(m, node.checked_add(8)?)?;
    let count = u32_at(m, node, 0xa4)?;
    if count > 224 {
        return None;
    }
    let mut states = BTreeMap::new();
    for p in scan_map(
        m,
        u64_at(m, node, 0x98)?,
        u32_at(m, node, 0xa0)?,
        count,
        72,
        9,
    )? {
        let key = read_array(m, p.checked_add(8)?)?;
        let flag = read_array::<1>(m, p.checked_add(0x44)?)?[0];
        if flag > 1 || states.insert(key, flag == 1).is_some() {
            return None;
        }
    }
    Some((key, states))
}

#[derive(Clone, Debug)]
struct Inventory {
    variants: BTreeMap<Key, States>,
    nodes: BTreeMap<u64, Key>,
    snap: Snapshot,
}
impl Inventory {
    fn read(m: &GuestMemory, obj: u64) -> Option<Self> {
        let snap = snapshot(m, obj)?;
        if snap.variants != 45 || snap.psos != 224 || snap.parallel_slots <= 0 {
            return None;
        }
        let mut variants = BTreeMap::new();
        let mut nodes = BTreeMap::new();
        for p in scan_map(m, u64_at(m, obj, 0xa8)?, u32_at(m, obj, 0xb0)?, 45, 192, 3)? {
            let (key, states) = variant(m, p)?;
            if variants.insert(key, states).is_some() {
                return None;
            }
            nodes.insert(p, key);
        }
        let inv = Self {
            variants,
            nodes,
            snap,
        };
        (inv.count() == 224).then_some(inv)
    }
    fn count(&self) -> usize {
        self.variants.values().map(|s| s.len()).sum()
    }
    fn identity(&self) -> (u32, u32) {
        let mut v = crc32fast::Hasher::new();
        let mut s = crc32fast::Hasher::new();
        for (k, states) in &self.variants {
            v.update(k);
            v.update(&(states.len() as u32).to_le_bytes());
            for sk in states.keys() {
                s.update(k);
                s.update(sk);
            }
        }
        (v.finalize(), s.finalize())
    }
    fn serialized_crc(&self) -> u32 {
        let mut h = crc32fast::Hasher::new();
        for (key, states) in &self.variants {
            // Re-sort in serialized order, since field order changes
            // lexicographic ordering of otherwise identical slot sets.
            let mut rows: Vec<_> = states.keys().map(serialized_state).collect();
            rows.sort_unstable();
            for state in rows {
                h.update(key);
                h.update(&state);
            }
        }
        h.finalize()
    }
    fn known_identity(&self) -> bool {
        self.identity() == (VARIANT_CRC, NATIVE_STATE_CRC)
            && self.serialized_crc() == SERIALIZED_STATE_CRC
    }
    fn same_slots(&self, other: &Self) -> bool {
        self.nodes == other.nodes
            && self.variants.len() == other.variants.len()
            && self.variants.iter().all(|(k, ss)| {
                other.variants.get(k).is_some_and(|t| {
                    ss.keys().eq(t.keys()) && ss.iter().all(|(k, old)| !*old || t[k])
                })
            })
    }
    fn complete(&self) -> u64 {
        self.variants
            .values()
            .flat_map(|s| s.values())
            .filter(|&&f| f)
            .count() as u64
    }
    fn failed(&self, failures: &BTreeSet<Key>) -> u64 {
        self.variants
            .iter()
            .filter(|(k, _)| failures.contains(*k))
            .flat_map(|(_, s)| s.values())
            .filter(|&&f| !f)
            .count() as u64
    }
}

struct Pending {
    sp: u64,
    node: u64,
    key: Key,
    states: States,
}
struct Ledger {
    obj: u64,
    inventory: Inventory,
    raw: u64,
    failures: BTreeSet<Key>,
    pending: Option<Pending>,
    queries: u64,
    failed_calls: u64,
}
impl Ledger {
    fn correction(&self, current: &Inventory) -> Option<u64> {
        if self.pending.is_some()
            || !self.inventory.same_slots(current)
            || current.snap.skipped != self.raw
            || current.snap.completed != current.complete()
            || current.snap.status() != Status::Overshot
        {
            return None;
        }
        let unique = current.failed(&self.failures);
        // All 224 exact slots must be accounted, not simply clamp to total.
        // Each unflagged slot has a genuinely failed latest resolver result.
        (unique < self.raw && current.snap.completed.checked_add(unique)? == current.snap.total)
            .then_some(unique)
    }
    fn observe_call(&mut self, cpu: &CpuState, m: &GuestMemory) -> Option<()> {
        if self.pending.is_some()
            || cpu.x[19] != self.obj
            || cpu.x[30] != RETURN
            || cpu.x[1] != cpu.x[23].checked_add(0x18)?
        {
            return None;
        }
        let node = cpu.x[23];
        let (key, states) = variant(m, node)?;
        if self.inventory.nodes.get(&node) != Some(&key)
            || !self.inventory.variants.get(&key)?.keys().eq(states.keys())
        {
            return None;
        }
        self.pending = Some(Pending {
            sp: cpu.sp,
            node,
            key,
            states,
        });
        Some(())
    }
    fn observe_return(&mut self, cpu: &CpuState, m: &GuestMemory) -> Option<()> {
        let p = self.pending.take()?;
        if cpu.sp != p.sp
            || cpu.x[19] != self.obj
            || cpu.x[23] != p.node
            || cpu.x[30] != RETURN
            || variant(m, p.node)? != (p.key, p.states.clone())
        {
            return None;
        }
        if cpu.x[0] as u32 == u32::MAX {
            self.raw = self.raw.checked_add(p.states.len() as u64)?;
            self.failed_calls = self.failed_calls.checked_add(1)?;
            self.failures.insert(p.key);
        } else {
            self.failures.remove(&p.key);
        }
        Some(())
    }
}

#[derive(Default)]
struct Observer {
    ledger: Option<Ledger>,
    rejected: bool,
    fix: bool,
}
impl Observer {
    fn reject(&mut self, reason: &str) {
        if !self.rejected {
            eprintln!("[warmup-accounting] disabled: {reason}");
        }
        self.rejected = true;
    }
    fn edge(&mut self, source: u64, cpu: &CpuState, m: &mut GuestMemory) {
        if self.rejected {
            return;
        }
        if !exact_code(m) {
            self.reject("code fingerprint changed");
            return;
        }
        if source == HOOK {
            if cpu.x[30] != HOOK + 4 || cpu.pc != QUERY {
                self.reject("query ABI");
                return;
            }
            let obj = cpu.x[0];
            let Some(current) = Inventory::read(m, obj) else {
                // Ignore unrelated collections before binding; after binding a
                // malformed same-object query is a permanent ambiguity.
                if self.ledger.as_ref().is_some_and(|l| l.obj == obj) {
                    self.reject("inventory");
                }
                return;
            };
            if self.ledger.is_none() {
                let identity = current.identity();
                eprintln!("[warmup-accounting] inventory variant_crc={:08x} state_crc={:08x} serialized_state_crc={:08x} exact_asset={} first_completed={} first_skipped={}",
                    identity.0,identity.1,current.serialized_crc(),current.known_identity(),current.snap.completed,current.snap.skipped);
                if !current.known_identity()
                    || current.snap.completed != 0
                    || current.snap.skipped != 0
                    || current.complete() != 0
                {
                    self.reject("immutable identity or nonzero starting counters");
                    return;
                }
                self.ledger = Some(Ledger {
                    obj,
                    inventory: current,
                    raw: 0,
                    failures: BTreeSet::new(),
                    pending: None,
                    queries: 0,
                    failed_calls: 0,
                });
                return;
            }
            let l = self.ledger.as_mut().unwrap();
            if l.obj != obj {
                self.reject("collection identity changed");
                return;
            }
            if l.pending.is_some()
                || !l.inventory.same_slots(&current)
                || current.snap.skipped != l.raw
                || current.snap.completed != current.complete()
            {
                self.reject("unmatched return, changed slot identity, or counter disagreement");
                return;
            }
            l.queries += 1;
            let unique = current.failed(&l.failures);
            if l.queries <= 4 || l.queries % 8 == 0 || current.snap.status() == Status::Overshot {
                eprintln!("[warmup-accounting] query={} observed_failures={} raw={} unique_failed_uncompleted={} attempted={} pending={} fix={}",
                    l.queries,l.failed_calls,l.raw,unique,current.snap.completed,
                    current.snap.total-current.snap.completed-unique,self.fix);
            }
            if let Some(corrected) = l.correction(&current) {
                if self.fix && m.write_u64(obj + 0x190, corrected).is_ok() {
                    eprintln!("[warmup-accounting] corrected duplicate skip accounting {} -> {} ({} real attempted; {} distinct resolver-failed unattempted; native predicate unchanged)",l.raw,corrected,current.snap.completed,corrected);
                    l.raw = corrected;
                } else if !self.fix {
                    eprintln!(
                        "[warmup-accounting] proven duplicate skips; diagnostic only, no mutation"
                    );
                }
            }
            l.inventory = current;
        } else if let Some(l) = self.ledger.as_mut() {
            if cpu.x[19] != l.obj {
                // A resolver on another collection cannot affect our ledger,
                // unless it interrupts an outstanding pair.
                if l.pending.is_some() {
                    self.reject("interrupted resolver pair");
                }
                return;
            }
            let result = if source == CALL {
                l.observe_call(cpu, m)
            } else {
                l.observe_return(cpu, m)
            };
            if result.is_none() {
                self.reject("resolver pair ABI mismatch");
            }
        }
    }
}

fn enabled(name: &str) -> bool {
    std::env::var_os(name).as_deref() == Some(std::ffi::OsStr::new("1"))
}
pub(super) fn install(machine: &mut Machine) {
    let fix = enabled("WINEGLASS_FIX_WARMUP_ACCOUNTING");
    if !(fix || enabled("WINEGLASS_TRACE_WARMUP_PROGRESS"))
        || !exact_code(&machine.memory)
        || machine.native_branch_observer.is_some()
    {
        return;
    }
    let mut observer = Observer {
        fix,
        ..Default::default()
    };
    machine.native_branch_observer = Some((
        EDGES.to_vec(),
        Box::new(move |source, cpu, m| observer.edge(source, cpu, m)),
    ));
    eprintln!(
        "[warmup-accounting] verified main-thread paired resolver diagnostic enabled (fix={fix})"
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    fn fixture() -> (Ledger, Inventory) {
        let k1 = [1; 16];
        let k2 = [2; 16];
        let variants = BTreeMap::from([
            (k1, BTreeMap::from([([1; 60], false), ([2; 60], true)])),
            (k2, BTreeMap::from([([3; 60], true)])),
        ]);
        let inventory = Inventory {
            variants,
            nodes: BTreeMap::from([(1, k1), (2, k2)]),
            snap: Snapshot {
                variants: 2,
                psos: 3,
                parallel_slots: 1,
                total: 3,
                completed: 2,
                skipped: 4,
            },
        };
        let ledger = Ledger {
            obj: 0,
            inventory: inventory.clone(),
            raw: 4,
            failures: BTreeSet::from([k1]),
            pending: None,
            queries: 1,
            failed_calls: 2,
        };
        (ledger, inventory)
    }
    #[test]
    fn exact_proof_only_corrects_duplicate_skips() {
        let (mut l, mut i) = fixture();
        assert_eq!(l.correction(&i), Some(1));
        l.failures.clear();
        assert_eq!(l.correction(&i), None);
        l.failures.insert([1; 16]);
        i.snap.skipped = 3;
        assert_eq!(l.correction(&i), None);
        i.snap.skipped = 4;
        i.snap.completed = 1;
        assert_eq!(l.correction(&i), None);
        i.snap.completed = 2;
        i.nodes.insert(3, [1; 16]);
        assert_eq!(l.correction(&i), None);
    }
    #[test]
    fn diagnostic_decision_has_no_mutation_and_unknown_slot_is_pending() {
        let (l, mut i) = fixture();
        assert_eq!(l.correction(&i), Some(1));
        assert_eq!(i.snap.skipped, 4);
        i.variants.get_mut(&[2; 16]).unwrap().insert([3; 60], false);
        i.snap.completed = 1;
        assert_eq!(l.correction(&i), None);
    }
    #[test]
    fn serializer_field_order_is_exact_and_lossless() {
        let native = std::array::from_fn::<_, 60, _>(|i| i as u8);
        let normalized = serialized_state(&native);
        let mut expected = Vec::new();
        expected.extend(0x00..0x18);
        expected.extend(0x34..0x38);
        expected.extend(0x18..0x34);
        expected.extend([0x39, 0x3a, 0x38, 0x3b]);
        assert_eq!(normalized.as_slice(), expected.as_slice());
        let mut sorted = normalized;
        sorted.sort_unstable();
        assert_eq!(sorted, native);
    }
    #[test]
    fn serialization_crc_uses_normalized_sort_and_rejects_wrong_identity() {
        let (_, mut inv) = fixture();
        // These raw records sort in reverse order when mapped into
        // serialized field order (subPassIndex is compared earlier).
        let mut first = [0; 60];
        first[0x18] = 1;
        first[0x34] = 2;
        let mut second = [0; 60];
        second[0x18] = 2;
        second[0x34] = 1;
        inv.variants =
            BTreeMap::from([([1; 16], BTreeMap::from([(first, false), (second, false)]))]);
        let mut expected = crc32fast::Hasher::new();
        expected.update(&[1; 16]);
        expected.update(&serialized_state(&second));
        expected.update(&[1; 16]);
        expected.update(&serialized_state(&first));
        assert_eq!(inv.serialized_crc(), expected.finalize());
        assert!(!inv.known_identity());
    }
    #[test]
    fn wrong_code_never_matches() {
        assert!(!exact_code(&GuestMemory::new()));
    }
}
