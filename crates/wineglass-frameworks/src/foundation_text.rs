//! Bounded Foundation text/collection adapters. Only real stored objects,
//! known selectors and the supported comparison options are evaluated.
use super::{bundle_file_manager::path_string, FrameworkState};
use icu_properties::{props::GeneralCategory, CodePointMapData};
use std::{cmp::Ordering, collections::HashMap};
use wineglass_runtime::{
    stubs::{StubArgs, StubOutcome},
    GuestMemory,
};

const MAX_SETS: usize = 4096;
const MAX_EXTRA: usize = 4096;
const MAX_COLLECTION: usize = 32 * 1024;
const MAX_TEXT: usize = 2 * 1024 * 1024;
const NOT_FOUND: u64 = i64::MAX as u64;
const CASE_INSENSITIVE: u64 = 1;
const LITERAL: u64 = 2;
const NUMERIC: u64 = 64;
const FORCED_ORDERING: u64 = 512;

#[derive(Clone, Debug)]
enum CharacterSetKind {
    Alphanumeric,
    DecimalDigit,
    WhitespaceAndNewline,
}
#[derive(Clone, Debug)]
struct CharacterSet {
    kind: CharacterSetKind,
    inverted: bool,
    overrides: HashMap<char, bool>,
}
impl CharacterSet {
    fn contains(&self, c: char) -> bool {
        if let Some(value) = self.overrides.get(&c) {
            return *value;
        }
        // Alphanumeric is exactly the Unicode Letter, Mark and Number general-category union.
        let category = CodePointMapData::<GeneralCategory>::new().get(c);
        let member = match self.kind {
            CharacterSetKind::DecimalDigit => category == GeneralCategory::DecimalNumber,
            CharacterSetKind::WhitespaceAndNewline => c.is_whitespace(),
            CharacterSetKind::Alphanumeric => matches!(
                category,
                GeneralCategory::UppercaseLetter
                    | GeneralCategory::LowercaseLetter
                    | GeneralCategory::TitlecaseLetter
                    | GeneralCategory::ModifierLetter
                    | GeneralCategory::OtherLetter
                    | GeneralCategory::NonspacingMark
                    | GeneralCategory::EnclosingMark
                    | GeneralCategory::SpacingMark
                    | GeneralCategory::DecimalNumber
                    | GeneralCategory::LetterNumber
                    | GeneralCategory::OtherNumber
            ),
        };
        member ^ self.inverted
    }
    fn inverted(&self) -> Self {
        Self {
            kind: self.kind.clone(),
            inverted: !self.inverted,
            overrides: self.overrides.iter().map(|(&c, &v)| (c, !v)).collect(),
        }
    }
}

#[derive(Clone, Debug, Default)]
pub(super) struct Sets(HashMap<u64, CharacterSet>, HashMap<u64, Scanner>);

