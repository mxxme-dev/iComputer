//! Swift 5/6 frozen Hasher ABI (72 bytes) and String.hash(into:).
//! Sources: Swift stdlib Hasher.swift, SipHash.swift, StringObject.swift,
//! StringHashable.swift and validation-test/stdlib/SipHash.swift. The hash
//! primitive is SipHash-1-3; the process key is independently seeded once.
//! No host string pointer or fabricated hash is passed back to the guest.
use super::{stub_handler, GuestMemory, StubOutcome, StubRegistry};
use icu_normalizer::ComposingNormalizerBorrowed;

const BYTES: usize = 72;
const TAIL_MASK: u64 = 0x00ff_ffff_ffff_ffff;
const COUNT_MASK: u64 = 0x0000_ffff_ffff_ffff;
const MAX_STRING: u64 = 1_000_000;
type Key = [u64; 2];

#[derive(Clone, Copy, Debug)]
struct Hasher {
    tail_count: u64,
    v: [u64; 4],
}
impl Hasher {
    fn new(key: Key) -> Self {
        let [a, b] = key;
        Self {
            tail_count: 0,
            v: [
                0x736f6d6570736575 ^ a,
                0x646f72616e646f6d ^ b,
                0x6c7967656e657261 ^ a,
                0x7465646279746573 ^ b,
            ],
        }
    }
    fn seeded(execution: Key, seed: u64) -> Self {
        Self::new([execution[0] ^ seed, execution[1]])
    }
    fn read(mem: &GuestMemory, addr: u64) -> Option<Self> {
        if addr % 8 != 0 {
            return None;
        }
        let bytes = mem.read_bytes(addr, BYTES).ok()?;
        let word = |i: usize| u64::from_le_bytes(bytes[i * 8..i * 8 + 8].try_into().unwrap());
        // Four reserved words are currently zero in the frozen Swift ABI.
        if (5..9).any(|i| word(i) != 0) {
            return None;
        }
        let tail_count = word(0);
        let num_tail = (tail_count >> 56) & 7;
        let valid_tail = if num_tail == 0 {
            0
        } else {
            (1u64 << (num_tail * 8)) - 1
        };
        if tail_count & TAIL_MASK & !valid_tail != 0 {
            return None;
        }
        let v = [word(1), word(2), word(3), word(4)];
        if v == [0; 4] {
            return None;
        }
        Some(Self { tail_count, v })
    }
    fn write(self, mem: &mut GuestMemory, addr: u64) -> Option<()> {
        if addr % 8 != 0 {
            return None;
        }
        let mut bytes = [0u8; BYTES];
        for (i, w) in [self.tail_count, self.v[0], self.v[1], self.v[2], self.v[3]]
            .into_iter()
            .enumerate()
        {
            bytes[i * 8..i * 8 + 8].copy_from_slice(&w.to_le_bytes());
        }
        mem.write_bytes(addr, &bytes).ok()
    }
    fn round(&mut self) {
        let [mut a, mut b, mut c, mut d] = self.v;
        a = a.wrapping_add(b);
        b = b.rotate_left(13) ^ a;
        a = a.rotate_left(32);
        c = c.wrapping_add(d);
        d = d.rotate_left(16) ^ c;
        a = a.wrapping_add(d);
        d = d.rotate_left(21) ^ a;
        c = c.wrapping_add(b);
        b = b.rotate_left(17) ^ c;
        c = c.rotate_left(32);
        self.v = [a, b, c, d];
    }
    fn compress(&mut self, word: u64) {
        self.v[3] ^= word;
        self.round();
        self.v[0] ^= word;
    }
    fn append(&mut self, mut bytes: &[u8]) {
        // Consume pending partial word, then full aligned-independent chunks.
        while !bytes.is_empty() {
            let count = (self.tail_count >> 56) as u8;
            let used = (count & 7) as usize;
            if used == 0 && bytes.len() >= 8 {
                self.compress(u64::from_le_bytes(bytes[..8].try_into().unwrap()));
                self.tail_count = (count.wrapping_add(8) as u64) << 56;
                bytes = &bytes[8..];
                continue;
            }
            let word = (self.tail_count & TAIL_MASK) | ((bytes[0] as u64) << (used * 8));
            self.tail_count =
                ((count.wrapping_add(1) as u64) << 56) | if used == 7 { 0 } else { word };
            if used == 7 {
                self.compress(word);
            }
            bytes = &bytes[1..];
        }
    }
    fn finalize(&mut self) -> u64 {
        self.compress(self.tail_count);
        self.v[2] ^= 0xff;
        for _ in 0..3 {
            self.round();
        }
        self.v.into_iter().fold(0, |a, b| a ^ b)
    }
    fn append_string(&mut self, s: &str) {
        // Swift hashes canonical NFC UTF-8 rather than raw grapheme spelling,
        // and appends a separator so concatenations do not alias hash input.
        let nfc = ComposingNormalizerBorrowed::new_nfc();
        let normalized = nfc.normalize(s);
        self.append(normalized.as_bytes());
        self.append(&[0xff]);
    }
}

