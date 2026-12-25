//! Bounded NSString/NSData public adapters. No knowledge of app data formats.
use super::{bundle_file_manager, FrameworkState};
use std::borrow::Cow;
use std::collections::HashMap;
use wineglass_runtime::memory::PAGE_SIZE;
use wineglass_runtime::{stubs::StubArgs, GuestMemory};

const MAX_TEXT: usize = 1024 * 1024;
const MAX_BYTE_VIEWS: usize = 4096;
const MAX_BYTE_MAPPINGS: u64 = 64 * 1024 * 1024;

// Public NSStringEncoding values used by the supported conversions.
const ASCII: u64 = 1;
const UTF8: u64 = 4;
const ISO_LATIN_1: u64 = 5;

fn string_value<'a>(
    state: &'a FrameworkState,
    object: u64,
    args: &StubArgs,
    memory: &GuestMemory,
) -> Option<Cow<'a, str>> {
    if let Some(class) = state.objc.object_class(object) {
        if !state.objc.is_subclass_of(class, "NSString") {
            return None;
        }
        let text = state.get_string(object)?;
        return (text.len() <= MAX_TEXT).then_some(Cow::Borrowed(text));
    }
    // Reuse the validated, bounded bridge for guest constant CFStrings. Do
    // not treat arbitrary object pointers as C strings.
    constant_cfstring(args, memory, object)
        .map(Cow::Owned)
        .or_else(|| bundle_file_manager::path_string(state, args, memory, object))
}

/// Decode a real bounded NUL-terminated guest C string using NSStringEncoding.
pub(super) fn decode_cstring(memory: &GuestMemory, ptr: u64, encoding: u64) -> Option<String> {
    if ptr == 0 {
        return None;
    }
    let mut bytes = Vec::new();
    for i in 0..=MAX_TEXT {
        let b = memory.read_u8(ptr.checked_add(i as u64)?).ok()?;
        if b == 0 {
            return match encoding {
                UTF8 => String::from_utf8(bytes).ok(),
                ASCII if bytes.is_ascii() => String::from_utf8(bytes).ok(),
                ISO_LATIN_1 => Some(bytes.into_iter().map(char::from).collect()),
                _ => None,
            };
        }
        bytes.push(b);
    }
    None
}

pub(super) fn string_range(
    state: &FrameworkState,
    args: &StubArgs,
    memory: &GuestMemory,
) -> (u64, u64) {
    let not_found = (i64::MAX as u64, 0);
    let Some(haystack) = string_value(state, args.args[0], args, memory) else {
        return not_found;
    };
    let Some(needle) = string_value(state, args.args[2], args, memory) else {
        return not_found;
    };
    let Some(at) = haystack.find(needle.as_ref()) else {
        return not_found;
    };
    (
        haystack[..at].encode_utf16().count() as u64,
        needle.encode_utf16().count() as u64,
    )
}

pub(super) fn string_length(
    state: &FrameworkState,
    args: &StubArgs,
    memory: &GuestMemory,
) -> Option<usize> {
    Some(
        string_value(state, args.args[0], args, memory)?
            .encode_utf16()
            .count(),
    )
}

pub(super) fn cstring_with_encoding(
    state: &mut FrameworkState,
    args: &StubArgs,
    memory: &mut GuestMemory,
) -> Option<u64> {
    let text = string_value(state, args.args[0], args, memory)?.into_owned();
    let encoding = args.args[2];
    if encoding == UTF8 || (matches!(encoding, ASCII | ISO_LATIN_1) && text.is_ascii()) {
        state.c_strings.get(&text, memory)
    } else {
        None
    }
}

pub(super) fn decode_data(state: &FrameworkState, data: u64, encoding: u64) -> Option<String> {
    let bytes = state.data_blobs.get(&data)?;
    if bytes.len() > MAX_TEXT {
        return None;
    }
    match encoding {
        UTF8 => String::from_utf8(bytes.clone()).ok(),
        ASCII if bytes.is_ascii() => String::from_utf8(bytes.clone()).ok(),
        ISO_LATIN_1 => Some(bytes.iter().copied().map(char::from).collect()),
        _ => None,
    }
}