#[derive(Clone, Debug)]
struct Scanner {
    text: String,
    offset: usize,
    skip: Option<CharacterSet>,
    case_sensitive: bool,
}
fn standard_set(kind: CharacterSetKind) -> CharacterSet {
    CharacterSet {
        kind,
        inverted: false,
        overrides: HashMap::new(),
    }
}
fn new_set(g: &mut FrameworkState, cls: &str, data: CharacterSet) -> u64 {
    if g.character_sets.0.len() >= MAX_SETS {
        return 0;
    }
    let id = g.objc.alloc_object(cls);
    g.character_sets.0.insert(id, data);
    id
}
pub(super) fn class_message(g: &mut FrameworkState, cls: &str, sel: &str) -> Option<StubOutcome> {
    if !matches!(cls, "NSCharacterSet" | "NSMutableCharacterSet") {
        return None;
    }
    let kind = match sel {
        "alphanumericCharacterSet" => CharacterSetKind::Alphanumeric,
        "decimalDigitCharacterSet" => CharacterSetKind::DecimalDigit,
        "whitespaceAndNewlineCharacterSet" => CharacterSetKind::WhitespaceAndNewline,
        _ => return None,
    };
    Some(StubOutcome::Return(new_set(g, cls, standard_set(kind))))
}
pub(super) fn scanner_class_message(
    g: &mut FrameworkState,
    cls: &str,
    sel: &str,
    a: &StubArgs,
    mem: &GuestMemory,
) -> Option<StubOutcome> {
    if cls != "NSScanner" || sel != "scannerWithString:" {
        return None;
    }
    let text = path_string(g, a, mem, a.args[2])?.into_owned();
    if text.len() > MAX_TEXT || g.character_sets.1.len() >= MAX_SETS {
        return None;
    }
    let id = g.objc.alloc_object("NSScanner");
    g.character_sets.1.insert(
        id,
        Scanner {
            text,
            offset: 0,
            skip: Some(standard_set(CharacterSetKind::WhitespaceAndNewline)),
            case_sensitive: false,
        },
    );
    Some(StubOutcome::Return(id))
}
// ARM64 NSInteger is signed 64-bit. Overflow still consumes the complete
// representation and returns the appropriate bound (Apple NSScanner contract).
fn scan_number(text: &str, hex: bool) -> Option<(usize, u64)> {
    let bytes = text.as_bytes();
    let (prefix, negative) = if hex {
        (
            usize::from(bytes.starts_with(b"0x") || bytes.starts_with(b"0X")) * 2,
            false,
        )
    } else {
        (
            usize::from(matches!(bytes.first(), Some(b'+' | b'-'))),
            bytes.first() == Some(&b'-'),
        )
    };
    let limit = if hex {
        u64::MAX
    } else if negative {
        1u64 << 63
    } else {
        i64::MAX as u64
    };
    let radix = if hex { 16u64 } else { 10u64 };
    let mut count = 0;
    let mut value = 0u64;
    for &byte in &bytes[prefix..] {
        let digit = match byte {
            b'0'..=b'9' => (byte - b'0') as u64,
            b'a'..=b'f' if hex => (byte - b'a' + 10) as u64,
            b'A'..=b'F' if hex => (byte - b'A' + 10) as u64,
            _ => break,
        };
        value = value.saturating_mul(radix).saturating_add(digit).min(limit);
        count += 1;
    }
    if count == 0 {
        return None;
    }
    Some((
        prefix + count,
        if negative {
            value.wrapping_neg()
        } else {
            value
        },
    ))
}

