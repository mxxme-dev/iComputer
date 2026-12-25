//! Scoped Foundation StringProtocol.replacingOccurrences implementation for
//! native Swift String operands, ASCII text, default options and full range.
//! Exact non-overlapping replacements; unsupported generic operands, Unicode
//! comparison semantics or range/options fail explicitly rather than fabricate
//! a replacement. Outputs use verified small/large immutable String ABI.
use super::{stub_handler, GuestMemory, StubOutcome, StubRegistry};
use std::collections::HashMap;
use wineglass_runtime::stubs::StubArgs;
const SYMBOL: &str = "$sSy10FoundationE20replacingOccurrences2of4with7options5rangeSSqd___qd_0_So22NSStringCompareOptionsVSnySS5IndexVGSgtSyRd__SyRd_0_r0_lF";
const MAX_LEN: usize = 4096;

fn replace(text: &str, target: &str, replacement: &str) -> Option<String> {
    if !text.is_ascii()
        || !target.is_ascii()
        || !replacement.is_ascii()
        || target.is_empty()
        || [text, target, replacement]
            .iter()
            .any(|s| s.len() > MAX_LEN)
    {
        return None;
    }
    let matches = text.matches(target).count();
    let len = text
        .len()
        .checked_sub(matches.checked_mul(target.len())?)?
        .checked_add(matches.checked_mul(replacement.len())?)?;
    if len > MAX_LEN {
        return None;
    }
    Some(text.replace(target, replacement))
}

fn indirect(mem: &GuestMemory, addr: u64) -> Option<String> {
    if addr == 0 {
        return None;
    }
    super::swift_url::string_pair(
        mem,
        mem.read_u64(addr).ok()?,
        mem.read_u64(addr.checked_add(8)?).ok()?,
    )
}

fn input(a: &StubArgs, mem: &GuestMemory) -> Option<String> {
    // Actual call has options=0 in x2, full range represented by nil
    // Optional<Range<String.Index>> in x3..x5, and two String generic metadata
    // arguments in x6/x7. Resolve their actual imported metadata identity.
    if a.args[2..6] != [0, 0, 0, 1]
        || a.args[6] == 0
        || a.args[6] != a.args[7]
        || !a
            .addr_names
            .get(&a.args[6])
            .is_some_and(|name| name.trim_start_matches('_') == "$sSSN")
    {
        return None;
    }
    let text = indirect(mem, a.all_regs[20])?;
    let target = indirect(mem, a.args[0])?;
    let replacement = indirect(mem, a.args[1])?;
    replace(&text, &target, &replacement)
}

#[derive(Default)]
struct Strings(HashMap<String, (u64, u64)>);
impl Strings {
    fn encode(&mut self, mem: &mut GuestMemory, text: String) -> Option<(u64, u64)> {
        if let Some(pair) = super::encode_swift_small_string(&text) {
            return Some(pair);
        }
        if let Some(&pair) = self.0.get(&text) {
            return Some(pair);
        }
        if self.0.len() >= 1024 {
            return None;
        }
        let base = mem.allocate_scratch(32 + text.len() as u64 + 1)?;
        mem.write_bytes(base + 32, text.as_bytes()).ok()?;
        mem.write_bytes(base + 32 + text.len() as u64, &[0]).ok()?;
        let pair = (
            0xd000_0000_0000_0000 | text.len() as u64,
            0x8000_0000_0000_0000 | base,
        );
        self.0.insert(text, pair);
        Some(pair)
    }
}