pub(super) fn encode_base64(state: &FrameworkState, data: u64, options: u64) -> Option<String> {
    use base64::{engine::general_purpose::STANDARD, Engine as _};
    if options & !0x33 != 0 || options & 3 == 3 {
        return None;
    }
    let bytes = state.data_blobs.get(&data)?;
    if bytes.len() > MAX_TEXT {
        return None;
    }
    let encoded = STANDARD.encode(bytes);
    if std::env::var_os("WINEGLASS_CRYPTO_TRACE").is_some() {
        eprintln!(
            "[foundation] base64 encode input_len={} output_len={}",
            bytes.len(),
            encoded.len()
        );
    }
    let width = match options & 3 {
        1 => 64,
        2 => 76,
        _ => return Some(encoded),
    };
    let separator = match options & 0x30 {
        0x10 => "\r",
        0x20 => "\n",
        _ => "\r\n",
    };
    let mut out = String::new();
    for (i, line) in encoded.as_bytes().chunks(width).enumerate() {
        if i > 0 {
            out.push_str(separator)
        }
        out.push_str(std::str::from_utf8(line).ok()?);
    }
    Some(out)
}
pub(super) fn decode_base64(
    state: &FrameworkState,
    args: &StubArgs,
    memory: &GuestMemory,
    options: u64,
) -> Option<Vec<u8>> {
    use base64::{engine::general_purpose::STANDARD, Engine as _};
    if options & !1 != 0 {
        return None;
    }
    let value = string_value(state, args.args[2], args, memory);
    if std::env::var_os("WINEGLASS_CRYPTO_TRACE").is_some() {
        eprintln!(
            "[foundation] base64 decode string_len={:?}",
            value.as_ref().map(|s| s.len())
        );
    }
    let value = value?;
    let result = if options == 0 {
        STANDARD.decode(value.as_bytes()).ok()
    } else {
        let cleaned: Vec<u8> = value
            .bytes()
            .filter(|v| v.is_ascii_alphanumeric() || matches!(v, b'+' | b'/' | b'='))
            .collect();
        STANDARD.decode(cleaned).ok()
    };
    if std::env::var_os("WINEGLASS_CRYPTO_TRACE").is_some() {
        eprintln!(
            "[foundation] base64 decode output_len={:?}",
            result.as_ref().map(|v| v.len())
        );
    }
    result
}
pub(super) fn copy_string(
    state: &mut FrameworkState,
    args: &StubArgs,
    memory: &GuestMemory,
) -> u64 {
    let Some(text) = string_value(state, args.args[2], args, memory).map(Cow::into_owned) else {
        return 0;
    };
    state.ns_string(text)
}

pub(super) fn encode_string(
    state: &mut FrameworkState,
    args: &StubArgs,
    memory: &GuestMemory,
) -> u64 {
    let Some(text) = string_value(state, args.args[0], args, memory) else {
        return 0;
    };
    let bytes = match args.args[2] {
        UTF8 => Some(text.as_bytes().to_vec()),
        ASCII if text.is_ascii() => Some(text.as_bytes().to_vec()),
        ISO_LATIN_1 => text
            .chars()
            .map(|ch| u8::try_from(u32::from(ch)).ok())
            .collect(),
        _ => None,
    };
    let Some(bytes) = bytes else { return 0 };
    let data = state.objc.alloc_object("NSData");
    state.data_blobs.insert(data, bytes);
    data
}