/// Validated Swift small string / tail-allocated native large string plus the
/// existing Wineglass long UTF8 bridge buffer pair (guest-heap addr,count).
/// Shared/foreign Cocoa forms require actual Foundation storage access and
/// are intentionally unsupported rather than being hashed as empty strings.
pub(super) fn string(mem: &GuestMemory, lo: u64, hi: u64) -> Option<String> {
    let tag = hi >> 60;
    if matches!(tag, 0xa | 0xe) {
        let count = ((hi >> 56) & 15) as usize;
        let mut b = [0u8; 16];
        b[..8].copy_from_slice(&lo.to_le_bytes());
        b[8..].copy_from_slice(&hi.to_le_bytes());
        return String::from_utf8(b[..count].to_vec()).ok();
    }
    if matches!(tag, 0 | 8) && lo & (1 << 60) != 0 {
        // CountAndFlags b60 = tail-allocated UTF8, top nibble of object
        // 0/8 = mortal/immortal native, native byte bias is 32.
        let count = lo & COUNT_MASK;
        if count > MAX_STRING {
            return None;
        }
        let address = (hi & 0x0fff_ffff_ffff_ffff).checked_add(32)?;
        return String::from_utf8(mem.read_bytes(address, count as usize).ok()?).ok();
    }
    // Compatibility representation already emitted by the Objective-C String
    // bridge; require a bounded real guest heap buffer, not an arbitrary
    // pointer interpreted as a String or an unmapped zero-length value.
    let heap = wineglass_runtime::HEAP_BASE;
    let limit = heap + wineglass_runtime::HEAP_SIZE;
    if hi > 0
        && hi <= MAX_STRING
        && lo >= heap
        && lo.checked_add(hi).is_some_and(|end| end <= limit)
    {
        return String::from_utf8(mem.read_bytes(lo, hi as usize).ok()?).ok();
    }
    None
}
fn unsupported(s: &str) -> StubOutcome {
    eprintln!("[Swift] unsupported Hasher state or String representation: {s}");
    StubOutcome::Exit(134)
}
fn install_with_key(reg: &mut StubRegistry, key: Option<Key>) {
    // ARM64 Swift ABI: constructor result is indirect through x8. The
    // mutating Hasher methods receive swiftself in x20; String.hash(into:)
    // receives hasher address x0 and String's value words in x1,x2.
    for (name, seeded) in [
        ("$ss6HasherV5_seedABSi_tcfC", true),
        ("$ss6HasherVABycfC", false),
    ] {
        reg.register(
            name,
            stub_handler(move |a, mem, _| {
                let Some(k) = key else {
                    return unsupported("execution seed unavailable");
                };
                let h = Hasher::seeded(k, if seeded { a.args[0] } else { 0 });
                if h.write(mem, a.all_regs[8]).is_none() {
                    return unsupported("initializer result");
                }
                StubOutcome::Return(0)
            }),
        );
    }
    reg.register(
        "$sSS4hash4intoys6HasherVz_tF",
        stub_handler(|a, mem, _| {
            let Some(mut h) = Hasher::read(mem, a.args[0]) else {
                return unsupported("String.hash hasher value");
            };
            let Some(s) = string(mem, a.args[1], a.args[2]) else {
                return unsupported("String.hash value");
            };
            h.append_string(&s);
            if h.write(mem, a.args[0]).is_none() {
                return unsupported("String.hash result");
            }
            StubOutcome::Return(0)
        }),
    );
    // String's concrete Hashable getter and the indirect protocol witness
    // helpers use precisely the same NFC input and per-execution seed as
    // String.hash(into:). Swift's default hashValue uses seed zero.
    for (name, seeded) in [
        ("$sSS9hashValueSivg", false),
        ("wineglass_swift_string_raw_hash", true),
    ] {
        reg.register(
            name,
            stub_handler(move |a, mem, _| {
                let Some(k) = key else {
                    return unsupported("execution seed unavailable");
                };
                let (seed, lo, hi) = if seeded {
                    (a.args[0], a.args[1], a.args[2])
                } else {
                    (0, a.args[0], a.args[1])
                };
                let Some(s) = string(mem, lo, hi) else {
                    return unsupported("String hashValue");
                };
                let mut h = Hasher::seeded(k, seed);
                h.append_string(&s);
                StubOutcome::Return(h.finalize())
            }),
        );
    }
    reg.register(
        "wineglass_swift_string_equal_indirect",
        stub_handler(|a, mem, _| {
            let decode = |ptr: u64| {
                let lo = mem.read_u64(ptr).ok()?;
                let hi = mem.read_u64(ptr.checked_add(8)?).ok()?;
                string(mem, lo, hi)
            };
            let (Some(lhs), Some(rhs)) = (decode(a.args[0]), decode(a.args[1])) else {
                return unsupported("String equality operands");
            };
            let nfc = ComposingNormalizerBorrowed::new_nfc();
            StubOutcome::Return((nfc.normalize(&lhs) == nfc.normalize(&rhs)) as u64)
        }),
    );
    for (name, width) in [
        ("$ss6HasherV8_combineyySuF", 8),
        ("$ss6HasherV8_combineyys5UInt8VF", 1),
        ("$ss6HasherV8_combineyys6UInt32VF", 4),
        ("$ss6HasherV8_combineyys6UInt64VF", 8),
    ] {
        reg.register(
            name,
            stub_handler(move |a, mem, _| {
                let addr = a.all_regs[20];
                let Some(mut h) = Hasher::read(mem, addr) else {
                    return unsupported("combine hasher");
                };
                h.append(&a.args[0].to_le_bytes()[..width]);
                if h.write(mem, addr).is_none() {
                    return unsupported("combine result");
                }
                StubOutcome::Return(0)
            }),
        );
    }
    for (name, mutating) in [
        ("$ss6HasherV8finalizeSiyF", false),
        ("$ss6HasherV9_finalizeSiyF", true),
    ] {
        reg.register(
            name,
            stub_handler(move |a, mem, _| {
                let addr = a.all_regs[20];
                let Some(mut h) = Hasher::read(mem, addr) else {
                    return unsupported("finalize hasher");
                };
                let hash = h.finalize();
                if mutating && h.write(mem, addr).is_none() {
                    return unsupported("finalize result");
                }
                StubOutcome::Return(hash)
            }),
        );
    }
    reg.register(
        "$ss6HasherV5_hash4seed_S2i_s6UInt64VtFZ",
        stub_handler(move |a, _, _| {
            let Some(k) = key else {
                return unsupported("execution seed unavailable");
            };
            let mut h = Hasher::seeded(k, a.args[0]);
            h.append(&a.args[1].to_le_bytes());
            StubOutcome::Return(h.finalize())
        }),
    );
}
pub(super) fn install(reg: &mut StubRegistry) {
    let mut random = [0u8; 16];
    // One key per installed guest runtime, matching the stdlib's per-process
    // execution seed. Never invent success if OS randomness unavailable.
    let key = getrandom::fill(&mut random).ok().map(|_| {
        [
            u64::from_le_bytes(random[..8].try_into().unwrap()),
            u64::from_le_bytes(random[8..].try_into().unwrap()),
        ]
    });
    install_with_key(reg, key);
}