fn lowercase(mem: &GuestMemory, first: u64, second: u64) -> Option<String> {
    // Swift String.lowercased() uses locale-independent Unicode lowercase.
    // Rust str::to_lowercase includes contextual final sigma and multi-scalar
    // case mappings; unlike per-character ASCII folding, preserve them.
    let text = super::swift_url::string_pair(mem, first, second)?;
    if text.len() > MAX_LEN {
        return None;
    }
    let result = text.to_lowercase();
    (result.len() <= MAX_LEN).then_some(result)
}
pub(super) fn install(reg: &mut StubRegistry) {
    let mut strings = Strings::default();
    reg.register(SYMBOL,stub_handler(move |a,mem,_| {
        let Some(pair)=input(a,mem).and_then(|text|strings.encode(mem,text)) else {
            eprintln!("[wineglass:swift] unsupported replacingOccurrences operands, options, range, or output size");
            return StubOutcome::Exit(134);
        };
        StubOutcome::Return2(pair.0,pair.1)
    }));
    let mut strings = super::swift_immutable_strings::Cache::default();
    reg.register(
        "$sSS10lowercasedSSyF",
        stub_handler(move |a, m, _| {
            let Some((lo, hi)) =
                lowercase(m, a.args[0], a.args[1]).and_then(|text| strings.encode(m, &text))
            else {
                eprintln!("[wineglass:swift] unsupported String.lowercased value layout or length");
                return StubOutcome::Exit(134);
            };
            StubOutcome::Return2(lo, hi)
        }),
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn swift_lowercase_preserves_unicode_context_and_canonical_return() {
        let mut m = GuestMemory::new();
        let mut strings = super::super::swift_immutable_strings::Cache::default();
        for (src, want) in [
            ("A1B2C3D4", "a1b2c3d4"),
            ("ΟΣ", "ος"),
            ("İ", "i\u{307}"),
            ("ABCDEFGHIJKLMNOPQRSTUVWXYZ", "abcdefghijklmnopqrstuvwxyz"),
        ] {
            let (lo, hi) = strings.encode(&mut m, src).unwrap();
            let text = lowercase(&m, lo, hi).unwrap();
            assert_eq!(text, want);
            let mut r = StubRegistry::with_builtins();
            install(&mut r);
            let Some(StubOutcome::Return2(a, b)) = r.dispatch(
                "_$sSS10lowercasedSSyF",
                [lo, hi, 0, 0, 0, 0, 0, 0],
                0,
                0,
                0,
                &mut m,
            ) else {
                panic!("lowercase import")
            };
            assert_eq!(
                super::super::swift_url::string_pair(&m, a, b).as_deref(),
                Some(want)
            );
        }
    }
    #[test]
    fn lowercase_rejects_unmapped_string_layout() {
        let mut m = GuestMemory::new();
        let mut r = StubRegistry::with_builtins();
        install(&mut r);
        assert!(lowercase(&m, 0xdeadbeef, 0x100).is_none());
        assert_eq!(
            r.dispatch(
                "_$sSS10lowercasedSSyF",
                [0xdeadbeef, 0x100, 0, 0, 0, 0, 0, 0],
                0,
                0,
                0,
                &mut m
            ),
            Some(StubOutcome::Exit(134))
        );
    }
    #[test]
    fn literal_replacement_is_exact_and_bounded() {
        assert_eq!(replace("a:b:c", ":", "_").as_deref(), Some("a_b_c"));
        assert_eq!(replace("aaaa", "aa", "b").as_deref(), Some("bb"));
        assert_eq!(replace("a:b", ":", "").as_deref(), Some("ab"));
        assert!(replace("text", "", "x").is_none());
        assert!(replace("é", ":", "_").is_none());
        assert!(replace(&"a".repeat(4096), "a", "bb").is_none());
    }
    #[test]
    fn actual_swift_abi_and_metadata_identity() {
        let mut m = GuestMemory::new();
        m.map_region(0x10000, 0x1000);
        let mut strings = Strings::default();
        for (addr, text) in [
            (0x10000, "1:abcdefghijk:1234567890"),
            (0x10020, ":"),
            (0x10040, "_"),
        ] {
            let pair = strings.encode(&mut m, text.into()).unwrap();
            m.write_u64(addr, pair.0).unwrap();
            m.write_u64(addr + 8, pair.1).unwrap();
        }
        let mut regs = [0u64; 31];
        regs[20] = 0x10000;
        let mut a = StubArgs {
            name: SYMBOL,
            args: [0x10020, 0x10040, 0, 0, 0, 1, 0x7f000000, 0x7f000000],
            fp: [0; 8],
            call_site: 0,
            guest_pc: 0,
            on_main_thread: true,
            sp: 0,
            all_regs: regs,
            addr_names: std::sync::Arc::new(HashMap::from([(0x7f000000, "_$sSSN".into())])),
        };
        let result = input(&a, &m).unwrap();
        assert_eq!(result, "1_abcdefghijk_1234567890");
        let pair = strings.encode(&mut m, result.clone()).unwrap();
        assert_eq!(
            super::super::decode_swift_string_pair(pair.0, pair.1, &m),
            result
        );
        assert_eq!(strings.encode(&mut m, result).unwrap(), pair);
        a.args[2] = 1;
        assert!(input(&a, &m).is_none());
        a.args[2] = 0;
        a.args[5] = 0;
        assert!(input(&a, &m).is_none());
        a.args[5] = 1;
        a.args[7] = 0;
        assert!(input(&a, &m).is_none());
    }
}