/// Copy actual bytes to an ARM64 guest buffer. For NSData getBytes:length:
/// the length is an upper bound; getBytes:range: takes an NSRange pair and
/// raises NSRangeException if the range does not fit. No zero padding.
pub(super) fn get_bytes(
    state: &mut FrameworkState,
    args: &StubArgs,
    memory: &mut GuestMemory,
    sel: &str,
) -> super::StubOutcome {
    use super::StubOutcome;
    let (object, dest) = (args.args[0], args.args[2]);
    let Some(bytes) = state.data_blobs.get(&object) else {
        eprintln!("[foundation] NSData byte copy from unknown backing");
        return StubOutcome::Exit(134);
    };
    let size = bytes.len() as u64;
    let (start, len) = match sel {
        "getBytes:" => (0, size),
        "getBytes:length:" => (0, args.args[3].min(size)),
        "getBytes:range:" => {
            let (start, len) = (args.args[3], args.args[4]);
            if start > size || len > size - start {
                let name = state.ns_string("NSRangeException".into());
                let reason = state.ns_string(format!(
                    "NSData range ({start}, {len}) exceeds length {size}"
                ));
                let object = state.objc.alloc_object("NSException");
                state.exceptions.insert(object, (name, reason, 0));
                return StubOutcome::ObjcThrow {
                    object,
                    class: "NSException".into(),
                };
            }
            (start, len)
        }
        _ => return StubOutcome::Exit(134),
    };
    if len == 0 {
        return StubOutcome::Return(0);
    }
    if dest == 0
        || !memory.is_mapped(dest, len)
        || memory
            .write_bytes(dest, &bytes[start as usize..(start + len) as usize])
            .is_err()
    {
        eprintln!("[foundation] NSData byte copy invalid guest destination (length={len})");
        return StubOutcome::Exit(134);
    }
    StubOutcome::Return(0)
}

/// Stable guest addresses for immutable NSData values. Objects currently live
/// until the guest closes; releasing or reusing addresses early would break
/// the public bytes pointer contract. Runtime memory and mappings are capped.
#[derive(Debug, Clone, Default)]
pub(super) struct ByteViews {
    address: HashMap<u64, u64>,
    mapped: u64,
}

impl ByteViews {
    pub(super) fn address(&mut self, data: u64, bytes: &[u8], memory: &mut GuestMemory) -> u64 {
        if bytes.is_empty() {
            return 0;
        }
        if let Some(&address) = self.address.get(&data) {
            return address;
        }
        let needed = (bytes.len() as u64).saturating_add(PAGE_SIZE - 1) & !(PAGE_SIZE - 1);
        let Some(total) = self.mapped.checked_add(needed) else {
            return 0;
        };
        if self.address.len() >= MAX_BYTE_VIEWS || total > MAX_BYTE_MAPPINGS {
            return 0;
        }
        let Some(address) = memory.allocate_scratch(needed) else {
            return 0;
        };
        if memory.write_bytes(address, bytes).is_err() {
            memory.release_scratch(address);
            return 0;
        }
        self.mapped = total;
        self.address.insert(data, address);
        address
    }
}

/// Clang's mapped 64-bit, 8-bit constant CFString layout. Validate both
/// the loader-resolved class import and the flags before reading bytes.
/// Empty constants are valid NSStrings (unlike empty filesystem paths).
pub(super) fn constant_cfstring(
    args: &StubArgs,
    memory: &GuestMemory,
    object: u64,
) -> Option<String> {
    if object == 0 {
        return None;
    }
    let isa = super::mask48(memory.read_u64(object).ok()?);
    if args.addr_names.get(&isa)?.trim_start_matches('_') != "CFConstantStringClassReference" {
        return None;
    }
    if memory.read_u64(object.checked_add(8)?).ok()? != 0x7c8 {
        return None;
    }
    let ptr = super::mask48(memory.read_u64(object.checked_add(16)?).ok()?);
    let len = memory.read_u64(object.checked_add(24)?).ok()?;
    if ptr == 0 || len > MAX_TEXT as u64 {
        return None;
    }
    if len == 0 && memory.read_bytes(ptr, 1).ok()?.as_slice() != [0] {
        return None;
    }
    String::from_utf8(memory.read_bytes(ptr, len as usize).ok()?).ok()
}

pub(super) fn constant_utf8_string(
    state: &mut FrameworkState,
    args: &StubArgs,
    memory: &mut GuestMemory,
    object: u64,
) -> Option<u64> {
    let text = constant_cfstring(args, memory, object)?;
    state.c_strings.get(&text, memory)
}