pub(super) fn scanner_message(
    g: &mut FrameworkState,
    receiver: u64,
    sel: &str,
    a: &StubArgs,
    mem: &mut GuestMemory,
) -> Option<StubOutcome> {
    use StubOutcome::Return;
    let scanner = g.character_sets.1.get(&receiver)?;
    match sel {
        "setCharactersToBeSkipped:" => {
            let set = if a.args[2] == 0 {
                None
            } else {
                Some(g.character_sets.0.get(&a.args[2])?.clone())
            };
            g.character_sets.1.get_mut(&receiver)?.skip = set;
            Some(Return(0))
        }
        "setCaseSensitive:" => {
            g.character_sets.1.get_mut(&receiver)?.case_sensitive = a.args[2] != 0;
            Some(Return(0))
        }
        "caseSensitive" => Some(Return(u64::from(scanner.case_sensitive))),
        "scanLocation" => Some(Return(
            scanner.text[..scanner.offset].encode_utf16().count() as u64,
        )),
        "setScanLocation:" => {
            let mut utf16 = 0u64;
            let mut byte_offset = None;
            for (byte, ch) in scanner.text.char_indices() {
                if utf16 == a.args[2] {
                    byte_offset = Some(byte);
                    break;
                }
                utf16 += ch.len_utf16() as u64;
            }
            if byte_offset.is_none() && utf16 == a.args[2] {
                byte_offset = Some(scanner.text.len());
            }
            g.character_sets.1.get_mut(&receiver)?.offset = byte_offset?;
            Some(Return(0))
        }
        "scanCharactersFromSet:intoString:"
        | "scanString:intoString:"
        | "scanUpToString:intoString:"
        | "scanInteger:"
        | "scanHexLongLong:"
        | "isAtEnd" => {
            let rest = &scanner.text[scanner.offset..];
            let skipped: usize = if let Some(set) = &scanner.skip {
                rest.chars()
                    .take_while(|&ch| set.contains(ch))
                    .map(char::len_utf8)
                    .sum()
            } else {
                0
            };
            let start = scanner.offset + skipped;
            let rest = &scanner.text[start..];
            if sel == "isAtEnd" {
                return Some(Return(u64::from(rest.is_empty())));
            }
            if matches!(sel, "scanInteger:" | "scanHexLongLong:") {
                let Some((scanned, value)) = scan_number(rest, sel == "scanHexLongLong:") else {
                    return Some(Return(0));
                };
                if a.args[2] != 0 {
                    if !mem.is_mapped(a.args[2], 8) {
                        return None;
                    }
                    mem.write_u64(a.args[2], value).ok()?;
                }
                g.character_sets.1.get_mut(&receiver)?.offset = start + scanned;
                return Some(Return(1));
            }
            let scanned = if sel == "scanUpToString:intoString:" {
                let needle = path_string(g, a, mem, a.args[2])?;
                if needle.is_empty() {
                    return Some(Return(0));
                }
                if scanner.case_sensitive {
                    rest.find(&*needle).unwrap_or(rest.len())
                } else if needle.is_ascii() {
                    // An ASCII match cannot start in a UTF-8 continuation byte.
                    rest.as_bytes()
                        .windows(needle.len())
                        .position(|w| w.eq_ignore_ascii_case(needle.as_bytes()))
                        .unwrap_or(rest.len())
                } else {
                    return None;
                } // unsupported Unicode casefold/locale
            } else if sel == "scanCharactersFromSet:intoString:" {
                let set = g.character_sets.0.get(&a.args[2])?;
                rest.chars()
                    .take_while(|&ch| set.contains(ch))
                    .map(char::len_utf8)
                    .sum::<usize>()
            } else {
                let needle = path_string(g, a, mem, a.args[2])?;
                if needle.is_empty() {
                    return Some(Return(0));
                }
                let Some(candidate) = rest.get(..needle.len()) else {
                    return Some(Return(0));
                };
                // Exact literal matching and ASCII case-insensitive matching only.
                let found = if scanner.case_sensitive {
                    candidate == &*needle
                } else if candidate.is_ascii() && needle.is_ascii() {
                    candidate.eq_ignore_ascii_case(&needle)
                } else if candidate == &*needle {
                    true
                } else {
                    return None;
                };
                if found {
                    needle.len()
                } else {
                    0
                }
            };
            if scanned == 0 {
                return Some(Return(0));
            }
            let end = start + scanned;
            if a.args[3] != 0 {
                if !mem.is_mapped(a.args[3], 8) {
                    return None;
                }
                let text = scanner.text[start..end].to_owned();
                let object = g.ns_string(text);
                mem.write_u64(a.args[3], object).ok()?;
            }
            g.character_sets.1.get_mut(&receiver)?.offset = end;
            Some(Return(1))
        }
        _ => None,
    }
}