#[cfg(test)]
mod tests {
    use super::*;
    const KEY: Key = [0x0706050403020100, 0x0f0e0d0c0b0a0908];
    #[test]
    fn swift_siphash13_reference_vectors_and_incremental_tail() {
        // Swift stdlib validation-test/stdlib/SipHash.swift, reference C vectors.
        for (n, result) in [
            (0, 0xabac0158050fc4dc),
            (1, 0xc9f49bf37d57ca93),
            (7, 0xd3927d989bb11140),
            (8, 0x369095118d299a8e),
            (15, 0xd320d86d2a519956),
            (63, 0x9d199062b7bbb3a8),
        ] {
            let data = (0..n as u8).collect::<Vec<_>>();
            let mut h = Hasher::new(KEY);
            h.append(&data);
            assert_eq!(h.finalize(), result);
            let mut h = Hasher::new(KEY);
            for chunk in data.chunks(3) {
                h.append(chunk);
            }
            assert_eq!(h.finalize(), result);
        }
        let data = vec![42u8; 300];
        let mut a = Hasher::new(KEY);
        a.append(&data);
        let mut b = Hasher::new(KEY);
        for chunk in data.chunks(5) {
            b.append(chunk);
        }
        assert_eq!(a.finalize(), b.finalize());
    }
    fn pair(s: &str) -> (u64, u64) {
        let mut bytes = [0u8; 16];
        bytes[..s.len()].copy_from_slice(s.as_bytes());
        bytes[15] = (if s.is_ascii() { 0xe0 } else { 0xa0 }) | s.len() as u8;
        (
            u64::from_le_bytes(bytes[..8].try_into().unwrap()),
            u64::from_le_bytes(bytes[8..].try_into().unwrap()),
        )
    }
    #[test]
    fn actual_swift_abi_registers_seed_and_string_nfc() {
        let mut reg = StubRegistry::with_builtins();
        install_with_key(&mut reg, Some(KEY));
        let mut m = GuestMemory::new();
        m.map_region(0x10000, 0x1000);
        let addr = 0x10100;
        m.write_u64(addr + BYTES as u64, 0xdead).unwrap();
        let mut registers = [0u64; 31];
        registers[8] = addr;
        registers[20] = addr;
        let seed = 0x0123456789abcdef;
        assert_eq!(
            reg.dispatch_fp(
                "_$ss6HasherV5_seedABSi_tcfC",
                [seed, 0, 0, 0, 0, 0, 0, 0],
                [0; 8],
                0,
                0,
                0,
                registers,
                &mut m
            ),
            Some(StubOutcome::Return(0))
        );
        assert_eq!(m.read_u64(addr).unwrap(), 0);
        assert_eq!(
            m.read_u64(addr + 8).unwrap(),
            0x736f6d6570736575 ^ KEY[0] ^ seed
        );
        assert_eq!(m.read_u64(addr + BYTES as u64).unwrap(), 0xdead);
        let (lo, hi) = pair("e\u{301}");
        assert_eq!(
            reg.dispatch_fp(
                "_$sSS4hash4intoys6HasherVz_tF",
                [addr, lo, hi, 0, 0, 0, 0, 0],
                [0; 8],
                0,
                0,
                0,
                registers,
                &mut m
            ),
            Some(StubOutcome::Return(0))
        );
        let mut expect = Hasher::seeded(KEY, seed);
        expect.append("\u{e9}".as_bytes());
        expect.append(&[0xff]);
        let hash = expect.finalize();
        assert_eq!(
            reg.dispatch_fp(
                "_$ss6HasherV9_finalizeSiyF",
                [0; 8],
                [0; 8],
                0,
                0,
                0,
                registers,
                &mut m
            ),
            Some(StubOutcome::Return(hash))
        );
        let mut h = Hasher::seeded(KEY, seed);
        h.append_string("\u{e9}");
        assert_eq!(h.finalize(), hash);
        assert_eq!(m.read_u64(addr + BYTES as u64).unwrap(), 0xdead);
        let native = "a longer native string";
        m.write_bytes(0x10420, native.as_bytes()).unwrap();
        assert_eq!(
            string(
                &m,
                (0xd000000000000000 | native.len() as u64),
                0x8000000000010400
            )
            .as_deref(),
            Some(native)
        );
        assert!(string(&m, 0, 0).is_none());
        assert!(string(&m, 0xd000000000000010, 0x8000000000000001).is_none());
    }
}
