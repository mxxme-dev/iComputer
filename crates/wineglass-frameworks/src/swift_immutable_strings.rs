//! Canonical Swift small and immortal contiguous UTF-8 strings. The immutable
//! backing allocations live for the guest process and are bounded/deduplicated.
use super::{encode_swift_small_string, GuestMemory};
use std::collections::HashMap;
#[derive(Debug, Default, Clone)]
pub(super) struct Cache {
    values: HashMap<String, (u64, u64)>,
    bytes: u64,
}
impl Cache {
    pub(super) fn encode(&mut self, mem: &mut GuestMemory, text: &str) -> Option<(u64, u64)> {
        if let Some(p) = encode_swift_small_string(text) {
            return Some(p);
        }
        if let Some(&p) = self.values.get(text) {
            return Some(p);
        }
        let len = text.len() as u64;
        if len > 1024 * 1024 || self.values.len() >= 4096 {
            return None;
        }
        let allocation = (len + 33 + 4095) & !4095;
        if self.bytes.checked_add(allocation)? > 64 * 1024 * 1024 {
            return None;
        }
        let base = mem.allocate_scratch(len + 33)?;
        mem.write_bytes(base + 32, text.as_bytes()).ok()?;
        mem.write_bytes(base + 32 + len, &[0]).ok()?;
        // Swift CountAndFlags(immortalCount:isASCII) sets ASCII+NFC only
        // for ASCII, tail-allocated for both; discriminator is immortal.
        let pair = (
            (if text.is_ascii() {
                0xd000000000000000
            } else {
                0x1000000000000000
            }) | len,
            0x8000000000000000 | base,
        );
        self.bytes += allocation;
        self.values.insert(text.to_owned(), pair);
        Some(pair)
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn canonical_unicode_and_stable_immortal_storage() {
        let mut m = GuestMemory::new();
        let mut c = Cache::default();
        let p = c.encode(&mut m, "é").unwrap();
        assert_eq!(p.1 >> 60, 0xa);
        let text = "é0123456789abcdefghijk";
        let p = c.encode(&mut m, text).unwrap();
        assert_eq!(p.0 >> 60, 1);
        assert_eq!(p.1 >> 60, 8);
        assert_eq!(super::super::decode_swift_string_pair(p.0, p.1, &m), text);
        assert_eq!(c.encode(&mut m, text), Some(p));
        let ascii = "abcdefghijklmnopq";
        let q = c.encode(&mut m, ascii).unwrap();
        assert_eq!(q.0 >> 60, 0xd);
        assert_eq!(super::super::decode_swift_string_pair(q.0, q.1, &m), ascii);
    }
}