// Compare whole runs of ASCII digits by mathematical value without bounded integer parsing.
fn ascii_compare(mut lhs: &[u8], mut rhs: &[u8], options: u64) -> Ordering {
    while let (Some(&l), Some(&r)) = (lhs.first(), rhs.first()) {
        if options & NUMERIC != 0 && l.is_ascii_digit() && r.is_ascii_digit() {
            let ln = lhs.iter().take_while(|b| b.is_ascii_digit()).count();
            let rn = rhs.iter().take_while(|b| b.is_ascii_digit()).count();
            let a = &lhs[lhs[..ln].iter().take_while(|&&b| b == b'0').count()..ln];
            let b = &rhs[rhs[..rn].iter().take_while(|&&b| b == b'0').count()..rn];
            let cmp = a.len().cmp(&b.len()).then_with(|| a.cmp(b));
            if cmp != Ordering::Equal {
                return cmp;
            }
            lhs = &lhs[ln..];
            rhs = &rhs[rn..];
            continue;
        }
        let cmp = if options & CASE_INSENSITIVE != 0 {
            l.to_ascii_lowercase().cmp(&r.to_ascii_lowercase())
        } else {
            l.cmp(&r)
        };
        if cmp != Ordering::Equal {
            return cmp;
        }
        lhs = &lhs[1..];
        rhs = &rhs[1..];
    }
    lhs.len().cmp(&rhs.len())
}
fn compare(lhs: &str, rhs: &str, options: u64) -> Option<Ordering> {
    if options & !(CASE_INSENSITIVE | LITERAL | NUMERIC | FORCED_ORDERING) != 0 {
        return None;
    }
    if lhs.is_ascii() && rhs.is_ascii() {
        let cmp = ascii_compare(lhs.as_bytes(), rhs.as_bytes(), options);
        return Some(
            if cmp == Ordering::Equal && options & FORCED_ORDERING != 0 {
                lhs.cmp(rhs)
            } else {
                cmp
            },
        );
    }
    // Literal UTF-16 ordering is defined without locale collation.
    if options & (CASE_INSENSITIVE | NUMERIC) == 0 && options & LITERAL != 0 {
        return Some(lhs.encode_utf16().cmp(rhs.encode_utf16()));
    }
    None
}
fn comparison_result(cmp: Ordering) -> StubOutcome {
    StubOutcome::Return(match cmp {
        Ordering::Less => (-1i64) as u64,
        Ordering::Equal => 0,
        Ordering::Greater => 1,
    })
}
pub(super) fn message(
    g: &mut FrameworkState,
    receiver: u64,
    sel: &str,
    a: &StubArgs,
    mem: &GuestMemory,
) -> Option<StubOutcome> {
    use StubOutcome::{Return, Return2};
    match sel {
        "compare:"
        | "compare:options:"
        | "caseInsensitiveCompare:"
        | "localizedCompare:"
        | "localizedCaseInsensitiveCompare:" => {
            let lhs = path_string(g, a, mem, receiver)?;
            let rhs = path_string(g, a, mem, a.args[2])?;
            let options = match sel {
                "compare:options:" => a.args[3],
                "caseInsensitiveCompare:" | "localizedCaseInsensitiveCompare:" => CASE_INSENSITIVE,
                _ => 0,
            };
            Some(comparison_result(compare(&lhs, &rhs, options)?))
        }
        "addCharactersInString:" | "removeCharactersInString:"
            if g.objc.object_class(receiver) == Some("NSMutableCharacterSet") =>
        {
            let text = path_string(g, a, mem, a.args[2])?;
            let chars: Vec<char> = text.chars().take(MAX_EXTRA + 1).collect();
            if chars.len() > MAX_EXTRA {
                return None;
            }
            drop(text);
            let data = g.character_sets.0.get_mut(&receiver)?;
            if data.overrides.len().saturating_add(chars.len()) > MAX_EXTRA {
                return None;
            }
            let include = sel == "addCharactersInString:";
            data.overrides
                .extend(chars.into_iter().map(|c| (c, include)));
            Some(Return(0))
        }
        "invertedSet" => {
            let data = g.character_sets.0.get(&receiver)?.inverted();
            Some(Return(new_set(g, "NSCharacterSet", data)))
        }
        "characterIsMember:" | "longCharacterIsMember:" => {
            let data = g.character_sets.0.get(&receiver)?;
            let v = if sel == "characterIsMember:" {
                a.args[2] as u16 as u32
            } else {
                a.args[2] as u32
            };
            let found = char::from_u32(v).map_or(data.inverted, |c| data.contains(c));
            Some(Return(u64::from(found)))
        }
        "rangeOfCharacterFromSet:" => {
            let data = g.character_sets.0.get(&a.args[2])?;
            let text = path_string(g, a, mem, receiver)?;
            if text.len() > MAX_TEXT {
                return None;
            }
            let mut offset = 0u64;
            for c in text.chars() {
                let width = c.len_utf16() as u64;
                if data.contains(c) {
                    return Some(Return2(offset, width));
                }
                offset += width;
            }
            Some(Return2(NOT_FOUND, 0))
        }
        "sortUsingSelector:" if g.objc.object_class(receiver) == Some("NSMutableArray") => {
            let sel = g
                .objc
                .selector_name(a.args[2])
                .map(str::to_owned)
                .or_else(|| mem.read_cstring(a.args[2], 128).ok())?;
            let options = match sel.as_str() {
                "compare:" | "localizedCompare:" => 0,
                "caseInsensitiveCompare:" | "localizedCaseInsensitiveCompare:" => CASE_INSENSITIVE,
                _ => return None,
            };
            let values = g.arrays.get(&receiver)?;
            if values.len() > MAX_COLLECTION {
                return None;
            }
            let mut strings = Vec::with_capacity(values.len());
            let mut total = 0usize;
            for &id in values {
                let text = path_string(g, a, mem, id)?;
                if !text.is_ascii() {
                    return None;
                }
                total = total.checked_add(text.len())?;
                if total > MAX_TEXT {
                    return None;
                }
                strings.push((id, text.into_owned()));
            }
            strings.sort_by(|(_, l), (_, r)| compare(l, r, options).unwrap());
            g.arrays
                .insert(receiver, strings.into_iter().map(|(id, _)| id).collect());
            Some(Return(0))
        }
        "componentsJoinedByString:" => {
            let values = g.arrays.get(&receiver)?;
            if values.len() > MAX_COLLECTION {
                return None;
            }
            let sep = path_string(g, a, mem, a.args[2])?;
            let mut text = String::new();
            for (i, &id) in values.iter().enumerate() {
                let part = path_string(g, a, mem, id)?;
                let sep_len = if i == 0 { 0 } else { sep.len() };
                if text.len().checked_add(sep_len)?.checked_add(part.len())? > MAX_TEXT {
                    return None;
                }
                if i != 0 {
                    text.push_str(&sep);
                }
                text.push_str(&part);
            }
            drop(sep);
            Some(Return(g.ns_string(text)))
        }
        _ => None,
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use StubOutcome::{Return, Return2};
    fn args(params: &[u64]) -> StubArgs<'static> {
        let mut a = [0; 8];
        a[2..2 + params.len()].copy_from_slice(params);
        StubArgs {
            name: "objc_msgSend",
            args: a,
            fp: [0; 8],
            call_site: 0,
            guest_pc: 0,
            on_main_thread: true,
            sp: 0,
            all_regs: [0; 31],
            addr_names: Default::default(),
        }
    }
    fn value(out: Option<StubOutcome>) -> u64 {
        match out {
            Some(Return(v)) => v,
            other => panic!("expected value, got {other:?}"),
        }
    }
    #[test]
    fn foundation_numeric_comparison_and_character_set_validation() {
        assert_eq!(compare("16.0", "9.0", NUMERIC), Some(Ordering::Greater));
        assert_eq!(
            compare("v002", "V2", NUMERIC | CASE_INSENSITIVE),
            Some(Ordering::Equal)
        );
        assert_eq!(
            compare("999999999999999999999", "1000000000000000000000", NUMERIC),
            Some(Ordering::Less)
        );
        assert_eq!(compare("16", "9", 1024), None);
        let mut g = FrameworkState::new();
        let m = GuestMemory::new();
        let set = value(class_message(
            &mut g,
            "NSMutableCharacterSet",
            "alphanumericCharacterSet",
        ));
        let extra = g.ns_string("-_.".into());
        message(&mut g, set, "addCharactersInString:", &args(&[extra]), &m).unwrap();
        let inv = value(message(&mut g, set, "invertedSet", &args(&[]), &m));
        assert!(g.character_sets.0[&set].contains('\u{301}'));
        assert!(g.character_sets.0[&set].contains('\u{10400}'));
        let good = g.ns_string("Name-_.42".into());
        assert_eq!(
            message(&mut g, good, "rangeOfCharacterFromSet:", &args(&[inv]), &m),
            Some(Return2(NOT_FOUND, 0))
        );
        let bad = g.ns_string("A\u{10400}\u{1f600}z".into());
        assert_eq!(
            message(&mut g, bad, "rangeOfCharacterFromSet:", &args(&[inv]), &m),
            Some(Return2(3, 2))
        );
        let original = value(class_message(
            &mut g,
            "NSCharacterSet",
            "alphanumericCharacterSet",
        ));
        assert!(!g.character_sets.0[&original].contains('-'));
    }
    #[test]
    fn mutable_array_sort_and_join_use_real_string_values() {
        let mut g = FrameworkState::new();
        let m = GuestMemory::new();
        let a = g.ns_string("zeta".into());
        let b = g.ns_string("Apple".into());
        let c = g.ns_string("banana".into());
        let array = g.objc.alloc_object("NSMutableArray");
        g.arrays.insert(array, vec![a, b, c]);
        let selector = g.objc.intern_selector("localizedCaseInsensitiveCompare:");
        assert_eq!(
            message(&mut g, array, "sortUsingSelector:", &args(&[selector]), &m),
            Some(Return(0))
        );
        assert_eq!(g.arrays[&array], [b, c, a]);
        let sep = g.ns_string(" ".into());
        let joined = value(message(
            &mut g,
            array,
            "componentsJoinedByString:",
            &args(&[sep]),
            &m,
        ));
        assert_eq!(g.get_string(joined), Some("Apple banana zeta"));
    }
    #[test]
    fn number_with_int_preserves_signed_width() {
        use super::super::foundation_json;
        let mut g = FrameworkState::new();
        let mut m = GuestMemory::new();
        let n = value(foundation_json::class_message(
            &mut g,
            "NSNumber",
            "numberWithInt:",
            &args(&[0xdead_beef]),
            &m,
        ));
        assert_eq!(
            foundation_json::message(&mut g, n, "intValue", &args(&[]), &mut m),
            Some(Return(0xdead_beef))
        );
        assert_eq!(
            foundation_json::message(&mut g, n, "longLongValue", &args(&[]), &mut m),
            Some(Return(0xdead_beefu32 as i32 as i64 as u64))
        );
    }
    #[test]
    fn scanner_real_integer_and_hex_format_validation() {
        assert_eq!(scan_number("+42:ios", false), Some((3, 42)));
        assert_eq!(
            scan_number("-9223372036854775808:", false),
            Some((20, i64::MIN as u64))
        );
        assert_eq!(
            scan_number("922337203685477580799!", false),
            Some((21, i64::MAX as u64))
        );
        assert_eq!(
            scan_number("-922337203685477580899!", false),
            Some((22, i64::MIN as u64))
        );
        assert_eq!(scan_number("-:2", false), None);
        assert_eq!(scan_number("0Xabcdef:", true), Some((8, 0xabcdef)));
        assert_eq!(
            scan_number("fffffffffffffffff!", true),
            Some((17, u64::MAX))
        );
        assert_eq!(scan_number("0x", true), None);
        let mut g = FrameworkState::new();
        let mut m = GuestMemory::new();
        m.map_region(0x10000, 0x1000);
        let input = g.ns_string("123:ios:deadbeef".into());
        let colon = g.ns_string(":".into());
        let scan = value(scanner_class_message(
            &mut g,
            "NSScanner",
            "scannerWithString:",
            &args(&[input]),
            &m,
        ));
        scanner_message(
            &mut g,
            scan,
            "setCharactersToBeSkipped:",
            &args(&[0]),
            &mut m,
        )
        .unwrap();
        assert_eq!(
            scanner_message(&mut g, scan, "scanInteger:", &args(&[0x10000]), &mut m),
            Some(Return(1))
        );
        assert_eq!(m.read_u64(0x10000).unwrap(), 123);
        assert_eq!(
            scanner_message(
                &mut g,
                scan,
                "scanString:intoString:",
                &args(&[colon, 0]),
                &mut m
            ),
            Some(Return(1))
        );
        assert_eq!(
            scanner_message(
                &mut g,
                scan,
                "scanUpToString:intoString:",
                &args(&[colon, 0x10000]),
                &mut m
            ),
            Some(Return(1))
        );
        assert_eq!(g.get_string(m.read_u64(0x10000).unwrap()), Some("ios"));
        let saved = m.read_u64(0x10000).unwrap();
        assert_eq!(
            scanner_message(
                &mut g,
                scan,
                "scanUpToString:intoString:",
                &args(&[colon, 0x10000]),
                &mut m
            ),
            Some(Return(0))
        );
        assert_eq!(m.read_u64(0x10000).unwrap(), saved);
        assert_eq!(
            scanner_message(
                &mut g,
                scan,
                "scanString:intoString:",
                &args(&[colon, 0]),
                &mut m
            ),
            Some(Return(1))
        );
        assert_eq!(
            scanner_message(&mut g, scan, "scanHexLongLong:", &args(&[0x10000]), &mut m),
            Some(Return(1))
        );
        assert_eq!(m.read_u64(0x10000).unwrap(), 0xdeadbeef);
        assert_eq!(
            scanner_message(&mut g, scan, "isAtEnd", &args(&[]), &mut m),
            Some(Return(1))
        );
    }

    #[test]
    fn scanner_reads_original_app_id_and_does_not_skip_validation() {
        let mut g = FrameworkState::new();
        let mut m = GuestMemory::new();
        m.map_region(0x10000, 0x1000);
        let original = g.ns_string("1:123:ios:abcdef".into());
        let colon = g.ns_string(":".into());
        let digits = value(class_message(
            &mut g,
            "NSCharacterSet",
            "decimalDigitCharacterSet",
        ));
        assert!(g.character_sets.0[&digits].contains('\u{663}'));
        assert!(!g.character_sets.0[&digits].contains('\u{2163}'));
        let scan = value(scanner_class_message(
            &mut g,
            "NSScanner",
            "scannerWithString:",
            &args(&[original]),
            &m,
        ));
        assert_eq!(
            scanner_message(
                &mut g,
                scan,
                "setCharactersToBeSkipped:",
                &args(&[0]),
                &mut m
            ),
            Some(Return(0))
        );
        assert_eq!(
            scanner_message(
                &mut g,
                scan,
                "scanCharactersFromSet:intoString:",
                &args(&[digits, 0x10000]),
                &mut m
            ),
            Some(Return(1))
        );
        assert_eq!(g.get_string(m.read_u64(0x10000).unwrap()), Some("1"));
        assert_eq!(
            scanner_message(
                &mut g,
                scan,
                "scanString:intoString:",
                &args(&[colon, 0]),
                &mut m
            ),
            Some(Return(1))
        );
        assert_eq!(
            scanner_message(&mut g, scan, "scanLocation", &args(&[]), &mut m),
            Some(Return(2))
        );
        assert_eq!(
            scanner_message(
                &mut g,
                scan,
                "scanString:intoString:",
                &args(&[colon, 0]),
                &mut m
            ),
            Some(Return(0))
        );
        assert_eq!(
            scanner_message(&mut g, scan, "scanLocation", &args(&[]), &mut m),
            Some(Return(2))
        );
        let invalid = g.ns_string(" 1:foo".into());
        let bad = value(scanner_class_message(
            &mut g,
            "NSScanner",
            "scannerWithString:",
            &args(&[invalid]),
            &m,
        ));
        scanner_message(
            &mut g,
            bad,
            "setCharactersToBeSkipped:",
            &args(&[0]),
            &mut m,
        )
        .unwrap();
        let sentinel = m.read_u64(0x10000).unwrap();
        assert_eq!(
            scanner_message(
                &mut g,
                bad,
                "scanCharactersFromSet:intoString:",
                &args(&[digits, 0x10000]),
                &mut m
            ),
            Some(Return(0))
        );
        assert_eq!(m.read_u64(0x10000).unwrap(), sentinel);
        let utf = g.ns_string(" \u{1d7d9}".into());
        let unicode = value(scanner_class_message(
            &mut g,
            "NSScanner",
            "scannerWithString:",
            &args(&[utf]),
            &m,
        ));
        assert_eq!(
            scanner_message(
                &mut g,
                unicode,
                "scanCharactersFromSet:intoString:",
                &args(&[digits, 0x10000]),
                &mut m
            ),
            Some(Return(1))
        );
        assert_eq!(
            scanner_message(&mut g, unicode, "scanLocation", &args(&[]), &mut m),
            Some(Return(3))
        );
        assert_eq!(
            scanner_message(&mut g, unicode, "isAtEnd", &args(&[]), &mut m),
            Some(Return(1))
        );
    }
}