#[cfg(test)]
mod cstring_tests {
    use super::*;
    #[test]
    fn nsdata_get_bytes_copies_actual_data_and_preflights_ranges() {
        use super::super::StubOutcome;
        let mut g = FrameworkState::new();
        let mut m = GuestMemory::new();
        m.map_region(0x1000, 0x1000);
        let obj = g.objc.alloc_object("NSData");
        g.data_blobs.insert(obj, vec![0, 0xff, 0x80, 0x7f]);
        let mut a = StubArgs {
            name: "objc_msgSend",
            args: [obj, 0, 0x1100, 2, 0, 0, 0, 0],
            fp: [0; 8],
            call_site: 0,
            guest_pc: 0,
            on_main_thread: true,
            sp: 0,
            all_regs: [0; 31],
            addr_names: Default::default(),
        };
        m.write_bytes(0x1100, &[0x55; 8]).unwrap();
        assert_eq!(
            get_bytes(&mut g, &a, &mut m, "getBytes:length:"),
            StubOutcome::Return(0)
        );
        assert_eq!(
            m.read_bytes(0x1100, 8).unwrap(),
            [0, 0xff, 0x55, 0x55, 0x55, 0x55, 0x55, 0x55]
        );
        a.args[3] = u64::MAX;
        assert_eq!(
            get_bytes(&mut g, &a, &mut m, "getBytes:length:"),
            StubOutcome::Return(0)
        );
        assert_eq!(
            m.read_bytes(0x1100, 8).unwrap(),
            [0, 0xff, 0x80, 0x7f, 0x55, 0x55, 0x55, 0x55]
        );
        a.args[2] = 0x1104;
        a.args[3] = 1;
        a.args[4] = 2;
        assert_eq!(
            get_bytes(&mut g, &a, &mut m, "getBytes:range:"),
            StubOutcome::Return(0)
        );
        assert_eq!(m.read_bytes(0x1104, 4).unwrap(), [0xff, 0x80, 0x55, 0x55]);
        let snapshot = m.read_bytes(0x1100, 8).unwrap();
        a.args[3] = u64::MAX;
        a.args[4] = 4;
        let StubOutcome::ObjcThrow { object, class } =
            get_bytes(&mut g, &a, &mut m, "getBytes:range:")
        else {
            panic!("expected NSRangeException");
        };
        assert_eq!(class, "NSException");
        assert_eq!(
            g.get_string(g.exceptions[&object].0),
            Some("NSRangeException")
        );
        assert_eq!(m.read_bytes(0x1100, 8).unwrap(), snapshot);
        a.args[2] = 0;
        a.args[3] = 4;
        a.args[4] = 0;
        assert_eq!(
            get_bytes(&mut g, &a, &mut m, "getBytes:range:"),
            StubOutcome::Return(0)
        );
        a.args[2] = 0x1fff;
        a.args[3] = 4;
        m.write_bytes(0x1fff, &[0x99]).unwrap();
        assert_eq!(
            get_bytes(&mut g, &a, &mut m, "getBytes:length:"),
            StubOutcome::Exit(134)
        );
        assert_eq!(m.read_u8(0x1fff).unwrap(), 0x99);
    }

    #[test]
    fn cstring_decoding_is_bounded_strict_and_encoding_aware() {
        let mut m = GuestMemory::new();
        m.map_region(0x1000, 0x1000);
        m.write_bytes(0x1000, b"caf\xc3\xa9\0").unwrap();
        assert_eq!(decode_cstring(&m, 0x1000, UTF8).as_deref(), Some("café"));
        assert!(decode_cstring(&m, 0x1000, ASCII).is_none());
        m.write_bytes(0x1010, b"caf\xe9\0").unwrap();
        assert!(decode_cstring(&m, 0x1010, UTF8).is_none());
        assert_eq!(
            decode_cstring(&m, 0x1010, ISO_LATIN_1).as_deref(),
            Some("café")
        );
        assert!(decode_cstring(&m, 0, UTF8).is_none());
    }
}
